/**
 * Face Recognition module
 * Handles face detection (RetinaFace) and embedding (MobileFaceNet) using ONNX Runtime.
 */
use crate::{t_cluster, t_common, t_sqlite};
use image::DynamicImage;
use ndarray::Array;
use ort::{
    inputs,
    session::{Session, builder::GraphOptimizationLevel},
    value::Value,
};
use serde::{Deserialize, Serialize};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager};

#[cfg(windows)]
use ort::execution_providers::DirectMLExecutionProvider;

// cancellation token for face indexing
#[derive(Clone)]
pub struct FaceIndexCancellation(pub Arc<Mutex<bool>>);

// detailed status for face indexing
#[derive(Clone)]
pub struct FaceIndexingStatus(pub Arc<Mutex<bool>>);

// face indexing progress
#[derive(Clone, serde::Serialize)]
pub struct FaceIndexProgress {
    pub current: usize,
    pub total: usize,
    pub faces_found: usize,
    pub phase: String,
}

#[derive(Clone)]
pub struct FaceIndexProgressState(pub Arc<Mutex<FaceIndexProgress>>);

// face stats
#[derive(Clone, serde::Serialize)]
pub struct FaceStats {
    pub total: usize,
    pub processed: usize,
    pub unprocessed: usize,
    pub faces: usize,
}

/// Detected face bounding box and landmarks
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaceBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub confidence: f32,
    pub landmarks: Option<Vec<(f32, f32)>>, // 5 facial landmarks
}

/// Face with embedding
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaceData {
    pub bbox: FaceBox,
    pub embedding: Vec<f32>,
}

struct Anchor {
    cx: f32,
    cy: f32,
}

/// Load an image for face analysis.
///
/// JPEG originals are decoded with libjpeg-turbo scaled decoding targeted at
/// the detection input size (~640px), avoiding full-size decode of large
/// photos (a 50MP image decodes ~64x less data on the 1/8 scale). Other
/// formats fall back to the generic decoder.
fn load_for_face_analysis(path: &str) -> Result<DynamicImage, String> {
    const DETECT_TARGET: u32 = 640;
    if crate::t_image::is_jpeg_path(path) {
        if let Ok((bytes, width, height)) =
            crate::t_jpeg::decode_rgb8_scaled(path, DETECT_TARGET, DETECT_TARGET)
        {
            if let Some(rgb) = image::RgbImage::from_raw(width, height, bytes) {
                return Ok(DynamicImage::ImageRgb8(rgb));
            }
        }
        // fall through to the generic decoder on failure
    }
    image::open(path).map_err(|e| format!("Failed to open image: {}", e))
}

type PendingFaceWrite = (i64, i32, Vec<(String, Vec<f32>)>);

/// Write a batch of face results in a single transaction. Batching reduces
/// fsync overhead from one transaction per image to one per batch.
fn flush_pending_face_writes(
    db_conn: &rusqlite::Connection,
    pending: &mut Vec<PendingFaceWrite>,
    total_faces: &mut usize,
) {
    if pending.is_empty() {
        return;
    }
    let tx = match db_conn.unchecked_transaction() {
        Ok(tx) => tx,
        Err(e) => {
            eprintln!("Failed to begin face write batch: {}", e);
            pending.clear();
            return;
        }
    };
    for (file_id, status, faces) in pending.iter() {
        if let Err(e) = t_sqlite::Face::mark_scanned_with_conn(&tx, *file_id, *status) {
            eprintln!("Failed to mark file {} as scanned: {}", file_id, e);
            continue;
        }
        for (bbox_json, embedding) in faces {
            match t_sqlite::Face::add_with_conn(&tx, *file_id, bbox_json, embedding) {
                Ok(_) => *total_faces += 1,
                Err(e) => eprintln!("Failed to store face: {}", e),
            }
        }
    }
    if let Err(e) = tx.commit() {
        eprintln!("Failed to commit face write batch: {}", e);
    }
    pending.clear();
}

/// One pending face-index task.
struct FaceTask {
    file_id: i64,
    original_width: i64,
    original_height: i64,
    source: FaceImageSource,
}

enum FaceImageSource {
    /// Stored thumbnail bytes (preferred; already in memory).
    Bytes(Vec<u8>),
    /// Original file on disk (fallback when no thumbnail is available).
    Path(String),
}

enum FaceTaskOutcome {
    /// A worker stopped prematurely (model load failure or panic). Remaining
    /// tasks stay unprocessed and are picked up by the next indexing run.
    WorkerStopped(String),
    Done {
        file_id: i64,
        original_width: i64,
        original_height: i64,
        used_thumb: bool,
        result: Result<(Vec<FaceData>, (u32, u32)), String>,
    },
}

/// Task queue shared by the face-indexing workers.
struct TaskQueue {
    state: Mutex<TaskQueueState>,
    signal: Condvar,
}

struct TaskQueueState {
    tasks: std::collections::VecDeque<FaceTask>,
    closed: bool,
}

impl TaskQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(TaskQueueState {
                tasks: std::collections::VecDeque::new(),
                closed: false,
            }),
            signal: Condvar::new(),
        }
    }

    fn push(&self, task: FaceTask) {
        let mut state = self.state.lock().unwrap();
        state.tasks.push_back(task);
        self.signal.notify_one();
    }

    /// Blocks until a task is available. Returns None once the queue is
    /// closed and fully drained.
    fn pop(&self) -> Option<FaceTask> {
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(task) = state.tasks.pop_front() {
                return Some(task);
            }
            if state.closed {
                return None;
            }
            state = self.signal.wait(state).unwrap();
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.signal.notify_all();
    }
}

/// Adaptive worker count for face indexing: half the logical cores, clamped
/// so small machines stay responsive and large ones stay within the memory
/// budget (each worker holds its own ONNX sessions).
fn face_worker_count() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cores / 2).clamp(2, 12)
}

/// Per-worker intra-op threads so workers * threads stay within the core
/// count.
fn face_worker_intra_threads(workers: usize) -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cores / workers).max(1)
}

/// Whether GPU (DirectML) is disabled via env var. Default: enabled on
/// Windows; any value other than "0"/"false" keeps it on.
fn lap_face_gpu_disabled() -> bool {
    std::env::var("LAP_FACE_GPU")
        .map(|v| v == "0" || v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
}

/// Concurrent DirectML session count for GPU-mode indexing. Each session has
/// its own D3D12 memory heap, so the default stays low enough for ~2GB cards;
/// high-VRAM machines can raise it via LAP_FACE_GPU_WORKERS (1..=8).
fn face_gpu_worker_count() -> usize {
    if let Ok(v) = std::env::var("LAP_FACE_GPU_WORKERS") {
        if let Ok(n) = v.parse::<usize>() {
            return n.clamp(1, 8);
        }
    }
    2
}

/// Build an ONNX session. When `gpu` is set on Windows the DirectML EP is
/// registered first; if that fails the plain CPU session is built instead
/// (the returned flag reports which path was taken).
fn build_session(
    path: &std::path::Path,
    intra_threads: usize,
    gpu: bool,
    device_id: i32,
) -> Result<(Session, bool), String> {
    #[cfg(windows)]
    if gpu {
        let result = Session::builder()
            .map_err(|e| e.to_string())?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| e.to_string())?
            .with_intra_threads(intra_threads)
            .map_err(|e| e.to_string())?
            .with_execution_providers([
                DirectMLExecutionProvider::default()
                    .with_device_id(device_id)
                    .build(),
            ])
            .map_err(|e| e.to_string())?
            .commit_from_file(path)
            .map_err(|e| format!("Failed to load model with DirectML: {}", e));
        if let Ok(session) = result {
            return Ok((session, true));
        }
        eprintln!(
            "DirectML session init failed, falling back to CPU: {}",
            result.unwrap_err()
        );
    }
    #[cfg(not(windows))]
    let _ = (gpu, device_id);
    let session = Session::builder()
        .map_err(|e| e.to_string())?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| e.to_string())?
        .with_intra_threads(intra_threads)
        .map_err(|e| e.to_string())?
        .commit_from_file(path)
        .map_err(|e| format!("Failed to load model: {}", e))?;
    Ok((session, false))
}

/// Dummy-inference timing probe over DirectML device ids. DirectML is only
/// considered usable when some device actually beats the CPU path by a wide
/// margin on identical input. Two hardware-agnostic pitfalls are covered:
///
/// 1. ORT may silently fall back to CPU when no usable DX12 device exists, so
///    "session created" is not proof of GPU execution;
/// 2. hybrid-GPU laptops often expose the iGPU as device 0, which can be no
///    faster than the CPU, so ids 0..DML_DEVICE_ID_PROBE_MAX are timed and the
///    fastest qualifying device wins. Returns that device id, or `None` when
///    the CPU pool should be kept.
const DML_DEVICE_ID_PROBE_MAX: i32 = 5;
fn probe_directml(model_dir: &std::path::Path, runs: usize) -> Option<i32> {
    let det = model_dir.join(t_common::DETECTION_MODEL);
    if !det.exists() {
        return None;
    }
    let (mut cpu_session, _) = match build_session(&det, 1, false, 0) {
        Ok(v) => v,
        Err(_) => return None,
    };

    let array = Array::<f32, _>::zeros((1, 3, 640usize, 640usize));
    let time_runs = |session: &mut Session| -> Option<std::time::Duration> {
        let mut best: Option<std::time::Duration> = None;
        for _ in 0..runs {
            let input = match Value::from_array(array.clone()) {
                Ok(v) => v,
                Err(_) => return None,
            };
            let start = Instant::now();
            if session.run(inputs!["input.1" => input]).is_err() {
                return None;
            }
            let elapsed = start.elapsed();
            best = Some(match best {
                Some(prev) if prev < elapsed => prev,
                _ => elapsed,
            });
        }
        best
    };

    let cpu = match time_runs(&mut cpu_session) {
        Some(t) => t,
        None => {
            eprintln!("[face-index] GPU probe: CPU baseline inference failed; using CPU");
            return None;
        }
    };

    let mut best: Option<(i32, std::time::Duration)> = None;
    for device_id in 0..DML_DEVICE_ID_PROBE_MAX {
        let (mut gpu_session, registered) = match build_session(&det, 1, true, device_id) {
            Ok(v) => v,
            // Device id not present on this machine: skip silently.
            Err(_) => continue,
        };
        if !registered {
            continue;
        }
        let Some(gpu) = time_runs(&mut gpu_session) else {
            continue;
        };
        println!("[face-index] DML device {device_id}: {:.1?} (cpu {:.1?})", gpu, cpu);
        if best.is_none_or(|(_, t)| gpu < t) {
            best = Some((device_id, gpu));
        }
    }

    match best {
        Some((id, gpu)) if gpu.as_secs_f64() * 2.0 < cpu.as_secs_f64() => {
            println!(
                "[face-index] DirectML EP active on device {id} (gpu {:.1?} vs cpu {:.1?})",
                gpu, cpu
            );
            Some(id)
        }
        _ => {
            eprintln!("[face-index] no DirectML device meaningfully faster than CPU; using CPU");
            None
        }
    }
}

pub struct FaceEngine {
    detection_model: Option<Session>, // RetinaFace
    embedding_model: Option<Session>, // MobileFaceNet
}

impl FaceEngine {
    pub fn new() -> Self {
        Self {
            detection_model: None,
            embedding_model: None,
        }
    }

    /// Load models with an optional DirectML EP (Windows). Registration
    /// failure falls back to a plain CPU session so any machine keeps working.
    /// `device_id` selects the DXGI adapter when `enable_gpu` is set (the
    /// probe layer decides which id won).
    pub fn load_models_from_dir_with_gpu(
        &mut self,
        model_dir: &std::path::Path,
        intra_threads: usize,
        enable_gpu: bool,
        device_id: i32,
    ) -> Result<(), String> {
        if self.detection_model.is_some() {
            return Ok(());
        }

        let detection_model_path = model_dir.join(t_common::DETECTION_MODEL);
        let embedding_model_path = model_dir.join(t_common::EMBEDDING_MODEL);

        // Check if models exist
        if !detection_model_path.exists() {
            return Err(format!(
                "Detection model not found at {:?}",
                detection_model_path
            ));
        }
        if !embedding_model_path.exists() {
            return Err(format!(
                "Embedding model not found at {:?}",
                embedding_model_path
            ));
        }

        // Load Detection Model (RetinaFace)
        let (detection_model, _) =
            build_session(&detection_model_path, intra_threads, enable_gpu, device_id)?;
        self.detection_model = Some(detection_model);

        // Load Embedding Model (MobileFaceNet)
        let (embedding_model, _) =
            build_session(&embedding_model_path, intra_threads, enable_gpu, device_id)?;
        self.embedding_model = Some(embedding_model);

        // Registration success alone is not proof of GPU use (ORT may
        // silently fall back to CPU); the dummy-inference probe in
        // `probe_directml` decides at the indexing layer.

        Ok(())
    }

    /// Detect faces implementation (from DynamicImage)
    fn detect_faces(&mut self, img: &DynamicImage) -> Result<Vec<FaceBox>, String> {
        let original_width = img.width() as f32;
        let original_height = img.height() as f32;

        // RetinaFace typically expects 640x640 input, but works with any size divisible by 32 (stride 32).
        // Optimization: For small images (like thumbnails ~512px), use their native size slightly rounded up.
        // For large images, downscale to 640px max dimension.
        let max_dim = original_width.max(original_height);
        let target_size = if max_dim < 640.0 {
            // Round up to nearest multiple of 32
            ((max_dim as u32 + 31) / 32) * 32
        } else {
            640
        };
        // Resize preserving aspect ratio (Letterbox)
        // Use max dimension to fit within target
        let scale = (target_size as f32) / original_width.max(original_height);
        // Use round() to minimize truncation error
        let new_w = (original_width * scale).round() as u32;
        let new_h = (original_height * scale).round() as u32;

        let rgb_buf; // Owned buffer if needed
        let rgb_img = if new_w == img.width() && new_h == img.height() {
            // Optimization: Skip resize if unnecessary
            if let Some(buf) = img.as_rgb8() {
                buf
            } else {
                rgb_buf = img.to_rgb8();
                &rgb_buf
            }
        } else {
            rgb_buf = img
                .resize_exact(new_w, new_h, image::imageops::FilterType::Triangle)
                .into_rgb8();
            &rgb_buf
        };

        // Standard InsightFace/RetinaFace preprocessing aligns to Top-Left (0,0)

        // Normalize: (pixel - 127.5) / 128.0
        // Initialize with zeros (padding)
        let mut array = Array::zeros((1, 3, target_size as usize, target_size as usize));

        if let Some(slice) = array.as_slice_mut() {
            let area = (target_size as usize) * (target_size as usize);
            let offset_b = 0;
            let offset_g = area;
            let offset_r = area * 2;
            let target_w = target_size as usize;

            for (x, y, pixel) in rgb_img.enumerate_pixels() {
                let r = (pixel[0] as f32 - 127.5) / 128.0;
                let g = (pixel[1] as f32 - 127.5) / 128.0;
                let b = (pixel[2] as f32 - 127.5) / 128.0;

                let idx = (y as usize) * target_w + (x as usize);

                slice[offset_b + idx] = b;
                slice[offset_g + idx] = g;
                slice[offset_r + idx] = r;
            }
        } else {
            // Fallback if array is not contiguous (should not happen with default init)
            for (x, y, pixel) in rgb_img.enumerate_pixels() {
                let r = (pixel[0] as f32 - 127.5) / 128.0;
                let g = (pixel[1] as f32 - 127.5) / 128.0;
                let b = (pixel[2] as f32 - 127.5) / 128.0;

                array[[0, 0, y as usize, x as usize]] = b; // Blue
                array[[0, 1, y as usize, x as usize]] = g; // Green
                array[[0, 2, y as usize, x as usize]] = r; // Red
            }
        }

        let input_value = Value::from_array(array).map_err(|e| e.to_string())?;

        // Use block scope to ensure outputs is dropped before calling nms
        let mut faces = {
            let outputs = self
                .detection_model
                .as_mut()
                .unwrap()
                .run(inputs!["input.1" => input_value])
                .map_err(|e| format!("Detection inference error: {}", e))?;

            let mut all_detections = Vec::new();
            let strides = [8, 16, 32];
            let min_sizes = [[16, 32], [64, 128], [256, 512]]; // Standard RetinaFace config

            // Map output indices based on observation
            // Scores, Boxes, Landmarks indices per stride
            let indices = [
                (0, 3, 6), // Stride 8
                (1, 4, 7), // Stride 16
                (2, 5, 8), // Stride 32
            ];

            let confidence_threshold = 0.6;

            for (i, &stride) in strides.iter().enumerate() {
                let (score_idx, box_idx, _) = indices[i];

                let scores_tensor = &outputs[score_idx];
                let boxes_tensor = &outputs[box_idx];

                let (_, scores_data) = scores_tensor
                    .try_extract_tensor::<f32>()
                    .map_err(|e| format!("Failed stride {} scores: {}", stride, e))?;
                let (_, boxes_data) = boxes_tensor
                    .try_extract_tensor::<f32>()
                    .map_err(|e| format!("Failed stride {} boxes: {}", stride, e))?;

                let feature_map_w = target_size / stride;
                let feature_map_h = target_size / stride;
                let anchors =
                    Self::generate_anchors(stride, &min_sizes[i], feature_map_w, feature_map_h);

                for (j, anchor) in anchors.iter().enumerate() {
                    let score = scores_data[j];
                    if score < confidence_threshold {
                        continue;
                    }

                    // Decode box: [l, t, r, b] (distances from center, normalized by stride)
                    // This assumes SCRFD model (det_10g.onnx) which outputs distances
                    let l = boxes_data[j * 4];
                    let t = boxes_data[j * 4 + 1];
                    let r = boxes_data[j * 4 + 2];
                    let b = boxes_data[j * 4 + 3];

                    // SCRFD uses stride-scaled distances
                    // x1 = cx - l * stride
                    // y1 = cy - t * stride
                    // x2 = cx + r * stride
                    // y2 = cy + b * stride

                    let x1 = anchor.cx - l * stride as f32;
                    let y1 = anchor.cy - t * stride as f32;
                    let x2 = anchor.cx + r * stride as f32;
                    let y2 = anchor.cy + b * stride as f32;

                    // Scale back to original image
                    // Use effective scale factors derived from actual resized dimensions
                    let inv_scale_x = original_width / new_w as f32;
                    let inv_scale_y = original_height / new_h as f32;

                    // Scale directly (no padding offset)
                    let original_x1 = x1 * inv_scale_x;
                    let original_y1 = y1 * inv_scale_y;
                    let original_x2 = x2 * inv_scale_x;
                    let original_y2 = y2 * inv_scale_y;

                    all_detections.push(FaceBox {
                        x: original_x1,
                        y: original_y1,
                        width: original_x2 - original_x1,
                        height: original_y2 - original_y1,
                        confidence: score,
                        landmarks: None,
                    });
                }
            }

            all_detections
        };

        // Non-maximum suppression
        faces = self.nms(faces, 0.4);

        if faces.is_empty() {
            // No faces found after NMS
        }

        Ok(faces)
    }

    /// Generate anchors for a specific stride
    fn generate_anchors(
        stride: u32,
        min_sizes: &[u32],
        feature_w: u32,
        feature_h: u32,
    ) -> Vec<Anchor> {
        let mut anchors =
            Vec::with_capacity((feature_w * feature_h * min_sizes.len() as u32) as usize);

        for y in 0..feature_h {
            for x in 0..feature_w {
                for &_min_size in min_sizes {
                    // Dense anchor centers
                    // Adjusted to 0.0 (top-left) from 0.5 (center) to fix systematic bottom-right shift
                    let cx = (x as f32) * stride as f32;
                    let cy = (y as f32) * stride as f32;

                    anchors.push(Anchor { cx, cy });
                }
            }
        }
        anchors
    }

    /// Get face embedding implementation (from DynamicImage)
    fn get_face_embedding(
        &mut self,
        img: &DynamicImage,
        bbox: &FaceBox,
    ) -> Result<Vec<f32>, String> {
        // Crop face region with some padding
        let padding = 0.2;
        let x = (bbox.x - bbox.width * padding).max(0.0) as u32;
        let y = (bbox.y - bbox.height * padding).max(0.0) as u32;
        let w = (bbox.width * (1.0 + 2.0 * padding)) as u32;
        let h = (bbox.height * (1.0 + 2.0 * padding)) as u32;

        let max_x = (x + w).min(img.width());
        let max_y = (y + h).min(img.height());

        // Optimize: check if we can reuse the crop or if we need to resize
        // MobileFaceNet expects 112x112
        let target_size = 112;
        let face_crop = img.crop_imm(x, y, max_x - x, max_y - y);
        let rgb_buf;
        let rgb_face = if face_crop.width() == target_size && face_crop.height() == target_size {
            if let Some(buf) = face_crop.as_rgb8() {
                buf
            } else {
                rgb_buf = face_crop.to_rgb8();
                &rgb_buf
            }
        } else {
            rgb_buf = face_crop
                .resize_exact(
                    target_size,
                    target_size,
                    image::imageops::FilterType::Triangle,
                )
                .into_rgb8();
            &rgb_buf
        };

        // Normalize: (pixel - 127.5) / 128.0
        let mut array = Array::zeros((1, 3, 112, 112));

        // Optimize: use slice access
        if let Some(slice) = array.as_slice_mut() {
            let area = 112 * 112;
            let offset_g = area;
            let offset_b = area * 2;
            let width = 112;

            for (x, y, pixel) in rgb_face.enumerate_pixels() {
                let r = (pixel[0] as f32 - 127.5) / 128.0;
                let g = (pixel[1] as f32 - 127.5) / 128.0;
                let b = (pixel[2] as f32 - 127.5) / 128.0;

                let idx = (y as usize) * width + (x as usize);

                slice[idx] = r;
                slice[offset_g + idx] = g;
                slice[offset_b + idx] = b;
            }
        } else {
            for (fx, fy, pixel) in rgb_face.enumerate_pixels() {
                let r = (pixel[0] as f32 - 127.5) / 128.0;
                let g = (pixel[1] as f32 - 127.5) / 128.0;
                let b = (pixel[2] as f32 - 127.5) / 128.0;

                array[[0, 0, fy as usize, fx as usize]] = r;
                array[[0, 1, fy as usize, fx as usize]] = g;
                array[[0, 2, fy as usize, fx as usize]] = b;
            }
        }

        let input_value = Value::from_array(array).map_err(|e| e.to_string())?;

        let outputs = self
            .embedding_model
            .as_mut()
            .unwrap()
            .run(inputs!["input.1" => input_value])
            .map_err(|e| format!("Embedding inference error: {}", e))?;

        let embedding = &outputs[0];
        let (_, embedding_data) = embedding
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("Failed to extract embedding: {}", e))?;

        // Normalize embedding to unit vector
        let emb_vec = embedding_data.to_vec();
        let norm: f32 = emb_vec.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !norm.is_finite() || norm <= f32::EPSILON {
            return Err("Invalid face embedding norm".to_string());
        }
        let normalized: Vec<f32> = emb_vec.iter().map(|x| x / norm).collect();

        Ok(normalized)
    }

    /// Compute cosine similarity between two embeddings
    #[allow(dead_code)]
    pub fn compare_faces(emb1: &[f32], emb2: &[f32]) -> f32 {
        if emb1.len() != emb2.len() {
            return 0.0;
        }
        // Embeddings are already normalized, so dot product = cosine similarity
        emb1.iter().zip(emb2.iter()).map(|(a, b)| a * b).sum()
    }

    /// Process image: detect all faces and get embeddings
    /// Filters out low-quality faces (low confidence, small size, blurry)
    pub fn process_image(
        &mut self,
        image_path: &str,
    ) -> Result<(Vec<FaceData>, (u32, u32)), String> {
        let img = load_for_face_analysis(image_path)?;
        self.process_dynamic_image(&img)
    }

    pub fn process_image_from_bytes(
        &mut self,
        image_bytes: &[u8],
    ) -> Result<(Vec<FaceData>, (u32, u32)), String> {
        let img = image::load_from_memory(image_bytes)
            .map_err(|e| format!("Failed to load image from memory: {}", e))?;
        self.process_dynamic_image(&img)
    }

    fn process_dynamic_image(
        &mut self,
        img: &DynamicImage,
    ) -> Result<(Vec<FaceData>, (u32, u32)), String> {
        let faces = self.detect_faces(img)?;

        let mut results = Vec::new();
        for face in faces {
            // Filter 1: Skip low confidence faces
            if face.confidence < t_common::MIN_CONFIDENCE {
                continue;
            }

            // Filter 2: Skip very small faces (likely background people)
            // let face_area = face.width * face.height;
            // let img_width = img.width() as f32;
            // let img_height = img.height() as f32;
            // let img_area = img_width * img_height;
            // if face_area / img_area < t_common::MIN_FACE_RATIO {
            //     continue;
            // }

            // Filter 3: Skip faces smaller than minimum pixel size
            // if face.width < t_common::MIN_FACE_SIZE || face.height < t_common::MIN_FACE_SIZE {
            //     continue;
            // }

            // Filter 4: Skip blurry faces
            let blur_score = self.calculate_blur_score(img, &face);
            if blur_score < t_common::MIN_BLUR_SCORE {
                continue;
            }

            // Get embedding for quality face
            let embedding = self.get_face_embedding(img, &face)?;
            results.push(FaceData {
                bbox: face,
                embedding,
            });
        }

        Ok((results, (img.width(), img.height())))
    }

    /// Calculate blur score using Variance of Laplacian
    /// Optimized: Uses Welford's online algorithm to avoid allocating a large vector
    fn calculate_blur_score(&self, img: &DynamicImage, bbox: &FaceBox) -> f32 {
        let x = bbox.x.max(0.0) as u32;
        let y = bbox.y.max(0.0) as u32;
        // Check bounds to ensure we don't crash on cropping
        let w = bbox.width.min(img.width() as f32 - bbox.x) as u32;
        let h = bbox.height.min(img.height() as f32 - bbox.y) as u32;

        if w < 3 || h < 3 {
            return 0.0;
        }

        let crop = img.crop_imm(x, y, w, h).to_luma8();
        let (width, height) = crop.dimensions();

        // Online variance calculation (Welford's algorithm)
        let mut count = 0usize;
        let mut m2 = 0.0;
        let mut mean = 0.0;

        for y in 1..height - 1 {
            for x in 1..width - 1 {
                let p = crop.get_pixel(x, y).0[0] as i16;
                let top = crop.get_pixel(x, y - 1).0[0] as i16;
                let bottom = crop.get_pixel(x, y + 1).0[0] as i16;
                let left = crop.get_pixel(x - 1, y).0[0] as i16;
                let right = crop.get_pixel(x + 1, y).0[0] as i16;

                let sum = top + bottom + left + right - 4 * p;
                let val = sum as f32;

                count += 1;
                let delta = val - mean;
                mean += delta / count as f32;
                let delta2 = val - mean;
                m2 += delta * delta2;
            }
        }

        if count < 2 {
            return 0.0;
        }

        // Variance
        m2 / (count as f32)
    }

    /// Non-maximum suppression
    fn nms(&self, mut boxes: Vec<FaceBox>, iou_threshold: f32) -> Vec<FaceBox> {
        boxes.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));

        let mut keep = Vec::new();
        let mut suppressed = vec![false; boxes.len()];

        for i in 0..boxes.len() {
            if suppressed[i] {
                continue;
            }
            keep.push(boxes[i].clone());

            for j in (i + 1)..boxes.len() {
                if suppressed[j] {
                    continue;
                }
                if self.iou(&boxes[i], &boxes[j]) > iou_threshold {
                    suppressed[j] = true;
                }
            }
        }

        keep
    }

    /// Intersection over Union
    /// Optimized: Simplified redundant max(0.0) for valid boxes
    fn iou(&self, a: &FaceBox, b: &FaceBox) -> f32 {
        let x1 = a.x.max(b.x);
        let y1 = a.y.max(b.y);
        let x2 = (a.x + a.width).min(b.x + b.width);
        let y2 = (a.y + a.height).min(b.y + b.height);

        if x2 <= x1 || y2 <= y1 {
            return 0.0;
        }

        let inter_area = (x2 - x1) * (y2 - y1);
        let a_area = a.width * a.height;
        let b_area = b.width * b.height;

        inter_area / (a_area + b_area - inter_area)
    }
}

/// Shared face engine handle. Face indexing now uses its own worker pool;
/// this state is kept for command-injection API compatibility.
#[derive(Clone)]
#[allow(dead_code)]
pub struct FaceState(pub std::sync::Arc<Mutex<FaceEngine>>);

pub fn run_face_indexing(
    app_handle: AppHandle,
    _face_state: FaceState,
    cancel_token_struct: FaceIndexCancellation,
    status_token_struct: FaceIndexingStatus,
    progress_token_struct: FaceIndexProgressState,
    cluster_epsilon: Option<f32>,
) -> Result<(), String> {
    let cancel_token = cancel_token_struct.0.clone();
    let status_token = status_token_struct.0.clone();
    let progress_token = progress_token_struct.0.clone();
    // Use provided epsilon or default to 0.42
    let epsilon = cluster_epsilon.unwrap_or(0.42);

    // Check if already running
    {
        let mut running = status_token.lock().unwrap();
        if *running {
            return Err("Face indexing is already running".to_string());
        }
        *running = true;
    }

    // Reset cancellation flag
    *cancel_token.lock().unwrap() = false;

    // Reset progress
    {
        let mut progress = progress_token.lock().unwrap();
        progress.current = 0;
        progress.total = 0;
        progress.faces_found = 0;
        progress.phase = "indexing".to_string();
    }

    tauri::async_runtime::spawn(async move {
        // 1. Initialization
        let reset_status = || {
            if let Ok(mut running) = status_token.lock() {
                *running = false;
            }
        };

        // Models are loaded lazily per worker inside the pool (step 3);
        // the shared FaceState stays available for other callers.

        // 2. Preparation (Get files and stats)
        let (processed_count, existing_faces_count) = match t_sqlite::Face::get_stats() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Failed to get stats: {}", e);
                (0, 0)
            }
        };

        let files = match t_sqlite::Face::get_unprocessed_image_files() {
            Ok(f) => f,
            Err(e) => {
                eprintln!("Failed to get unprocessed files: {}", e);
                let _ = app_handle.emit(
                    "face_index_finished",
                    serde_json::json!({
                        "total_faces": 0,
                        "total_persons": 0,
                        "cancelled": false,
                        "error": e
                    }),
                );
                reset_status();
                return;
            }
        };

        let total_files = processed_count + files.len();
        let mut total_faces = existing_faces_count;
        let mut current = processed_count;

        // Init progress
        {
            let mut progress = progress_token.lock().unwrap();
            progress.total = total_files;
            progress.current = current;
            progress.faces_found = total_faces;
            progress.phase = "indexing".to_string();
        }

        let _ = app_handle.emit(
            "face_index_progress",
            serde_json::json!({
                "current": current,
                "total": total_files,
                "faces_found": total_faces,
                "phase": "indexing"
            }),
        );

        // 3. Image processing via a worker pool.
        //
        // The original implementation locked one shared FaceEngine and
        // processed images strictly serially. This pool gives every worker
        // its own engine instance so detection and embedding run in parallel
        // across CPU cores; the producer (this thread) prefetches thumbnail
        // bytes so workers only compute.
        let mut cancelled = false;
        let db_conn = match t_sqlite::open_conn() {
            Ok(conn) => conn,
            Err(e) => {
                eprintln!("Failed to open DB connection for face indexing: {}", e);
                let _ = app_handle.emit(
                    "face_index_finished",
                    serde_json::json!({
                        "total_faces": 0,
                        "total_persons": 0,
                        "cancelled": false,
                        "error": e
                    }),
                );
                reset_status();
                return;
            }
        };

        let mut pending_writes: Vec<PendingFaceWrite> = Vec::new();

        // Probe GPU once per indexing run. Hardware-agnostic: any failure
        // (no DX12 device, no device meaningfully faster than CPU, env
        // opt-out) silently keeps the M2 CPU pool behavior. The probe also
        // picks the winning DXGI adapter id, since device 0 is often the
        // iGPU on hybrid-GPU laptops.
        let model_dir = app_handle
            .path()
            .resolve("models", tauri::path::BaseDirectory::Resource)
            .ok();
        let gpu_device = if lap_face_gpu_disabled() || !cfg!(windows) {
            None
        } else {
            model_dir
                .as_deref()
                .and_then(|dir| probe_directml(dir, 3))
        };
        if let Some(device) = gpu_device {
            eprintln!(
                "[face-index] GPU mode: {} DirectML workers on device {device}",
                face_gpu_worker_count()
            );
        }

        let worker_count = if gpu_device.is_some() {
            face_gpu_worker_count()
        } else {
            face_worker_count()
        };
        let intra_threads = face_worker_intra_threads(worker_count);
        let queue = Arc::new(TaskQueue::new());
        let (result_tx, result_rx) = mpsc::channel::<FaceTaskOutcome>();

        let mut workers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let queue = Arc::clone(&queue);
            let result_tx = result_tx.clone();
            let worker_model_dir = model_dir.clone();
            let worker_cancel = cancel_token.clone();
            workers.push(std::thread::spawn(move || {
                let mut engine = FaceEngine::new();
                let mut loaded = false;
                while let Some(task) = queue.pop() {
                    // Keep cancel response fast: skip remaining work promptly.
                    if *worker_cancel.lock().unwrap() {
                        break;
                    }
                    if !loaded {
                        let load_result = match worker_model_dir.as_deref() {
                            Some(dir) => engine.load_models_from_dir_with_gpu(
                                dir,
                                intra_threads,
                                gpu_device.is_some(),
                                gpu_device.unwrap_or(0),
                            ),
                            None => Err("models resource directory unavailable".to_string()),
                        };
                        if let Err(e) = load_result {
                            eprintln!("Face worker failed to load models: {}", e);
                            let _ = result_tx.send(FaceTaskOutcome::WorkerStopped(e));
                            break;
                        }
                        loaded = true;
                    }
                    let process_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || match &task.source {
                            FaceImageSource::Bytes(bytes) => engine.process_image_from_bytes(bytes),
                            FaceImageSource::Path(path) => engine.process_image(path),
                        },
                    ));
                    // A panicked worker must not keep using the corrupted engine.
                    let result = match process_result {
                        Ok(result) => result,
                        Err(_) => {
                            let _ = result_tx.send(FaceTaskOutcome::WorkerStopped(
                                "worker panicked while processing an image".to_string(),
                            ));
                            break;
                        }
                    };
                    let done = FaceTaskOutcome::Done {
                        file_id: task.file_id,
                        original_width: task.original_width,
                        original_height: task.original_height,
                        used_thumb: matches!(task.source, FaceImageSource::Bytes(_)),
                        result,
                    };
                    if result_tx.send(done).is_err() {
                        break;
                    }
                }
            }));
        }
        // Workers exit once the queue is closed and drained; dropping the
        // producer's sender lets the consumer observe completion.
        drop(result_tx);

        // Producer: prefetch thumbnail bytes and enqueue compute tasks.
        'produce: for (file_id, file_path, width, height) in files {
            if *cancel_token.lock().unwrap() {
                cancelled = true;
                break 'produce;
            }

            // Prefer the stored thumbnail; workers should not wait on disk IO.
            let thumb = t_sqlite::AThumb::fetch(file_id);
            // Reading the online-only original would download it; retry once it is local.
            if !matches!(&thumb, Ok(Some(t)) if t.thumb_data.is_some())
                && crate::t_utils::is_cloud_only_path(&file_path)
            {
                continue;
            }

            let source = match thumb {
                Ok(Some(thumb)) if thumb.thumb_data.is_some() => {
                    FaceImageSource::Bytes(thumb.thumb_data.unwrap())
                }
                _ => {
                    if !crate::t_utils::content_readable(&file_path) {
                        continue;
                    }
                    FaceImageSource::Path(file_path.clone())
                }
            };

            queue.push(FaceTask {
                file_id,
                original_width: width,
                original_height: height,
                source,
            });
        }
        queue.close();

        // Consumer: collect outcomes and write results in batches.
        while let Ok(outcome) = result_rx.recv() {
            match outcome {
                FaceTaskOutcome::WorkerStopped(reason) => {
                    eprintln!("Face worker stopped early: {}", reason);
                }
                FaceTaskOutcome::Done {
                    file_id,
                    original_width: width,
                    original_height: height,
                    used_thumb,
                    result,
                } => {
                    current += 1;

                    match result {
                        Ok((mut faces, (proc_w, proc_h))) => {
                            // If we processed a thumbnail, scale the bbox back
                            // to the original size.
                            if used_thumb {
                                let scale_x = width as f32 / proc_w as f32;
                                let scale_y = height as f32 / proc_h as f32;

                                for face in &mut faces {
                                    face.bbox.x *= scale_x;
                                    face.bbox.y *= scale_y;
                                    face.bbox.width *= scale_x;
                                    face.bbox.height *= scale_y;
                                }
                            }

                            let has_faces = !faces.is_empty();
                            let status = if has_faces { 1 } else { 2 };

                            let mut face_rows = Vec::with_capacity(faces.len());
                            for face_data in &faces {
                                let bbox_json = serde_json::json!({
                                    "x": face_data.bbox.x,
                                    "y": face_data.bbox.y,
                                    "width": face_data.bbox.width,
                                    "height": face_data.bbox.height,
                                    "confidence": face_data.bbox.confidence,
                                })
                                .to_string();
                                face_rows.push((bbox_json, face_data.embedding.clone()));
                            }
                            pending_writes.push((file_id, status, face_rows));
                        }
                        Err(e) => {
                            eprintln!("Failed to process image: {}", e);
                            // Status 2 means the image was processed without a
                            // face result, so resume will not retry it.
                            pending_writes.push((file_id, 2, Vec::new()));
                        }
                    }

                    // Batch DB writes: one transaction per 32 images instead of
                    // one transaction per image.
                    if pending_writes.len() >= 32 {
                        flush_pending_face_writes(
                            &db_conn,
                            &mut pending_writes,
                            &mut total_faces,
                        );
                    }

                    // Periodic progress update (every 10 files or at end)
                    if current % 10 == 0 || current == total_files {
                        {
                            let mut progress = progress_token.lock().unwrap();
                            progress.current = current;
                            progress.faces_found = total_faces;
                        }

                        let _ = app_handle.emit(
                            "face_index_progress",
                            serde_json::json!({
                                "current": current,
                                "total": total_files,
                                "faces_found": total_faces,
                                "phase": "indexing"
                            }),
                        );
                    }
                }
            }
        }

        // Wait for all workers to exit, then flush whatever was gathered
        // (including results computed before a cancel).
        for worker in workers {
            let _ = worker.join();
        }
        flush_pending_face_writes(&db_conn, &mut pending_writes, &mut total_faces);

        if cancelled {
            let _ = app_handle.emit(
                "face_index_finished",
                serde_json::json!({
                    "total_faces": total_faces,
                    "total_persons": 0,
                    "cancelled": true
                }),
            );
            reset_status();
            return;
        }

        // 4. Clustering
        {
            let mut progress = progress_token.lock().unwrap();
            progress.phase = "clustering".to_string();
        }

        let _ = app_handle.emit(
            "face_index_progress",
            serde_json::json!({
                "current": total_files,
                "total": total_files,
                "faces_found": total_faces,
                "phase": "clustering"
            }),
        );

        let cancel_token_cluster = cancel_token.clone();
        let total_persons = match t_cluster::cluster_faces(
            epsilon,
            |progress| {
                let _ = app_handle.emit(
                    "cluster_progress",
                    serde_json::json!({
                        "phase": progress.phase,
                        "current": progress.current,
                        "total": progress.total,
                    }),
                );
            },
            || {
                // Check if user has cancelled
                *cancel_token_cluster.lock().unwrap()
            },
        ) {
            Ok(count) => count,
            Err(e) => {
                eprintln!("Clustering failed: {}", e);
                0
            }
        };
        let cancelled_during_cluster = *cancel_token.lock().unwrap();

        // 5. Finished
        let _ = app_handle.emit(
            "face_index_finished",
            serde_json::json!({
                "total_faces": total_faces,
                "total_persons": total_persons,
                "cancelled": cancelled_during_cluster
            }),
        );
        reset_status();
    });

    Ok(())
}

#[cfg(test)]
mod face_bench {
    //! Real-sample face-indexing benchmark (serial baseline vs worker pool).
    //!
    //! Requires local models (`resources/models`) and a sample image
    //! directory. Skipped by default; run with:
    //!
    //!   FACE_BENCH_DIR=D:/2006 FACE_BENCH_N=300 \
    //!   cargo test bench_serial_vs_pool -- --ignored --nocapture
    //!
    //! Images are pre-decoded once and resized to ~512px JPEG bytes, which
    //! matches the thumbnails the real indexing pipeline feeds to workers, so
    //! both phases measure pure detection+embedding compute (no disk IO).

    use super::{
        FaceEngine, FaceImageSource, FaceTask, FaceTaskOutcome, TaskQueue,
        face_gpu_worker_count, face_worker_count, face_worker_intra_threads, probe_directml,
    };
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::sync::mpsc;
    use std::time::Instant;

    fn collect_samples(dir: &Path, limit: usize) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for entry in walkdir::WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            let ext = entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
                files.push(entry.path().to_path_buf());
                if files.len() >= limit {
                    break;
                }
            }
        }
        files
    }

    fn prepare_thumb_bytes(paths: &[PathBuf]) -> Vec<Vec<u8>> {
        paths
            .iter()
            .filter_map(|p| {
                let img = image::open(p).ok()?;
                let small = if img.width() > 512 || img.height() > 512 {
                    img.resize(512, 512, image::imageops::FilterType::Triangle)
                } else {
                    img
                };
                let mut buf = Cursor::new(Vec::new());
                small.write_to(&mut buf, image::ImageFormat::Jpeg).ok()?;
                Some(buf.into_inner())
            })
            .collect()
    }

    fn model_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("models")
    }

    fn run_serial(samples: &[Vec<u8>], intra: usize) -> (usize, std::time::Duration) {
        let mut engine = FaceEngine::new();
        engine
            .load_models_from_dir_with_gpu(&model_dir(), intra, false, 0)
            .expect("failed to load models");
        let mut faces = 0usize;
        let start = Instant::now();
        for bytes in samples {
            if let Ok((found, _)) = engine.process_image_from_bytes(bytes) {
                faces += found.len();
            }
        }
        (faces, start.elapsed())
    }

    fn run_pool(
        samples: &[Vec<u8>],
        cancelled: Arc<Mutex<bool>>,
        gpu: Option<i32>,
    ) -> (usize, std::time::Duration, usize) {
        let worker_count = if gpu.is_some() {
            face_gpu_worker_count()
        } else {
            face_worker_count()
        };
        let intra = face_worker_intra_threads(worker_count);
        let queue = Arc::new(TaskQueue::new());
        let (result_tx, result_rx) = mpsc::channel::<FaceTaskOutcome>();

        let mut workers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let queue = Arc::clone(&queue);
            let result_tx = result_tx.clone();
            let cancel = Arc::clone(&cancelled);
            let dir = model_dir();
            workers.push(std::thread::spawn(move || {
                let mut engine = FaceEngine::new();
                let mut loaded = false;
                while let Some(task) = queue.pop() {
                    if *cancel.lock().unwrap() {
                        break;
                    }
                    if !loaded {
                        if engine
                            .load_models_from_dir_with_gpu(&dir, intra, gpu.is_some(), gpu.unwrap_or(0))
                            .is_err()
                        {
                            let _ = result_tx.send(FaceTaskOutcome::WorkerStopped(
                                "model load failed".to_string(),
                            ));
                            break;
                        }
                        loaded = true;
                    }
                    let bytes = match &task.source {
                        FaceImageSource::Bytes(bytes) => bytes.clone(),
                        FaceImageSource::Path(_) => continue,
                    };
                    let outcome = std::panic::catch_unwind(
                        std::panic::AssertUnwindSafe(|| engine.process_image_from_bytes(&bytes)),
                    );
                    let result = match outcome {
                        Ok(result) => result,
                        Err(_) => {
                            let _ = result_tx.send(FaceTaskOutcome::WorkerStopped(
                                "worker panicked".to_string(),
                            ));
                            break;
                        }
                    };
                    let done = FaceTaskOutcome::Done {
                        file_id: task.file_id,
                        original_width: task.original_width,
                        original_height: task.original_height,
                        used_thumb: true,
                        result,
                    };
                    if result_tx.send(done).is_err() {
                        break;
                    }
                }
            }));
        }
        drop(result_tx);

        // Producer: enqueue all samples in-memory (no disk IO in the timed path).
        let start = Instant::now();
        for (i, bytes) in samples.iter().enumerate() {
            queue.push(FaceTask {
                file_id: i as i64,
                original_width: 0,
                original_height: 0,
                // Cloned per task so workers consume owned bytes; the clone
                // happens before the timed hot loop at the caller, and here
                // it is part of enqueueing, not inference.
                source: FaceImageSource::Bytes(bytes.clone()),
            });
        }
        queue.close();

        let mut faces = 0usize;
        let mut processed = 0usize;
        while let Ok(outcome) = result_rx.recv() {
            if let FaceTaskOutcome::Done { result, .. } = outcome {
                processed += 1;
                if let Ok((found, _)) = result {
                    faces += found.len();
                }
            }
        }
        for w in workers {
            let _ = w.join();
        }
        (faces, start.elapsed(), processed)
    }

    #[test]
    #[ignore]
    fn bench_serial_vs_pool() {
        let dir = std::env::var("FACE_BENCH_DIR").unwrap_or_else(|_| "D:/2006".to_string());
        let n: usize = std::env::var("FACE_BENCH_N")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);

        let dir = PathBuf::from(dir);
        assert!(dir.exists(), "FACE_BENCH_DIR does not exist: {}", dir.display());
        let samples = collect_samples(&dir, n);
        assert!(!samples.is_empty(), "no jpg/png samples found in {}", dir.display());
        let samples = prepare_thumb_bytes(&samples);
        let count = samples.len();
        println!("samples: {count} (from {})", dir.display());
        println!(
            "cores: {:?}, pool workers: {}, intra/worker: {}",
            std::thread::available_parallelism().map(|v| v.get()).ok(),
            face_worker_count(),
            face_worker_intra_threads(face_worker_count()),
        );

        // Warm-up: first ONNX inference includes lazy graph init; exclude it
        // from both phases by processing a few images first.
        {
            let mut engine = FaceEngine::new();
            engine
                .load_models_from_dir_with_gpu(&model_dir(), 2, false, 0)
                .expect("load models");
            for bytes in samples.iter().take(3) {
                let _ = engine.process_image_from_bytes(bytes);
            }
        }

        // Serial baseline: one engine, intra threads like the old default (4).
        let (serial_faces, serial_t) = run_serial(&samples, 4);
        println!(
            "serial : {:>10.2?}  faces={serial_faces}  ({:.1} ms/img)",
            serial_t,
            serial_t.as_secs_f64() * 1000.0 / count as f64,
        );

        // Parallel: the M2 worker-pool concurrency rules (CPU engines).
        let cancelled = Arc::new(Mutex::new(false));
        let (pool_faces, pool_t, pool_processed) = run_pool(&samples, cancelled, None);
        println!(
            "pool   : {:>10.2?}  faces={pool_faces}  ({:.1} ms/img)  processed={pool_processed}",
            pool_t,
            pool_t.as_secs_f64() * 1000.0 / count as f64,
        );

        let speedup = serial_t.as_secs_f64() / pool_t.as_secs_f64();
        println!("speedup: {speedup:.2}x");
        assert_eq!(pool_processed, count, "pool must process every sample");
        if pool_faces != serial_faces {
            eprintln!("WARN: pool faces {pool_faces} != serial faces {serial_faces}");
        }

        // GPU: the dummy-inference probe decides (Windows only), so a
        // GPU-less machine prints the skip line instead of pretending. The
        // probe also picks the winning adapter id on hybrid-GPU machines.
        let gpu_device = if cfg!(windows) {
            probe_directml(&model_dir(), 3)
        } else {
            None
        };
        if let Some(device) = gpu_device {
            let gpu_cancelled = Arc::new(Mutex::new(false));
            let (gpu_faces, gpu_t, gpu_processed) = run_pool(&samples, gpu_cancelled, Some(device));
            println!(
                "gpu    : {:>10.2?}  faces={gpu_faces}  ({:.1} ms/img)  processed={gpu_processed}",
                gpu_t,
                gpu_t.as_secs_f64() * 1000.0 / count as f64,
            );
            println!(
                "gpu speedup vs serial: {:.2}x  vs cpu-pool: {:.2}x",
                serial_t.as_secs_f64() / gpu_t.as_secs_f64(),
                pool_t.as_secs_f64() / gpu_t.as_secs_f64(),
            );
            assert_eq!(gpu_processed, count, "gpu pool must process every sample");
            if gpu_faces != serial_faces {
                eprintln!("WARN: gpu faces {gpu_faces} != serial faces {serial_faces}");
            }
        } else {
            println!("gpu    : skipped (DirectML not effective on this machine)");
        }
    }
}
