/**
 * Face Recognition module
 * Handles face detection (RetinaFace) and embedding (MobileFaceNet) using ONNX Runtime.
 */
use crate::{t_cluster, t_common, t_sqlite, t_utils};
use image::DynamicImage;
use ndarray::Array;
use ort::{
    inputs,
    session::{Session, builder::GraphOptimizationLevel},
    value::Value,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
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
    /// Quality proxy in [0, 1] from detection confidence, crop size and sharpness.
    /// Used to weight clustering edges and skip unreliable faces.
    #[serde(default = "default_face_quality")]
    pub quality: f32,
}

fn default_face_quality() -> f32 {
    1.0
}

struct Anchor {
    cx: f32,
    cy: f32,
}

/// Which detector to load.
///
/// SCRFD-10GF (`det_10g.onnx`) finds ~60% more faces than the 500MF model at
/// the same confidence gate on real archive photos, which matters far more for
/// clustering than the extra inference cost. `LAP_FACE_DET_MODEL=fast` forces
/// the light model (useful on weak CPUs); the light model is also the fallback
/// when the high-quality file is absent.
pub(crate) fn detect_model_path(model_dir: &std::path::Path) -> std::path::PathBuf {
    let hq = model_dir.join(crate::t_common::DETECTION_MODEL_HQ);
    let light = model_dir.join(crate::t_common::DETECTION_MODEL);
    let force_fast = std::env::var("LAP_FACE_DET_MODEL")
        .is_ok_and(|v| v.eq_ignore_ascii_case("fast") || v == "500m");
    if !force_fast && hq.exists() {
        hq
    } else {
        light
    }
}

/// ArcFace 5-point reference template for a 112x112 aligned crop
/// (left eye, right eye, nose, left mouth corner, right mouth corner).
#[rustfmt::skip]
const ARCFACE_TEMPLATE: [(f32, f32); 5] = [
    (38.2946, 51.6963),
    (73.5318, 51.5014),
    (56.0252, 71.7366),
    (41.5493, 92.3655),
    (70.7299, 92.2041),
];

/// Similarity transform (uniform scale + rotation + translation, no reflection)
/// in the complex plane: `dst = k * (src - src_mean) + dst_mean` with `k = a + bi`.
struct SimilarityTransform {
    a: f32,
    b: f32,
    src_mean: (f32, f32),
    dst_mean: (f32, f32),
}

impl SimilarityTransform {
    fn estimate(src: &[(f32, f32)], dst: &[(f32, f32)]) -> Option<Self> {
        if src.len() != dst.len() || src.len() < 2 {
            return None;
        }
        let n = src.len() as f32;
        let mut src_mean = (0.0f32, 0.0f32);
        let mut dst_mean = (0.0f32, 0.0f32);
        for (s, d) in src.iter().zip(dst.iter()) {
            if !s.0.is_finite() || !s.1.is_finite() || !d.0.is_finite() || !d.1.is_finite() {
                return None;
            }
            src_mean.0 += s.0;
            src_mean.1 += s.1;
            dst_mean.0 += d.0;
            dst_mean.1 += d.1;
        }
        src_mean = (src_mean.0 / n, src_mean.1 / n);
        dst_mean = (dst_mean.0 / n, dst_mean.1 / n);

        // k = sum(dst' * conj(src')) / sum(|src'|^2)
        let (mut num_a, mut num_b, mut den) = (0.0f32, 0.0f32, 0.0f32);
        for (s, d) in src.iter().zip(dst.iter()) {
            let sx = s.0 - src_mean.0;
            let sy = s.1 - src_mean.1;
            let dx = d.0 - dst_mean.0;
            let dy = d.1 - dst_mean.1;
            num_a += dx * sx + dy * sy;
            num_b += dy * sx - dx * sy;
            den += sx * sx + sy * sy;
        }
        if den <= f32::EPSILON {
            return None;
        }
        let a = num_a / den;
        let b = num_b / den;
        if !a.is_finite() || !b.is_finite() {
            return None;
        }
        Some(Self {
            a,
            b,
            src_mean,
            dst_mean,
        })
    }

    /// Uniform scale factor implied by the transform.
    fn scale(&self) -> f32 {
        (self.a * self.a + self.b * self.b).sqrt()
    }

    /// Map a point from the aligned destination space back to the source image.
    fn inverse(&self, dx: f32, dy: f32) -> (f32, f32) {
        let m = self.a * self.a + self.b * self.b;
        if m <= f32::EPSILON {
            return self.src_mean;
        }
        let u = dx - self.dst_mean.0;
        let v = dy - self.dst_mean.1;
        (
            (self.a * u + self.b * v) / m + self.src_mean.0,
            (-self.b * u + self.a * v) / m + self.src_mean.1,
        )
    }
}

/// Bilinear RGB sample with edge clamping.
fn sample_bilinear(rgb: &image::RgbImage, x: f32, y: f32) -> [f32; 3] {
    let max_x = rgb.width().saturating_sub(1) as f32;
    let max_y = rgb.height().saturating_sub(1) as f32;
    let x = x.clamp(0.0, max_x);
    let y = y.clamp(0.0, max_y);
    let x0 = t_utils::px_u32(x.floor());
    let y0 = t_utils::px_u32(y.floor());
    let x1 = (x0 + 1).min(rgb.width().saturating_sub(1));
    let y1 = (y0 + 1).min(rgb.height().saturating_sub(1));
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let p00 = rgb.get_pixel(x0, y0).0;
    let p10 = rgb.get_pixel(x1, y0).0;
    let p01 = rgb.get_pixel(x0, y1).0;
    let p11 = rgb.get_pixel(x1, y1).0;
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
        let bottom = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
        out[c] = top * (1.0 - fy) + bottom * fy;
    }
    out
}

/// Zoom a 112x112 aligned crop by `factor` and re-centre it: a mild 1.15x
/// pass gives small faces extra detail without changing the model input size.
fn rescale_crop_centered(rgb: &image::RgbImage, factor: f32) -> image::RgbImage {
    let size = 112u32;
    let target = t_utils::px_u32((size as f32 * factor).round()).max(size);
    let resized = image::imageops::resize(rgb, target, target, image::imageops::FilterType::Triangle);
    let offset = (target - size) / 2;
    image::imageops::crop_imm(&resized, offset, offset, size, size).to_image()
}

/// Build one (3,112,112) embedding input plane from a face crop. The mirror
/// is folded into the write pattern exactly as the original per-pixel path
/// did, so batched and sequential runs see byte-identical inputs.
fn build_embed_plane(rgb_face: &image::RgbImage, flip: bool) -> Array<f32, ndarray::Ix3> {
    // Normalize: (pixel - 127.5) / 128.0
    let mut array = Array::zeros((3, 112, 112));
    let area = 112 * 112;
    let (offset_g, offset_b, width) = (area, area * 2, 112usize);

    if let Some(slice) = array.as_slice_mut() {
        for (x, y, pixel) in rgb_face.enumerate_pixels() {
            if x as usize >= width || y as usize >= 112 {
                continue;
            }
            let r = (pixel[0] as f32 - 127.5) / 128.0;
            let g = (pixel[1] as f32 - 127.5) / 128.0;
            let b = (pixel[2] as f32 - 127.5) / 128.0;
            let dst_x = if flip { width - 1 - x as usize } else { x as usize };
            let idx = (y as usize) * width + dst_x;

            slice[idx] = r;
            slice[offset_g + idx] = g;
            slice[offset_b + idx] = b;
        }
    } else {
        for (fx, fy, pixel) in rgb_face.enumerate_pixels() {
            if fx as usize >= 112 || fy as usize >= 112 {
                continue;
            }
            let r = (pixel[0] as f32 - 127.5) / 128.0;
            let g = (pixel[1] as f32 - 127.5) / 128.0;
            let b = (pixel[2] as f32 - 127.5) / 128.0;
            let dst_x = if flip { 111 - fx as usize } else { fx as usize };

            array[[0, fy as usize, dst_x]] = r;
            array[[1, fy as usize, dst_x]] = g;
            array[[2, fy as usize, dst_x]] = b;
        }
    }
    array
}

/// L2-normalize one raw embedding row.
fn normalize_embedding(row: &[f32]) -> Result<Vec<f32>, String> {
    let norm: f32 = row.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        return Err("Invalid face embedding norm".to_string());
    }
    Ok(row.iter().map(|x| x / norm).collect())
}

/// Adaptive multi-scale TTA trigger: only small or clearly yawed faces pay
/// for the third forward pass.
fn is_small_or_yawed_face(bbox: &FaceBox) -> bool {
    if bbox.width.min(bbox.height) < 64.0 {
        return true;
    }
    let Some(points) = bbox.landmarks.as_ref() else {
        return false;
    };
    if points.len() != 5 {
        return false;
    }
    let eye_dist = (points[1].0 - points[0].0).hypot(points[1].1 - points[0].1).max(1.0);
    let left = (points[2].0 - points[0].0).abs();
    let right = (points[1].0 - points[2].0).abs();
    (left - right).abs() / eye_dist > 0.35
}

/// Warp a face onto the ArcFace 112x112 template using its 5 keypoints
/// (insightface `norm_crop` equivalent). Returns `None` when landmarks are
/// missing or the estimated transform is implausible, so the caller can fall
/// back to the legacy box crop.
fn align_face_to_template(img: &DynamicImage, bbox: &FaceBox) -> Option<image::RgbImage> {
    const SIZE: u32 = 112;
    let landmarks = bbox.landmarks.as_ref()?;
    if landmarks.len() != 5 {
        return None;
    }
    let transform = SimilarityTransform::estimate(landmarks, &ARCFACE_TEMPLATE)?;
    // The template spans ~32px between the eyes at 112px; a scale far outside
    // this band means the keypoints are garbage (glare, motion blur, occluded).
    let scale = transform.scale();
    if !(0.2..=10.0).contains(&scale) {
        return None;
    }
    let rgb = img.to_rgb8();
    let mut out = image::RgbImage::new(SIZE, SIZE);
    for dy in 0..SIZE {
        for dx in 0..SIZE {
            // Pixel centres: the template coordinates are in +/-0.5 shifted
            // pixel space, so add 0.5 when sampling.
            let (sx, sy) = transform.inverse(dx as f32 + 0.5, dy as f32 + 0.5);
            let px = sample_bilinear(&rgb, sx - 0.5, sy - 0.5);
            out.put_pixel(
                dx,
                dy,
                image::Rgb([
                    t_utils::px_u8(px[0].round().clamp(0.0, 255.0)),
                    t_utils::px_u8(px[1].round().clamp(0.0, 255.0)),
                    t_utils::px_u8(px[2].round().clamp(0.0, 255.0)),
                ]),
            );
        }
    }
    Some(out)
}

/// Legacy padded box crop resized to 112x112 (no alignment).
fn box_crop_face(img: &DynamicImage, bbox: &FaceBox) -> image::RgbImage {
    let padding = 0.2;
    let x = t_utils::px_u32((bbox.x - bbox.width * padding).max(0.0));
    let y = t_utils::px_u32((bbox.y - bbox.height * padding).max(0.0));
    let w = t_utils::px_u32(bbox.width * (1.0 + 2.0 * padding));
    let h = t_utils::px_u32(bbox.height * (1.0 + 2.0 * padding));
    let max_x = (x + w).min(img.width());
    let max_y = (y + h).min(img.height());
    let crop = img.crop_imm(x, y, max_x.saturating_sub(x), max_y.saturating_sub(y));
    crop.resize_exact(
        112,
        112,
        image::imageops::FilterType::Triangle,
    )
    .into_rgb8()
}

/// Load an image for face analysis.
///
/// JPEG originals are decoded with libjpeg-turbo scaled decoding targeted at
/// the detection input size (~640px), avoiding full-size decode of large
/// photos (a 50MP image decodes ~64x less data on the 1/8 scale). Other
/// formats fall back to the generic decoder.
fn load_for_face_analysis(path: &str) -> Result<DynamicImage, String> {
    load_for_face_analysis_with_target(path, 640)
}

fn load_for_face_analysis_with_target(path: &str, target: u32) -> Result<DynamicImage, String> {
    if crate::t_image::is_jpeg_path(path) {
        if let Ok((bytes, width, height)) =
            crate::t_jpeg::decode_rgb8_scaled(path, target, target)
        {
            if let Some(rgb) = image::RgbImage::from_raw(width, height, bytes) {
                return Ok(DynamicImage::ImageRgb8(rgb));
            }
        }
        // fall through to the generic decoder on failure
    }
    image::open(path).map_err(|e| format!("Failed to open image: {e}"))
}

type PendingFaceWrite = (i64, i32, Vec<(String, Vec<f32>)>);

/// Time spent per processing stage, accumulated over many images. Reported by
/// `lap bench` so the cost split (decode vs detect vs embed) is measured rather
/// than guessed — that split is what decides whether batching or a separate
/// decode stage can still buy anything.
#[derive(Default, Clone, Copy)]
pub(crate) struct StageTimings {
    pub decode_ns: u64,
    pub detect_ns: u64,
    pub embed_ns: u64,
}

impl StageTimings {
    pub(crate) fn merge(&mut self, other: &StageTimings) {
        self.decode_ns += other.decode_ns;
        self.detect_ns += other.detect_ns;
        self.embed_ns += other.embed_ns;
    }
}

/// Write a batch of face results in a single transaction. Batching reduces
/// fsync overhead from one transaction per image to one per batch.
/// One newly stored face handed to the incremental assigner.
struct StoredFaceRow {
    face_id: i64,
    embedding: Vec<f32>,
    quality: f32,
}

fn flush_pending_face_writes(
    db_conn: &rusqlite::Connection,
    pending: &mut Vec<PendingFaceWrite>,
    total_faces: &mut usize,
    model_tag: &str,
) -> Vec<StoredFaceRow> {
    let mut stored: Vec<StoredFaceRow> = Vec::new();
    if pending.is_empty() {
        return stored;
    }
    let tx = match db_conn.unchecked_transaction() {
        Ok(tx) => tx,
        Err(e) => {
            eprintln!("Failed to begin face write batch: {e}");
            pending.clear();
            return stored;
        }
    };
    for (file_id, status, faces) in pending.iter() {
        if let Err(e) = t_sqlite::Face::mark_scanned_with_conn(&tx, *file_id, *status) {
            eprintln!("Failed to mark file {file_id} as scanned: {e}");
            continue;
        }
        for (bbox_json, embedding) in faces {
            match t_sqlite::Face::add_with_conn_tagged(&tx, *file_id, bbox_json, embedding, model_tag)
            {
                Ok(face_id) => {
                    *total_faces += 1;
                    // P1-1: keep the new face for the incremental assigner so
                    // it lands on an existing person without a full recluster.
                    stored.push(StoredFaceRow {
                        face_id,
                        embedding: embedding.clone(),
                        quality: crate::t_cluster::parse_face_quality(bbox_json),
                    });
                }
                Err(e) => eprintln!("Failed to store face: {e}"),
            }
        }
    }
    if let Err(e) = tx.commit() {
        eprintln!("Failed to commit face write batch: {e}");
    }
    pending.clear();
    stored
}

/// One pending face-index task.
struct FaceTask {
    file_id: i64,
    original_width: i64,
    original_height: i64,
    source: FaceImageSource,
    /// Local original path, kept alongside thumbnail bytes so small faces can
    /// be re-embedded from a higher-resolution decode. None for cloud-only files.
    original_path: Option<String>,
}

enum FaceImageSource {
    /// Stored thumbnail bytes (preferred; already in memory).
    Bytes(Vec<u8>),
    /// Original file on disk (fallback when no thumbnail is available).
    Path(String),
}

/// Decide whether a finished thumbnail pass needs the stage-2 refinement
/// (re-decode the original at a face-scaled target, re-detect, re-embed).
/// Shared by the production worker and the bench so `lap bench --refine`
/// measures the same work production does. Returns `(path, decode_target)`.
pub(crate) fn refine_decision(
    original_path: Option<&str>,
    original_width: i64,
    original_height: i64,
    processed: (u32, u32),
    faces: &[FaceData],
) -> Option<(String, u32)> {
    let path = original_path?;
    let has_small_face = faces
        .iter()
        .any(|face| face.bbox.width.min(face.bbox.height) < t_common::REFINE_FACE_MIN_SIDE);
    if !has_small_face {
        return None;
    }
    let original_larger = original_width.max(original_height) > i64::from(processed.0.max(processed.1)) + 64;
    if !original_larger {
        return None;
    }
    // The refine pass no longer re-detects — it re-embeds the known faces, so
    // the decode target only needs enough pixels for the smallest face to
    // reach ~160px (ArcFace works from a 112px template; 160 leaves margin
    // for landmark quantization at the thumbnail resolution).
    let min_face_side = faces
        .iter()
        .map(|face| face.bbox.width.min(face.bbox.height))
        .fold(f32::MAX, f32::min);
    let scale = (160.0 / min_face_side.max(1.0)).clamp(1.0, 4.0);
    let adaptive_target = ((((processed.0.min(processed.1) as f32) * scale)
        .ceil() as u32)
        .clamp(512, t_common::HIGH_RES_FACE_TARGET_MAX)
        // Detector stride alignment (kept: downstream code assumes it).
        / 32 * 32)
        .max(512);
    Some((path.to_string(), adaptive_target))
}

enum FaceTaskOutcome {
    /// A worker stopped prematurely (model load failure or panic). Remaining
    /// tasks stay unprocessed and are picked up by the next indexing run.
    WorkerStopped(String),
    Done {
        file_id: i64,
        original_width: i64,
        original_height: i64,
        result: Result<(Vec<FaceData>, (u32, u32)), String>,
    },
}

/// Bounded task queue shared by the face-indexing workers.
///
/// The bound is what keeps memory flat on large libraries: each task holds the
/// thumbnail bytes it will process, so without a bound the producer would
/// buffer the whole library in memory before the slowest worker is done.
/// `workers` counts live consumers, so a producer blocked on a full queue
/// returns instead of deadlocking when every worker has exited.
struct TaskQueue {
    state: Mutex<TaskQueueState>,
    not_empty: Condvar,
    not_full: Condvar,
    capacity: usize,
}

struct TaskQueueState {
    tasks: std::collections::VecDeque<FaceTask>,
    closed: bool,
    workers: usize,
}

impl TaskQueue {
    fn with_capacity(capacity: usize, workers: usize) -> Self {
        Self {
            state: Mutex::new(TaskQueueState {
                tasks: std::collections::VecDeque::new(),
                closed: false,
                workers,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            capacity: capacity.max(1),
        }
    }

    /// Enqueue a task, blocking while the queue is full. Returns false when the
    /// queue is closed or no consumer is left, so the producer stops instead of
    /// accumulating unbounded work.
    fn push(&self, task: FaceTask) -> bool {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.closed || state.workers == 0 {
                return false;
            }
            if state.tasks.len() < self.capacity {
                state.tasks.push_back(task);
                self.not_empty.notify_one();
                return true;
            }
            // Timed wait so cancellation and worker death are observed even if
            // no notification arrives.
            let (guard, _) = self
                .not_full
                .wait_timeout(state, std::time::Duration::from_millis(250))
                .unwrap();
            state = guard;
        }
    }

    /// Blocks until a task is available. Returns None once the queue is
    /// closed and fully drained.
    fn pop(&self) -> Option<FaceTask> {
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(task) = state.tasks.pop_front() {
                self.not_full.notify_one();
                return Some(task);
            }
            if state.closed || state.workers == 0 {
                return None;
            }
            state = self.not_empty.wait(state).unwrap();
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.not_empty.notify_all();
    }

    /// Called by a worker when it exits so producers waiting on a full queue
    /// wake up and stop.
    fn worker_exited(&self) {
        let mut state = self.state.lock().unwrap();
        state.workers = state.workers.saturating_sub(1);
        self.not_full.notify_all();
    }
}

/// Decrements the queue's live-consumer count when a worker thread exits.
struct WorkerGuard {
    queue: Arc<TaskQueue>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.queue.worker_exited();
    }
}

/// Closes the task queue when the producer thread exits, including on panic, so
/// workers and the consumer always reach a terminal state.
struct ProducerGuard {
    queue: Arc<TaskQueue>,
}

impl Drop for ProducerGuard {
    fn drop(&mut self) {
        self.queue.close();
    }
}

/// Free (available) physical memory in MiB, when the platform exposes it.
///
/// Used only as a downward guardrail: if it is unavailable the pool keeps its
/// core-based size. Windows uses `GlobalMemoryStatusEx`, Linux reads
/// `/proc/meminfo`; macOS reports nothing rather than guessing.
#[cfg(windows)]
pub(crate) fn available_memory_mb() -> Option<u64> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct MemoryStatusEx {
        dwLength: u32,
        dwMemoryLoad: u32,
        ullTotalPhys: u64,
        ullAvailPhys: u64,
        ullTotalPageFile: u64,
        ullAvailPageFile: u64,
        ullTotalVirtual: u64,
        ullAvailVirtual: u64,
        ullAvailExtendedVirtual: u64,
    }

    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lpBuffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        dwLength: t_utils::sql_u32(std::mem::size_of::<MemoryStatusEx>()),
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    // SAFETY: `status` is a correctly sized, stack-allocated structure and the
    // call only writes into it.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok == 0 {
        None
    } else {
        Some(status.ullAvailPhys / (1024 * 1024))
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn available_memory_mb() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn available_memory_mb() -> Option<u64> {
    None
}

/// Below this much free memory the pool halves itself (P1-3 guardrail).
const FACE_WORKER_MEMORY_FLOOR_MB: u64 = 1024;

/// Rough per-worker memory reservation used to cap the pool by free RAM.
const FACE_WORKER_MEMORY_MB: u64 = 256;

/// Upper bound on CPU workers, whatever the core count.
const FACE_WORKER_MAX: usize = 16;

/// Bounded producer queue: keeps at most this many decoded thumbnails in flight.
const FACE_TASK_QUEUE_CAPACITY: usize = 64;

/// Adaptive worker count for face indexing.
///
/// Measured shape on a 20-core machine (`lap bench --workers N`, 150 real
/// samples): 2 workers 0.6x, 4 -> 1.3x, 6 -> 1.9x, 8 -> 2.7x, 10 -> 2.5x,
/// 12 -> 3.3x, 16 -> 3.4x, 20 -> 3.2x, 24 -> 3.0x. Concurrency therefore scales
/// best near `0.8 x cores` with a single intra-op thread per worker (more
/// workers, fewer threads each) and regresses past that point, so the rule
/// targets 80% of the cores, capped at 16 and by free memory.
pub(crate) fn face_worker_count() -> usize {
    let cores = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get);
    let target = (cores * 4 / 5).clamp(2, FACE_WORKER_MAX);
    match available_memory_mb() {
        Some(mb) => {
            // Each worker holds its own ONNX sessions; do not plan more than
            // the machine can hold.
            let budget = ((mb / FACE_WORKER_MEMORY_MB).max(2) as usize).min(FACE_WORKER_MAX);
            let workers = target.min(budget);
            if mb < FACE_WORKER_MEMORY_FLOOR_MB {
                (workers / 2).max(1)
            } else {
                workers
            }
        }
        None => target,
    }
}

/// Per-worker intra-op threads so workers * threads stay within the core
/// count. With the worker counts above this is 1 on machines with 3+ cores,
/// which measured faster than the previous "half the cores, two threads each"
/// split.
pub(crate) fn face_worker_intra_threads(workers: usize) -> usize {
    let cores = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get);
    (cores / workers.max(1)).max(1)
}

/// Whether GPU (DirectML) is disabled via env var. Default: enabled on
/// Windows; any value other than "0"/"false" keeps it on.
fn lap_face_gpu_disabled() -> bool {
    std::env::var("LAP_FACE_GPU")
        .is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false"))
}

/// Acceleration preference coming from the settings UI.
///
/// `Auto` keeps the empirical probe (GPU only when it is really faster),
/// `Cpu` never probes, and `Gpu` accepts any working DirectML device even when
/// it is not 2x faster (the user asked for it explicitly).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceAccelMode {
    Auto,
    Cpu,
    Cuda,
    DirectMl,
}

impl FaceAccelMode {
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("cpu") | Some("off") | Some("disabled") => Self::Cpu,
            Some("cuda") | Some("nvidia") => Self::Cuda,
            Some("directml") | Some("dml") => Self::DirectMl,
            // The old "gpu" value meant "any working GPU". CUDA is the
            // strongest provider and DirectML stays the fallback, so the
            // promise of the old value still holds.
            Some("gpu") | Some("force_gpu") => Self::Cuda,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
            Self::DirectMl => "directml",
        }
    }

    fn allows_gpu(self) -> bool {
        self != Self::Cpu
    }

    fn requires_gpu(self) -> bool {
        matches!(self, Self::Cuda | Self::DirectMl)
    }

    /// Whether the CUDA provider may be tried at all.
    fn allows_cuda(self) -> bool {
        matches!(self, Self::Auto | Self::Cuda)
    }

    /// Whether the DirectML provider may be tried at all.
    fn allows_directml(self) -> bool {
        matches!(self, Self::Auto | Self::DirectMl)
    }
}

/// Whether a cached decision may be reused instead of probing the machine
/// again.
///
/// The accelerator pack decides what is usable: without the pack runtime the
/// CUDA provider cannot run at all, and a newly installed pack has to be
/// probed. A CPU decision is only reused while no pack is installed, so the
/// 30-day expiry keeps working on a machine without an accelerator.
fn can_reuse_decision(
    decision: &crate::t_ep::EpDecision,
    accel_mode: FaceAccelMode,
    pack_runtime: bool,
    pack_installed: bool,
) -> bool {
    match decision.effective {
        crate::t_ep::EpKind::Cuda => {
            pack_runtime && accel_mode.allows_cuda() && decision.device.is_some()
        }
        crate::t_ep::EpKind::DirectMl => accel_mode.allows_directml(),
        crate::t_ep::EpKind::Cpu => !pack_installed,
    }
}

/// The age and the probe history of a cached decision.
///
/// A run that does not probe the machine republishes the cached decision: it
/// has to keep the age (a fresh timestamp would make the decision immortal)
/// and the probe history (an empty history would hide what was measured).
fn cached_decision_state(
    cached: Option<&crate::t_ep::EpDecision>,
) -> (Option<u64>, Vec<crate::t_ep::EpProbe>) {
    match cached {
        Some(decision) => (Some(decision.decided_at), decision.probes.clone()),
        None => (None, Vec::new()),
    }
}

/// Set once a DirectML session fails at inference time. The EP is then dropped
/// for the rest of the process instead of failing image after image (P2-3
/// runtime fallback: an OOM or driver error must not poison an entire run).
static GPU_RUNTIME_FAILED: AtomicBool = AtomicBool::new(false);

/// How many workers dropped to CPU at runtime this process. Surfaced in the
/// periodic progress log so a mid-run speed collapse ("fast, then single
/// digits") can be attributed from the log alone.
static GPU_RUNTIME_DEMOTIONS: AtomicU64 = AtomicU64::new(0);

fn gpu_runtime_failed() -> bool {
    GPU_RUNTIME_FAILED.load(Ordering::Relaxed)
}

fn note_gpu_runtime_failure(reason: &str, failed: crate::t_ep::EpKind) {
    GPU_RUNTIME_DEMOTIONS.fetch_add(1, Ordering::Relaxed);
    if !GPU_RUNTIME_FAILED.swap(true, Ordering::Relaxed) {
        crate::t_log::warn(
            "face-index",
            &format!(
                "GPU inference failed at runtime ({reason}); falling back to the CPU pool for the rest of this session"
            ),
        );
        eprintln!(
            "[face-index] GPU inference failed at runtime ({reason}); falling back to the CPU pool for the rest of this session"
        );
        // The published decision must stop naming the provider that just
        // failed: the clustering backend would ask for it again and lose
        // the accelerator for no reason. The decision keeps its age and its
        // probe history.
        crate::t_ep::demote_decision_to_cpu(failed);
    }
}

/// What the current/last indexing run actually used, surfaced by
/// `get_face_accel_info` so the settings page can show the effective path.
#[derive(Clone, serde::Serialize)]
pub struct FaceAccelInfo {
    pub requested: String,
    pub effective: String,
    pub device: Option<i32>,
    pub workers: usize,
    pub intra_threads: usize,
    pub cpu_ms: Option<f64>,
    pub gpu_ms: Option<f64>,
    pub note: Option<String>,
}

static FACE_ACCEL_STATE: OnceLock<Mutex<Option<FaceAccelInfo>>> = OnceLock::new();

fn record_accel_state(info: FaceAccelInfo) {
    let state = FACE_ACCEL_STATE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = state.lock() {
        *guard = Some(info);
    }
}

/// Effective acceleration path of the last indexing run (or probe).
pub fn get_face_accel_info() -> Option<FaceAccelInfo> {
    FACE_ACCEL_STATE
        .get()
        .and_then(|state| state.lock().ok())
        .and_then(|guard| guard.clone())
}

/// One DXGI adapter as seen by the DirectML backend.
///
/// DirectML device ids follow DXGI adapter order, so on hybrid laptops id 0 is
/// usually the integrated GPU. Without names there is no way to tell whether a
/// probe result came from the iGPU or the discrete card — which is exactly how
/// "GPU acceleration" can end up running on the wrong device.
#[cfg(windows)]
#[derive(Clone, serde::Serialize)]
pub struct GpuAdapter {
    pub id: u32,
    pub name: String,
    pub dedicated_vram_mb: u64,
    pub software: bool,
}

/// Enumerate the DXGI adapters in DirectML device-id order.
#[cfg(windows)]
pub(crate) fn list_dxgi_adapters() -> Vec<GpuAdapter> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
    };

    let mut adapters = Vec::new();
    // SAFETY: COM-style calls on locally created objects; every failure path
    // ends the enumeration instead of dereferencing anything.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return adapters;
        };
        let mut id: u32 = 0;
        while let Ok(adapter) = factory.EnumAdapters1(id) {
            match adapter.GetDesc1() {
                Ok(desc) => {
                    let name = String::from_utf16_lossy(&desc.Description)
                        .trim_end_matches('\0')
                        .trim()
                        .to_string();
                    adapters.push(GpuAdapter {
                        id,
                        name,
                        dedicated_vram_mb: desc.DedicatedVideoMemory as u64 / (1024 * 1024),
                        // DXGI_ADAPTER_DESC1.Flags is u32; the constant is a newtype over i32.
                        software: (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0,
                    });
                }
                Err(_) => break,
            }
            id += 1;
            if id > 16 {
                break;
            }
        }
    }
    adapters
}

#[cfg(not(windows))]
pub(crate) fn list_dxgi_adapters() -> Vec<GpuAdapter> {
    Vec::new()
}

/// Adapter description for a DirectML device id (empty when unknown).
fn adapter_label(id: i32) -> String {
    list_dxgi_adapters()
        .into_iter()
        .find(|adapter| adapter.id == u32::try_from(id).unwrap_or(u32::MAX)).map_or_else(|| "unknown adapter".to_string(), |adapter| {
            if adapter.dedicated_vram_mb > 0 {
                format!("{} ({} MB)", adapter.name, adapter.dedicated_vram_mb)
            } else {
                adapter.name
            }
        })
}

/// Per-device override for the DirectML device id (`LAP_FACE_GPU_DEVICE`), so a
/// user can pin the discrete GPU when the probe would pick another adapter.
fn lap_face_gpu_device_override() -> Option<i32> {
    std::env::var("LAP_FACE_GPU_DEVICE")
        .ok()
        .and_then(|value| value.trim().parse::<i32>().ok())
        .filter(|id| (0..DML_DEVICE_ID_PROBE_MAX).contains(id))
}

/// Adapters reporting at least this much dedicated VRAM are treated as
/// discrete. Integrated GPUs report 0 or a small carve-out; software adapters
/// report none. Used only to *order* the probe — the decision to enable GPU
/// still requires beating the CPU baseline.
const DISCRETE_VRAM_THRESHOLD_MB: u64 = 1024;

/// Whether an adapter should be treated as a discrete GPU.
fn is_discrete_adapter(adapter: &GpuAdapter) -> bool {
    !adapter.software && adapter.dedicated_vram_mb >= DISCRETE_VRAM_THRESHOLD_MB
}

/// Order in which DirectML device ids should be probed:
///
/// 1. discrete adapters, largest dedicated VRAM first (the dGPU is the one that
///    can actually accelerate inference),
/// 2. other hardware adapters (integrated GPUs) by VRAM.
///
/// Software adapters (WARP / Basic Render Driver) are dropped entirely, and so
/// are ids that do not map to a real DXGI adapter: ORT accepts out-of-range
/// DirectML device ids and silently runs them on the default adapter (usually
/// the iGPU), which looks like "GPU mode" while the discrete card stays idle.
fn probe_order(adapters: &[GpuAdapter], max_devices: i32) -> Vec<i32> {
    let mut ranked: Vec<&GpuAdapter> = adapters.iter().filter(|a| !a.software).collect();
    ranked.sort_by(|a, b| {
        let a_discrete = is_discrete_adapter(a);
        let b_discrete = is_discrete_adapter(b);
        b_discrete
            .cmp(&a_discrete)
            .then(b.dedicated_vram_mb.cmp(&a.dedicated_vram_mb))
            .then(a.id.cmp(&b.id))
    });
    ranked
        .iter()
        .map(|adapter| i32::try_from(adapter.id).unwrap_or(i32::MAX))
        .filter(|id| (0..max_devices).contains(id))
        .collect()
}

/// Concurrent DirectML/CUDA session count for GPU-mode indexing. Each session
/// has its own memory heap, so the fast profile stays low enough for ~2GB
/// cards. The accurate profile defaults higher: its bottleneck is the CPU
/// stage-2 re-decode inside the worker loop, and more workers overlap those
/// decodes across cores (measured on a 20-core machine: 2 workers 2.4 img/s,
/// 6 workers 8.4 img/s at the same quality). `LAP_FACE_GPU_WORKERS` overrides
/// both (1..=8).
fn face_gpu_worker_count(high_quality: bool) -> usize {
    if let Ok(v) = std::env::var("LAP_FACE_GPU_WORKERS")
        && let Ok(n) = v.parse::<usize>()
    {
        return n.clamp(1, 8);
    }
    if high_quality {
        6
    } else {
        2
    }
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
    // ORT is loaded dynamically; make sure the library is mapped before any
    // session (or execution provider) is created.
    crate::t_ort::ensure()?;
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
            .map_err(|e| format!("Failed to load model with DirectML: {e}"));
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
        .map_err(|e| format!("Failed to load model: {e}"))?;
    Ok((session, false))
}

/// Build a session that prefers the CUDA execution provider.
///
/// Only works when the accelerator pack installed a CUDA-capable
/// `onnxruntime.dll` (the bundled runtime has no CUDA provider); the caller gets
/// a descriptive error instead of a silent CPU fallback so the probe can decide
/// on real numbers.
fn build_session_cuda(
    path: &std::path::Path,
    intra_threads: usize,
    device_id: i32,
) -> Result<Session, String> {
    let lib = crate::t_ort::ensure()?;
    if !lib.from_pack {
        return Err(format!(
            "CUDA provider needs the accelerator pack; the loaded runtime is the bundled CPU build ({})",
            lib.path.display()
        ));
    }
    Session::builder()
        .map_err(|e| e.to_string())?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| e.to_string())?
        .with_intra_threads(intra_threads)
        .map_err(|e| e.to_string())?
        .with_execution_providers([
            ort::execution_providers::CUDAExecutionProvider::default()
                .with_device_id(device_id)
                .build()
                .error_on_failure(),
        ])
        .map_err(|e| e.to_string())?
        .commit_from_file(path)
        .map_err(|e| format!("Failed to load model with CUDA: {e}"))
}

/// Build a session for a specific provider and run one real inference (M1).
///
/// Used by the `ep-probe` child process: success means the provider can really
/// create a session and execute, which is the only trustworthy signal (a
/// provider may register and still run on CPU, or crash on creation).
pub(crate) fn probe_provider(
    ep: crate::t_ep::EpKind,
    device: i32,
    model_dir: &std::path::Path,
) -> Result<f64, String> {
    use crate::t_ep::EpKind;
    let det = detect_model_path(model_dir);
    if !det.exists() {
        return Err(format!("detection model missing: {}", det.display()));
    }
    let (mut session, registered) = match ep {
        EpKind::Cpu => build_session(&det, 4, false, device)?,
        // DirectML reports registration success even when it silently runs on
        // CPU, hence the extra `registered` check below.
        EpKind::DirectMl => build_session(&det, 4, true, device)?,
        // CUDA is only reachable through the accelerator pack's runtime; a
        // missing pack yields a clear error rather than a CPU measurement.
        EpKind::Cuda => (build_session_cuda(&det, 4, device)?, true),
    };
    if ep == EpKind::DirectMl && !registered {
        return Err("provider registration failed".to_string());
    }
    let array = Array::<f32, _>::zeros((1, 3, 640usize, 640usize));
    // Warm up once so CUDA context/cuDNN initialization is not counted in the
    // measured latency (otherwise a working GPU loses to CPU on the first run).
    let warmup = Value::from_array(array.clone()).map_err(|e| e.to_string())?;
    session
        .run(inputs!["input.1" => warmup])
        .map_err(|e| format!("inference failed: {e}"))?;
    let mut best_ms = f64::INFINITY;
    for _ in 0..3 {
        let input = Value::from_array(array.clone()).map_err(|e| e.to_string())?;
        let start = Instant::now();
        session
            .run(inputs!["input.1" => input])
            .map_err(|e| format!("inference failed: {e}"))?;
        best_ms = best_ms.min(start.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(best_ms)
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

/// Outcome of the DirectML timing probe.
pub(crate) struct GpuProbe {
    /// CPU inference time for the real detection input (0 when not measured).
    pub cpu_ms: f64,
    /// Winning device id, when the probe accepted one.
    pub device: Option<i32>,
    /// Inference time of the winning device.
    pub gpu_ms: Option<f64>,
}

impl GpuProbe {
    fn rejected() -> Self {
        Self {
            cpu_ms: 0.0,
            device: None,
            gpu_ms: None,
        }
    }
}

/// `require_2x` keeps the auto rule (a device must beat the CPU baseline by
/// 2x); when false (user forced GPU) any working device that is at least not
/// slower than the CPU is accepted, and the fastest one wins.
fn probe_directml(model_dir: &std::path::Path, runs: usize, require_2x: bool) -> GpuProbe {
    let det = detect_model_path(model_dir);
    if !det.exists() {
        return GpuProbe::rejected();
    }
    let (mut cpu_session, _) = match build_session(&det, 1, false, 0) {
        Ok(v) => v,
        Err(_) => return GpuProbe::rejected(),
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
            return GpuProbe::rejected();
        }
    };

    let mut best: Option<(i32, std::time::Duration)> = None;
    let pinned = lap_face_gpu_device_override();
    if let Some(id) = pinned {
        println!(
            "[face-index] GPU device pinned to {id} ({}) via LAP_FACE_GPU_DEVICE",
            adapter_label(id)
        );
    }
    let adapters = list_dxgi_adapters();
    if !adapters.is_empty() {
        let listed: Vec<String> = adapters
            .iter()
            .map(|adapter| {
                format!(
                    "#{} {} ({}{}{})",
                    adapter.id,
                    adapter.name,
                    adapter.dedicated_vram_mb,
                    " MB",
                    if adapter.software { ", software" } else { "" }
                )
            })
            .collect();
        println!("[face-index] GPU adapters: {}", listed.join("; "));
    }
    for device_id in probe_order(&adapters, DML_DEVICE_ID_PROBE_MAX) {
        if let Some(pinned) = pinned
            && device_id != pinned
        {
            continue;
        }
        // Software adapters (WARP / Basic Render Driver) are never a win.
        if adapters
            .iter()
            .any(|adapter| adapter.id == u32::try_from(device_id).unwrap_or(u32::MAX) && adapter.software)
        {
            println!(
                "[face-index] DML device {device_id} is a software adapter; skipped"
            );
            continue;
        }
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
        println!(
            "[face-index] DML device {device_id} [{}]: {:.1?} (cpu {:.1?})",
            adapter_label(device_id),
            gpu,
            cpu
        );
        if best.is_none_or(|(_, t)| gpu < t) {
            best = Some((device_id, gpu));
        }
    }

    let cpu_ms = cpu.as_secs_f64() * 1000.0;
    // An explicit pin wins outright: the user asked for that adapter.
    if let (Some(pinned), Some((id, gpu))) = (pinned, best)
        && pinned == id
    {
        println!(
            "[face-index] DirectML EP active on pinned device {id} [{}, gpu {:.1?} vs cpu {:.1?}]",
            adapter_label(id),
            gpu,
            cpu
        );
        return GpuProbe {
            cpu_ms,
            device: Some(id),
            gpu_ms: Some(gpu.as_secs_f64() * 1000.0),
        };
    }
    match best {
        Some((id, gpu))
            if !require_2x || gpu.as_secs_f64() * 2.0 < cpu.as_secs_f64() =>
        {
            println!(
                "[face-index] DirectML EP active on device {id} (gpu {gpu:.1?} vs cpu {cpu:.1?})"
            );
            GpuProbe {
                cpu_ms,
                device: Some(id),
                gpu_ms: Some(gpu.as_secs_f64() * 1000.0),
            }
        }
        Some((id, gpu)) => {
            eprintln!(
                "[face-index] DirectML device {id} is not 2x faster than CPU ({gpu:.1?} vs {cpu:.1?}); using CPU"
            );
            GpuProbe {
                cpu_ms,
                device: None,
                gpu_ms: Some(gpu.as_secs_f64() * 1000.0),
            }
        }
        None => {
            eprintln!("[face-index] no DirectML device meaningfully faster than CPU; using CPU");
            GpuProbe {
                cpu_ms,
                device: None,
                gpu_ms: None,
            }
        }
    }
}

pub struct FaceEngine {
    detection_model: Option<Session>, // RetinaFace
    embedding_model: Option<Session>, // MobileFaceNet
    /// Whether the embedding session accepted a batched (N,3,112,112) input.
    /// InsightFace releases differ: some models carry a dynamic batch axis,
    /// some pin it to 1. Probed on the first embedding and cached so a
    /// rejected shape costs at most one failed Run per worker.
    embed_batch: EmbedBatchSupport,
}

/// Result of the first attempt to run the embedding model with batch > 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmbedBatchSupport {
    Unknown,
    Yes,
    No,
}

impl FaceEngine {
    pub fn new() -> Self {
        Self {
            detection_model: None,
            embedding_model: None,
            embed_batch: EmbedBatchSupport::Unknown,
        }
    }

    /// Load models with an explicit execution provider. GPU providers are
    /// strict: if the provider cannot be initialized the call fails so the
    /// worker can fall back to CPU instead of silently running a CPU session.
    /// `profile`: None/"fast" = buffalo_s (det_500m + MobileFaceNet, default),
    /// Some("accurate") = buffalo_l (det_10g + ArcFace R50),
    /// Some("ultra") = antelopev2 (SCRFD-10GF + ArcFace R100/glintr100).
    /// The profile pins both the detector and embedding model and is recorded
    /// on every face row.
    pub fn load_models_from_dir_with_ep(
        &mut self,
        model_dir: &std::path::Path,
        intra_threads: usize,
        ep: crate::t_ep::EpKind,
        device_id: i32,
        profile: Option<&str>,
    ) -> Result<(), String> {
        use crate::t_ep::EpKind;
        if self.detection_model.is_some() {
            return Ok(());
        }

        let profile = t_common::face_profile(profile);
        let detection_model_path = match profile {
            "ultra" => {
                let ultra = model_dir.join(t_common::DETECTION_MODEL_ULTRA);
                if ultra.exists() {
                    ultra
                } else {
                    model_dir.join(t_common::DETECTION_MODEL_HQ)
                }
            }
            "accurate" => model_dir.join(t_common::DETECTION_MODEL_HQ),
            _ => detect_model_path(model_dir),
        };
        let embedding_model_path = model_dir.join(t_common::profile_embedding_model(profile));

        if !detection_model_path.exists() {
            return Err(format!(
                "Detection model not found at {detection_model_path:?}"
            ));
        }
        if !embedding_model_path.exists() {
            return Err(format!(
                "Embedding model not found at {embedding_model_path:?}"
            ));
        }

        let load_session = |path: &std::path::Path| -> Result<Session, String> {
            match ep {
                EpKind::Cpu => build_session(path, intra_threads, false, 0).map(|(session, _)| session),
                EpKind::DirectMl => {
                    let (session, registered) = build_session(path, intra_threads, true, device_id)?;
                    if !registered {
                        return Err("DirectML session init failed".to_string());
                    }
                    Ok(session)
                }
                EpKind::Cuda => build_session_cuda(path, intra_threads, device_id),
            }
        };

        self.detection_model = Some(load_session(&detection_model_path)?);
        self.embedding_model = Some(load_session(&embedding_model_path)?);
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
        if max_dim <= 0.0 || !max_dim.is_finite() {
            return Ok(Vec::new());
        }
        let target_size = if max_dim < 640.0 {
            // Round up to nearest multiple of 32
            t_utils::px_u32(max_dim).div_ceil(32) * 32
        } else {
            640
        };
        // Resize preserving aspect ratio (Letterbox)
        // Use max dimension to fit within target
        let scale = (target_size as f32) / original_width.max(original_height);
        // Use round() to minimize truncation error
        let new_w = t_utils::px_u32((original_width * scale).round());
        let new_h = t_utils::px_u32((original_height * scale).round());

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
            // Plane order must be RGB: SCRFD is trained with swapRB=True, so
            // plane 0 holds red. Feeding BGR shifts the response slightly and
            // costs recall on low-contrast faces.
            let bgr = detection_plane_bgr();
            let offset_r = if bgr { area * 2 } else { 0 };
            let offset_g = area;
            let offset_b = if bgr { 0 } else { area * 2 };
            let target_w = target_size as usize;

            for (x, y, pixel) in rgb_img.enumerate_pixels() {
                let r = (pixel[0] as f32 - 127.5) / 128.0;
                let g = (pixel[1] as f32 - 127.5) / 128.0;
                let b = (pixel[2] as f32 - 127.5) / 128.0;

                let idx = (y as usize) * target_w + (x as usize);

                slice[offset_r + idx] = r;
                slice[offset_g + idx] = g;
                slice[offset_b + idx] = b;
            }
        } else {
            // Fallback if array is not contiguous (should not happen with default init)
            for (x, y, pixel) in rgb_img.enumerate_pixels() {
                let r = (pixel[0] as f32 - 127.5) / 128.0;
                let g = (pixel[1] as f32 - 127.5) / 128.0;
                let b = (pixel[2] as f32 - 127.5) / 128.0;

                array[[0, 0, y as usize, x as usize]] = r;
                array[[0, 1, y as usize, x as usize]] = g;
                array[[0, 2, y as usize, x as usize]] = b;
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
                .map_err(|e| format!("Detection inference error: {e}"))?;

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
                let (score_idx, box_idx, kps_idx) = indices[i];

                let scores_tensor = &outputs[score_idx];
                let boxes_tensor = &outputs[box_idx];
                let kps_tensor = if kps_idx < outputs.len() {
                    Some(&outputs[kps_idx])
                } else {
                    None
                };

                let (_, scores_data) = scores_tensor
                    .try_extract_tensor::<f32>()
                    .map_err(|e| format!("Failed stride {stride} scores: {e}"))?;
                let (_, boxes_data) = boxes_tensor
                    .try_extract_tensor::<f32>()
                    .map_err(|e| format!("Failed stride {stride} boxes: {e}"))?;
                // SCRFD also regresses the 5 facial landmarks; without them the
                // 112x112 crop is only a stretch-resize and the embedding loses
                // accuracy on yawed faces. Missing output => box-only mode.
                let kps_data = match kps_tensor {
                    Some(t) => t.try_extract_tensor::<f32>().ok().map(|(_, d)| d),
                    None => None,
                };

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

                    // Decode the 5 keypoints: SCRFD stores them as stride-scaled
                    // offsets from the same anchor centre as the box distances.
                    let landmarks = kps_data.and_then(|data| {
                        let base = j * 10;
                        if data.len() < base + 10 {
                            return None;
                        }
                        let mut pts = Vec::with_capacity(5);
                        for k in 0..5 {
                            let px = anchor.cx + data[base + k * 2] * stride as f32;
                            let py = anchor.cy + data[base + k * 2 + 1] * stride as f32;
                            pts.push((px * inv_scale_x, py * inv_scale_y));
                        }
                        // Reject degenerate landmark sets (can happen on very
                        // small detections) so the caller falls back to box mode.
                        let (mut min_x, mut max_x) = (f32::MAX, f32::MIN);
                        let (mut min_y, mut max_y) = (f32::MAX, f32::MIN);
                        for &(px, py) in &pts {
                            if !px.is_finite() || !py.is_finite() {
                                return None;
                            }
                            min_x = min_x.min(px);
                            max_x = max_x.max(px);
                            min_y = min_y.min(py);
                            max_y = max_y.max(py);
                        }
                        if max_x - min_x < 4.0 || max_y - min_y < 4.0 {
                            return None;
                        }
                        Some(pts)
                    });

                    all_detections.push(FaceBox {
                        x: original_x1,
                        y: original_y1,
                        width: original_x2 - original_x1,
                        height: original_y2 - original_y1,
                        confidence: score,
                        landmarks,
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
            Vec::with_capacity((feature_w * feature_h * t_utils::sql_u32(min_sizes.len())) as usize);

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

    /// Embed a list of 112x112 crops in as few forward passes as possible.
    ///
    /// Each entry is `(crop, flip)`. TTA produces several crops per face and
    /// every crop used to be its own session Run; on DirectML/CUDA each Run
    /// pays a fixed sync/upload cost that dwarfs the R50 compute for a single
    /// 112x112 row. One batched Run per face set removes that overhead.
    /// Models that pin the batch axis to 1 fall back to sequential single-row
    /// runs after the first rejection.
    fn embed_views(
        &mut self,
        views: &[(image::RgbImage, bool)],
    ) -> Result<Vec<Vec<f32>>, String> {
        if views.is_empty() {
            return Ok(Vec::new());
        }

        let batch_enabled = self.embed_batch != EmbedBatchSupport::No
            && std::env::var("LAP_FACE_EMBED_BATCH").as_deref() != Ok("0");
        if batch_enabled {
            let rows: Vec<_> = views
                .iter()
                .map(|(view, flip)| build_embed_plane(view, *flip))
                .collect();
            let batch = ndarray::Array4::from_shape_vec(
                (views.len(), 3, 112, 112),
                rows.iter().flat_map(|p| p.iter().copied()).collect::<Vec<f32>>(),
            )
            .map_err(|e| format!("Embedding batch shape error: {e}"))?;
            let input_value = Value::from_array(batch).map_err(|e| e.to_string())?;
            let model = self
                .embedding_model
                .as_mut()
                .ok_or_else(|| "Embedding model not loaded".to_string())?;
            let run = model
                .run(inputs!["input.1" => input_value])
                .map_err(|e| format!("Embedding inference error: {e}"));
            match run {
                Ok(outputs) => {
                    let (_, embedding_data) = outputs[0]
                        .try_extract_tensor::<f32>()
                        .map_err(|e| format!("Failed to extract embedding: {e}"))?;
                    let flat = embedding_data.to_vec();
                    let dim = flat.len() / views.len();
                    if dim == 0 || flat.len() % views.len() != 0 {
                        return Err("Embedding output size does not match batch".to_string());
                    }
                    self.embed_batch = EmbedBatchSupport::Yes;
                    let rows = flat
                        .chunks_exact(dim)
                        .map(normalize_embedding)
                        .collect::<Result<Vec<_>, String>>()?;
                    return Ok(rows);
                }
                Err(e) => {
                    // A shape rejection means this model pins batch to 1:
                    // remember it so later images skip straight to the
                    // sequential path instead of paying the failed Run again.
                    let shape_problem = ["shape", "dimen", "batch", "invalid rank", "got:"]
                        .iter()
                        .any(|needle| e.to_lowercase().contains(needle));
                    if self.embed_batch == EmbedBatchSupport::Unknown && shape_problem {
                        self.embed_batch = EmbedBatchSupport::No;
                    } else if self.embed_batch == EmbedBatchSupport::Yes {
                        return Err(e);
                    }
                    // Unknown + non-shape error (transient GPU hiccup): retry
                    // sequentially this image and probe batching again later.
                }
            }
        }

        // Sequential path: one Run per view (previous behaviour).
        let mut out = Vec::with_capacity(views.len());
        for (view, flip) in views {
            let plane = build_embed_plane(view, *flip);
            let array = plane.into_shape_with_order((1, 3, 112, 112)).unwrap();
            let input_value = Value::from_array(array).map_err(|e| e.to_string())?;
            let model = self
                .embedding_model
                .as_mut()
                .ok_or_else(|| "Embedding model not loaded".to_string())?;
            let outputs = model
                .run(inputs!["input.1" => input_value])
                .map_err(|e| format!("Embedding inference error: {e}"))?;
            let (_, embedding_data) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("Failed to extract embedding: {e}"))?;
            let row = embedding_data.to_vec();
            out.push(normalize_embedding(&row)?);
        }
        Ok(out)
    }

    /// Get face embedding implementation: aligned crop + horizontal-flip TTA,
    /// plus an adaptive zoomed scale pass for small / yawed faces (P2-2).
    ///
    /// Averaging the original and mirrored embeddings suppresses pose bias
    /// (yawed faces drift less) at the cost of one extra forward pass over the
    /// tiny 112x112 MobileFaceNet model. Small faces get one extra slightly
    /// zoomed pass so more detail survives the 112x112 template; normal faces
    /// keep the two-pass cost.
    ///
    /// All views run as ONE batched forward pass when the embedding model
    /// accepts batch > 1: each session Run carries a fixed upload/sync cost
    /// that dominates a single 112x112 row on DirectML/CUDA, so batching the
    /// TTA views is the cheapest way to cut GPU round trips per face.
    fn get_face_embedding(
        &mut self,
        img: &DynamicImage,
        bbox: &FaceBox,
    ) -> Result<Vec<f32>, String> {
        // The zoom decision only needs the bbox, so it is made before any
        // inference and every view rides in one batch. The mirror is folded
        // into the input build (flip flag), exactly like the old per-pass
        // writes.
        let views = Self::build_face_views(img, bbox);
        // The old code tolerated a failed zoomed pass (it simply kept two
        // views); keep that leniency by retrying without the zoom view before
        // failing the whole face.
        let view_embeddings = match self.embed_views(&views) {
            Ok(embeddings) => embeddings,
            Err(e) if views.len() > 2 => {
                let _ = e;
                self.embed_views(&views[..2])?
            }
            Err(e) => return Err(e),
        };
        Ok(Self::average_view_embeddings(&view_embeddings))
    }

    /// Aligned crop + TTA views for one face: original + mirrored, plus an
    /// adaptive zoomed view for small/yawed faces. Shared by the single-face
    /// path and the image-level batched path below.
    fn build_face_views(img: &DynamicImage, bbox: &FaceBox) -> Vec<(image::RgbImage, bool)> {
        // Align with the 5 detected keypoints (ArcFace template). Falls back to
        // the padded box crop when the detector produced no usable landmarks.
        let rgb_face = match if legacy_alignment_disabled() {
            None
        } else {
            align_face_to_template(img, bbox)
        } {
            Some(aligned) => aligned,
            None => box_crop_face(img, bbox),
        };
        let mut views = vec![(rgb_face.clone(), false), (rgb_face.clone(), true)];
        if is_small_or_yawed_face(bbox) {
            views.push((rescale_crop_centered(&rgb_face, 1.15), false));
        }
        views
    }

    /// Average TTA view embeddings and re-normalize. Rows whose width does not
    /// match the first row are dropped (never happens with a healthy model);
    /// a degenerate average falls back to the first view.
    fn average_view_embeddings(view_embeddings: &[Vec<f32>]) -> Vec<f32> {
        let Some(first) = view_embeddings.first() else {
            return Vec::new();
        };
        let mut views = vec![first.clone()];
        for extra in view_embeddings.iter().skip(1) {
            if extra.len() == first.len() {
                views.push(extra.clone());
            }
        }
        let averaged: Vec<f32> = (0..first.len())
            .map(|i| {
                views.iter().map(|view| view[i]).sum::<f32>() / views.len() as f32
            })
            .collect();
        let norm: f32 = averaged.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !norm.is_finite() || norm <= f32::EPSILON {
            return first.clone();
        }
        averaged.iter().map(|x| x / norm).collect()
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

    /// Re-embed known faces from a higher-resolution decode of the original —
    /// without a second detection pass.
    ///
    /// The stage-1 pass over the thumbnail already produced bboxes and
    /// landmarks; the old refine re-ran the detector on a 1280-2048px decode,
    /// which cost 9-16x the detection time of the thumbnail pass and was the
    /// dominant term whenever a directory of people photos triggered refine on
    /// every image. Mapping the known geometry into the decode's coordinates
    /// and re-aligning/re-embedding keeps the quality win at a fraction of the
    /// cost: only the decode and the embedding remain.
    ///
    /// `scale_x`/`scale_y` map processed-image pixels into `decoded` pixels.
    /// Face boxes stay in processed-image coordinates (what the database
    /// stores); only embeddings and quality are updated in place.
    pub(crate) fn refine_small_face_embeddings(
        &mut self,
        decoded: &DynamicImage,
        scale_x: f32,
        scale_y: f32,
        faces: &mut [FaceData],
    ) {
        for face in faces.iter_mut() {
            if face.bbox.width.min(face.bbox.height) >= t_common::REFINE_FACE_MIN_SIDE {
                continue;
            }
            let mut scaled = face.bbox.clone();
            scaled.x *= scale_x;
            scaled.y *= scale_y;
            scaled.width *= scale_x;
            scaled.height *= scale_y;
            scaled.landmarks = face.bbox.landmarks.as_ref().map(|points| {
                points
                    .iter()
                    .map(|(x, y)| (x * scale_x, y * scale_y))
                    .collect()
            });
            if let Ok(embedding) = self.get_face_embedding(decoded, &scaled) {
                face.embedding = embedding;
                let min_side = scaled.width.min(scaled.height).max(0.0);
                let size_factor = (min_side / 112.0).clamp(0.05, 1.0);
                face.quality = face
                    .quality
                    .max(size_factor * face.quality.clamp(0.05, 1.0));
            }
        }
    }

    pub fn process_image_from_bytes(
        &mut self,
        image_bytes: &[u8],
    ) -> Result<(Vec<FaceData>, (u32, u32)), String> {
        let img = image::load_from_memory(image_bytes)
            .map_err(|e| format!("Failed to load image from memory: {e}"))?;
        self.process_dynamic_image(&img)
    }

    /// Same as [`process_image_from_bytes`], but reports how the time splits
    /// between decoding, detection and embedding. Used by `lap bench` so the
    /// report can answer "where would batching or a decode stage help?".
    pub(crate) fn process_bytes_timed(
        &mut self,
        image_bytes: &[u8],
        timings: &mut StageTimings,
    ) -> Result<(Vec<FaceData>, (u32, u32)), String> {
        let decode_start = Instant::now();
        let img = image::load_from_memory(image_bytes)
            .map_err(|e| format!("Failed to load image from memory: {e}"))?;
        timings.decode_ns += t_utils::nanos_u64(decode_start.elapsed().as_nanos());
        self.process_dynamic_image_timed(&img, Some(timings))
    }

    fn process_dynamic_image(
        &mut self,
        img: &DynamicImage,
    ) -> Result<(Vec<FaceData>, (u32, u32)), String> {
        self.process_dynamic_image_timed(img, None)
    }

    fn process_dynamic_image_timed(
        &mut self,
        img: &DynamicImage,
        mut timings: Option<&mut StageTimings>,
    ) -> Result<(Vec<FaceData>, (u32, u32)), String> {
        let detect_start = Instant::now();
        let faces = self.detect_faces(img)?;
        let detect_ns = t_utils::nanos_u64(detect_start.elapsed().as_nanos());
        if let Some(timings) = timings.as_deref_mut() {
            timings.detect_ns += detect_ns;
        }

        let mut results = Vec::new();
        // First pass over the detected faces: filters, quality, and view crops
        // (no inference yet). Then every view of every face rides in ONE
        // batched forward pass — per-call CUDA/DirectML sync overhead used to
        // make throughput inversely proportional to faces per image (a group
        // shot paid the call overhead once per face).
        let mut kept: Vec<(FaceBox, f32, usize, usize)> = Vec::new();
        let mut all_views: Vec<(image::RgbImage, bool)> = Vec::new();
        let mut blur_total_ns: u64 = 0;
        for face in faces {
            // Filter 1: Skip low confidence faces
            if face.confidence < t_common::MIN_CONFIDENCE {
                continue;
            }

            // Filter 4: Skip blurry faces
            let blur_start = Instant::now();
            let blur_score = self.calculate_blur_score(img, &face);
            blur_total_ns += t_utils::nanos_u64(blur_start.elapsed().as_nanos());
            if blur_score < t_common::MIN_BLUR_SCORE {
                continue;
            }

            // Quality proxy for clustering: a 112px crop has full detail, larger
            // faces are capped; blurred or low-confidence faces carry less vote.
            let min_side = face.width.min(face.height).max(0.0);
            let size_factor = (min_side / 112.0).clamp(0.05, 1.0);
            let confidence_factor = ((face.confidence - 0.5) / 0.5).clamp(0.05, 1.0);
            let sharpness_factor = (blur_score / 1000.0).clamp(0.1, 1.0);
            let quality = (size_factor * confidence_factor * sharpness_factor).clamp(0.0, 1.0);

            let row_start = all_views.len();
            all_views.extend(Self::build_face_views(img, &face));
            kept.push((face, quality, row_start, all_views.len() - row_start));
        }
        if let Some(timings) = timings.as_deref_mut() {
            timings.embed_ns += blur_total_ns;
        }
        if kept.is_empty() {
            return Ok((results, (img.width(), img.height())));
        }

        // One batched pass. On models without a dynamic batch axis
        // `embed_views` falls back to per-row runs, which is the old
        // per-face behaviour; a hard failure falls back to the single-face
        // path so behaviour never regresses below the previous code.
        let embed_start = Instant::now();
        let embed_result = self.embed_views(&all_views);
        let embed_ns = t_utils::nanos_u64(embed_start.elapsed().as_nanos());
        if let Some(timings) = timings {
            timings.embed_ns += embed_ns;
        }
        let view_embeddings = match embed_result {
            Ok(rows) => rows,
            Err(_) => {
                for (bbox, quality, _, _) in kept {
                    let embedding = self.get_face_embedding(img, &bbox)?;
                    results.push(FaceData {
                        bbox,
                        embedding,
                        quality,
                    });
                }
                return Ok((results, (img.width(), img.height())));
            }
        };
        for (bbox, quality, row_start, row_count) in kept {
            let rows = &view_embeddings[row_start..row_start + row_count];
            results.push(FaceData {
                bbox,
                embedding: Self::average_view_embeddings(rows),
                quality,
            });
        }

        Ok((results, (img.width(), img.height())))
    }

    /// Calculate blur score using Variance of Laplacian
    /// Optimized: Uses Welford's online algorithm to avoid allocating a large vector
    fn calculate_blur_score(&self, img: &DynamicImage, bbox: &FaceBox) -> f32 {
        let x = t_utils::px_u32(bbox.x.max(0.0));
        let y = t_utils::px_u32(bbox.y.max(0.0));
        // Check bounds to ensure we don't crash on cropping
        let w = t_utils::px_u32(bbox.width.min(img.width() as f32 - bbox.x));
        let h = t_utils::px_u32(bbox.height.min(img.height() as f32 - bbox.y));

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
    cluster_mode: Option<String>,
    model_profile: Option<String>,
    auto_calibrate: Option<bool>,
) -> Result<(), String> {
    use crate::t_ep::EpKind;
    let cancel_token = cancel_token_struct.0.clone();
    let status_token = status_token_struct.0.clone();
    let progress_token = progress_token_struct.0.clone();

    // Model profile: "accurate" runs buffalo_l (det_10g + ArcFace R50),
    // "ultra" runs antelopev2 (SCRFD-10GF + ArcFace R100/glintr100), anything
    // else runs buffalo_s (det_500m + MobileFaceNet). The profile decides the
    // default clustering epsilon too: R50/R100 genuine-pair similarity sits
    // higher, so the high-quality profiles cluster tighter.
    let profile = t_common::face_profile(model_profile.as_deref());
    let worker_profile: &str = profile;
    let high_quality = t_common::profile_is_high_quality(Some(profile));
    let embedding_tag: &str = t_common::profile_embedding_tag(profile);
    let profile_default_epsilon = t_common::profile_default_epsilon(profile);

    // Switching profiles changes the embedding space, so stale rows of the
    // other profile must go before anything else runs. Named people are
    // deleted along with the rest of the graph: cluster structure across
    // embedding spaces is not comparable, and the merge-history table keeps
    // the last merge undoable only within one space.
    let stale_rows = crate::t_sqlite::Face::count_other_embedding_model(embedding_tag)?;
    if stale_rows > 0 {
        eprintln!(
            "[face-index] profile switch: dropping {stale_rows} face rows not tagged `{embedding_tag}`"
        );
        crate::t_sqlite::Face::reset_all()?;
        let _ = app_handle.emit(
            "face_index_finished",
            serde_json::json!({
                "total_faces": 0,
                "total_persons": 0,
                "cancelled": false,
                "profile_reset": true
            }),
        );
    }

    // Use provided epsilon or the profile default. The default was taken from
    // a **proxy-label** observation on a local test gallery (flip-TTA MBF
    // embeddings put the same-folder similarity around 0.385 at a 1% FAR), so
    // the fast profile keeps a conservative distance instead of the previous
    // 0.55 one. That number is an engineering reference, not an accuracy
    // measurement: the default has to be re-checked on the manually
    // annotated evaluation set (P0-1, still missing).
    let epsilon = cluster_epsilon.unwrap_or(profile_default_epsilon);
    // The per-library threshold calibration is on by default; the user can
    // switch it off and then the slider value is the threshold.
    let auto_calibrate = auto_calibrate.unwrap_or(true);
    // The compute backend is a machine-wide setting, stored in the app
    // config: the settings page is the only place that writes it, so the
    // background probe, the clustering backend and this run always agree.
    let accel_mode = FaceAccelMode::parse(Some(&crate::t_ep::preference()));

    let scan_library_id = crate::t_config::current_library_id()?;

    // P1-1 incremental clustering: when the library already has people, new
    // faces are attached to the nearest quality-weighted centroid as they are
    // stored, and the full graph clustering is skipped when the incremental
    // pass covered essentially everything. mode = "full" (the rebuild menu)
    // always reruns the whole graph.
    let cluster_mode_full = cluster_mode.as_deref() == Some("full");
    let mut incremental_assigner = if cluster_mode_full {
        None
    } else {
        crate::t_cmds::with_current_library(&scan_library_id, || {
            t_cluster::IncrementalFaceAssigner::load_tagged(epsilon, embedding_tag)
        })
        .unwrap_or(None)
    };

    // Check if already running
    {
        let mut running = status_token.lock().unwrap_or_else(|e| e.into_inner());
        if *running {
            return Err("Face indexing is already running".to_string());
        }
        *running = true;
    }

    // Reset cancellation flag
    *cancel_token.lock().unwrap_or_else(|e| e.into_inner()) = false;

    // Reset progress
    {
        let mut progress = progress_token.lock().unwrap_or_else(|e| e.into_inner());
        progress.current = 0;
        progress.total = 0;
        progress.faces_found = 0;
        progress.phase = "indexing".to_string();
    }

    struct FaceStatusGuard(Arc<Mutex<bool>>);
    impl Drop for FaceStatusGuard {
        fn drop(&mut self) {
            let mut running = self.0.lock().unwrap_or_else(|e| e.into_inner());
            *running = false;
        }
    }

    // Heavy, blocking work (200k-file scans, ONNX inference, clustering) must not
    // occupy a tokio worker thread: doing so starves the IPC handlers that keep
    // the UI responsive, which is exactly how a huge library "freezes" the app.
    tauri::async_runtime::spawn_blocking(move || {
        // 1. Initialization
        let _status_guard = FaceStatusGuard(status_token.clone());
        let reset_status = || {
            let mut running = status_token.lock().unwrap_or_else(|e| e.into_inner());
            *running = false;
        };

        // Models are loaded lazily per worker inside the pool (step 3);
        // the shared FaceState stays available for other callers.

        // 2. Preparation (Get files and stats)
        let (processed_count, existing_faces_count) = match t_sqlite::Face::get_stats() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Failed to get stats: {e}");
                (0, 0)
            }
        };

        let files = match t_sqlite::Face::get_unprocessed_image_files() {
            Ok(f) => f,
            Err(e) => {
                eprintln!("Failed to get unprocessed files: {e}");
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
                eprintln!("Failed to open DB connection for face indexing: {e}");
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

        // Pick an execution provider once per indexing run. CUDA is preferred
        // when the optional accelerator pack is active; otherwise fall back to
        // the DirectML probe and finally the CPU pool. Every provider is probed
        // in a child process first (a broken driver must not take the app down).
        let mut model_dir = app_handle
            .path()
            .resolve("models", tauri::path::BaseDirectory::Resource)
            .ok();
        // Distributed packages do not bundle the insightface weights (license:
        // non-commercial research only, see `t_model_pack`). Pick whichever
        // directory actually contains the detector + embedding model required
        // by the selected profile; the on-demand pack dir is the fallback.
        let profile_ready = |dir: &std::path::Path| -> bool {
            let detector_ready = match profile {
                "ultra" => {
                    dir.join(t_common::DETECTION_MODEL_ULTRA).exists()
                        || dir.join(t_common::DETECTION_MODEL_HQ).exists()
                }
                "accurate" => dir.join(t_common::DETECTION_MODEL_HQ).exists(),
                _ => detect_model_path(dir).exists(),
            };
            detector_ready && dir.join(t_common::profile_embedding_model(profile)).exists()
        };
        if model_dir
            .as_deref()
            .map(|dir| !profile_ready(dir))
            .unwrap_or(true)
        {
            if let Ok(pack_dir) = crate::t_model_pack::install_dir() {
                if profile_ready(&pack_dir) {
                    model_dir = Some(pack_dir);
                }
            }
        }
        let mut chosen_ep = EpKind::Cpu;
        let mut gpu_device: Option<i32> = None;
        let mut probe_cpu_ms: Option<f64> = None;
        let mut probe_gpu_ms: Option<f64> = None;
        let mut accel_note: Option<String> = None;
        // A decision that is not re-probed keeps its own age: republishing it
        // with a fresh timestamp would make it immortal.
        //
        // The cached decision is read BEFORE the probe branch below: a run
        // that does not probe (CPU forced, GPU disabled) must keep the age
        // and the probe history of the decision it republishes. Reading it
        // inside the branch would reset the clock and drop the history of
        // every run that never touches the GPU.
        let cached_any = crate::t_ep::cached_decision();
        let (mut decided_at, mut probe_log) = cached_decision_state(cached_any.as_ref());
        // Whether this run really probed the machine: a probe round replaces
        // the probe history of the previous round instead of appending to it.
        let mut round_probed = false;
        if accel_mode.allows_gpu() && !lap_face_gpu_disabled() && cfg!(windows) {
            if let Some(dir) = model_dir.as_deref() {
                let runtime = crate::t_ort::ensure();
                let pack_runtime = matches!(&runtime, Ok(lib) if lib.from_pack);
                // A cached decision already probed this machine for the same
                // preference: reuse it instead of paying for the probe again.
                // The accelerator pack decides what may be reused: without it
                // the CUDA provider cannot run at all, and a newly installed
                // pack has to be probed.
                let pack_installed = crate::t_gpu_pack::status().is_some();
                let cached = cached_any.filter(|decision| {
                    can_reuse_decision(decision, accel_mode, pack_runtime, pack_installed)
                });
                if let Some(decision) = cached {
                    chosen_ep = decision.effective;
                    gpu_device = decision.device;
                    probe_log = decision.probes.clone();
                    eprintln!(
                        "[face-index] reusing the cached decision ({:?}, device {:?})",
                        decision.effective, gpu_device
                    );
                }
                if chosen_ep == EpKind::Cpu && pack_runtime && accel_mode.allows_cuda() {
                    let cpu_probe = crate::t_ep::probe_in_child(
                        EpKind::Cpu,
                        None,
                        std::time::Duration::from_secs(60),
                    );
                    probe_cpu_ms = cpu_probe.latency_ms;
                    // The run probed the machine: the decision is fresh and the
                    // history belongs to this round only.
                    decided_at = None;
                    probe_log.clear();
                    round_probed = true;
                    probe_log.push(cpu_probe.clone());
                    for dev in [0i32, 1] {
                        let p = crate::t_ep::probe_in_child(
                            EpKind::Cuda,
                            Some(dev),
                            std::time::Duration::from_secs(45),
                        );
                        let acceptable = p.ok
                            && (accel_mode.requires_gpu()
                                || crate::t_ep::is_worthwhile(
                                    p.latency_ms,
                                    cpu_probe.latency_ms,
                                ));
                        if acceptable {
                            chosen_ep = EpKind::Cuda;
                            gpu_device = Some(dev);
                            probe_gpu_ms = p.latency_ms;
                            eprintln!(
                                "[face-index] CUDA selected device {dev} (gpu {:?} ms vs cpu {:?} ms)",
                                p.latency_ms, cpu_probe.latency_ms
                            );
                            probe_log.push(p);
                            break;
                        }
                        let reason = p.reason.clone().unwrap_or_else(|| {
                            match (p.latency_ms, cpu_probe.latency_ms) {
                                (Some(g), Some(c)) => {
                                    format!("no speedup over CPU ({g:.1} ms vs {c:.1} ms)")
                                }
                                _ => "probe failed".to_string(),
                            }
                        });
                        eprintln!("[face-index] CUDA device {dev} rejected: {reason}");
                        let mut rejected = p;
                        rejected.ok = false;
                        rejected.reason = Some(reason);
                        probe_log.push(rejected);
                    }
                } else if chosen_ep == EpKind::Cpu
                    && !pack_runtime
                    && crate::t_gpu_pack::bin_dir().is_some()
                    && crate::t_gpu_pack::status().is_some()
                {
                    accel_note = Some(
                        "CUDA 加速包已安装，但当前进程仍在使用内置 CPU 运行时；请重启应用后重新索引"
                            .to_string(),
                    );
                }
                // A forced provider never falls back to another GPU provider:
                // the decision chain falls back to the CPU as well (t_ep::plan_for).
                // Only the automatic mode may try the DirectML provider after CUDA.
                if chosen_ep == EpKind::Cpu && accel_mode.allows_directml() {
                    let dm = probe_directml(dir, 3, !accel_mode.requires_gpu());
                    // The machine was probed just now: the decision is fresh.
                    decided_at = None;
                    if !round_probed {
                        // The history belongs to this round only.
                        probe_log.clear();
                    }
                    // The DirectML probe belongs in the history: without it a
                    // machine without CUDA shows an empty probe log and the
                    // settings page cannot say why the provider was rejected.
                    probe_log.push(crate::t_ep::EpProbe {
                        ep: EpKind::DirectMl,
                        device: dm.device,
                        adapter: None,
                        latency_ms: dm.gpu_ms,
                        ok: dm.device.is_some(),
                        reason: if dm.device.is_some() {
                            None
                        } else {
                            Some("no DirectML device beat the CPU baseline".to_string())
                        },
                    });
                    if let Some(device) = dm.device {
                        chosen_ep = EpKind::DirectMl;
                        gpu_device = Some(device);
                        probe_gpu_ms = dm.gpu_ms;
                    }
                    if probe_cpu_ms.is_none() {
                        probe_cpu_ms = Some(dm.cpu_ms);
                        if probe_gpu_ms.is_none() {
                            probe_gpu_ms = dm.gpu_ms;
                        }
                    }
                }
            }
        } else if accel_mode.requires_gpu() && lap_face_gpu_disabled() {
            accel_note =
                Some("GPU acceleration is disabled via LAP_FACE_GPU=0; using the CPU pool".to_string());
        }
        if gpu_runtime_failed() {
            chosen_ep = EpKind::Cpu;
            gpu_device = None;
            accel_note =
                Some("GPU failed earlier in this session; using the CPU pool".to_string());
        }
        if accel_mode.requires_gpu() && chosen_ep == EpKind::Cpu && accel_note.is_none() {
            accel_note = Some(
                "GPU was requested but no usable provider won the probe; using the CPU pool"
                    .to_string(),
            );
        }
        if let Some(device) = gpu_device {
            eprintln!(
                "[face-index] GPU mode: {} {:?} workers on device {device}",
                face_gpu_worker_count(high_quality),
                chosen_ep
            );
        }
        // Publish the decision: the settings page shows it, the clustering
        // backend follows it, and the next run does not probe again.
        crate::t_ep::publish_decision(crate::t_ep::EpDecision {
            requested: accel_mode.as_str().to_string(),
            effective: chosen_ep,
            device: gpu_device,
            adapter: None,
            probes: probe_log,
            decided_at: decided_at.unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |value| u64::try_from(value.as_millis()).unwrap_or(u64::MAX))
            }),
        });

        let worker_count = if gpu_device.is_some() {
            face_gpu_worker_count(high_quality)
        } else {
            face_worker_count()
        };
        let intra_threads = face_worker_intra_threads(worker_count);
        record_accel_state(FaceAccelInfo {
            requested: accel_mode.as_str().to_string(),
            effective: match chosen_ep {
                EpKind::Cuda => "cuda".to_string(),
                EpKind::DirectMl => "directml".to_string(),
                EpKind::Cpu => "cpu".to_string(),
            },
            device: gpu_device,
            workers: worker_count,
            intra_threads,
            cpu_ms: probe_cpu_ms,
            gpu_ms: probe_gpu_ms,
            note: accel_note.clone(),
        });

        let queue = Arc::new(TaskQueue::with_capacity(
            FACE_TASK_QUEUE_CAPACITY,
            worker_count,
        ));
        let (result_tx, result_rx) = mpsc::channel::<FaceTaskOutcome>();

        let mut workers = Vec::with_capacity(worker_count);
        // Refined-image counter, surfaced by the periodic progress log: a
        // speed collapse almost always coincides with the refine-trigger rate
        // changing (directory content), so the log should say so.
        let run_refined = Arc::new(AtomicU64::new(0));
        for _ in 0..worker_count {
            let queue = Arc::clone(&queue);
            let result_tx = result_tx.clone();
            let worker_model_dir = model_dir.clone();
            let worker_cancel = cancel_token.clone();
            let worker_refined = Arc::clone(&run_refined);
            workers.push(std::thread::spawn(move || {
                // Keep the UI responsive on huge libraries: inference threads run
                // below normal priority so rendering and IPC win the CPU.
                #[cfg(windows)]
                {
                    unsafe extern "system" {
                        fn GetCurrentThread() -> isize;
                        fn SetThreadPriority(handle: isize, priority: i32) -> i32;
                    }
                    const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
                    // SAFETY: pseudo-handle for the current thread; return ignored.
                    unsafe {
                        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                }
                // Keeps the bounded queue's consumer count accurate so a
                // producer blocked on a full queue stops when workers die.
                let _guard = WorkerGuard {
                    queue: Arc::clone(&queue),
                };
                let mut engine = FaceEngine::new();
                let mut loaded = false;
                let mut worker_ep = chosen_ep;
                let mut worker_device = gpu_device.unwrap_or(0);
                while let Some(task) = queue.pop() {
                    // Keep cancel response fast: skip remaining work promptly.
                    if *worker_cancel.lock().unwrap() {
                        break;
                    }
                    if !loaded {
                        let load_result = match worker_model_dir.as_deref() {
                            Some(dir) => engine.load_models_from_dir_with_ep(
                                dir,
                                intra_threads,
                                worker_ep,
                                worker_device,
                                Some(worker_profile),
                            ),
                            None => Err("models resource directory unavailable".to_string()),
                        };
                        match load_result {
                            Ok(()) => loaded = true,
                            Err(e) if worker_ep != EpKind::Cpu => {
                                // A GPU session that cannot even be created is
                                // not fatal: drop to CPU and keep working.
                                note_gpu_runtime_failure(&e, worker_ep);
                                worker_ep = EpKind::Cpu;
                                worker_device = 0;
                                engine = FaceEngine::new();
                                if let Some(dir) = worker_model_dir.as_deref() {
                                    if let Err(cpu_err) = engine.load_models_from_dir_with_ep(
                                        dir,
                                        intra_threads,
                                        EpKind::Cpu,
                                        0,
                                        Some(worker_profile),
                                    ) {
                                        eprintln!(
                                            "Face worker failed to load models on CPU: {cpu_err}"
                                        );
                                        let _ = result_tx
                                            .send(FaceTaskOutcome::WorkerStopped(cpu_err));
                                        break;
                                    }
                                    loaded = true;
                                } else {
                                    let _ = result_tx.send(FaceTaskOutcome::WorkerStopped(e));
                                    break;
                                }
                            }
                            Err(e) => {
                                eprintln!("Face worker failed to load models: {e}");
                                let _ = result_tx.send(FaceTaskOutcome::WorkerStopped(e));
                                break;
                            }
                        }
                    }
                    let process_once = |engine: &mut FaceEngine| {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            match &task.source {
                                FaceImageSource::Bytes(bytes) => {
                                    engine.process_image_from_bytes(bytes)
                                }
                                FaceImageSource::Path(path) => engine.process_image(path),
                            }
                        }))
                    };
                    let mut process_result = process_once(&mut engine);
                    // A single failed GPU inference used to demote the whole
                    // worker (and via the persisted decision, future runs) to
                    // CPU — one transient OOM under VRAM pressure turned into
                    // "fast for a while, then single digits for the rest of the
                    // run". Retry the image on the GPU once; only a second
                    // consecutive failure demotes.
                    if worker_ep != EpKind::Cpu
                        && matches!(&process_result, Ok(Err(_)))
                    {
                        process_result = process_once(&mut engine);
                    }
                    // A GPU inference error (OOM, driver reset) must not fail
                    // image after image: retry this one on CPU and stick to it.
                    if worker_ep != EpKind::Cpu
                        && matches!(&process_result, Ok(Err(_)))
                    {
                        let reason = match &process_result {
                            Ok(Err(e)) => e.clone(),
                            _ => "unknown GPU error".to_string(),
                        };
                        note_gpu_runtime_failure(&reason, worker_ep);
                        worker_ep = EpKind::Cpu;
                        worker_device = 0;
                        engine = FaceEngine::new();
                        loaded = false;
                        if let Some(dir) = worker_model_dir.as_deref()
                            && engine
                                .load_models_from_dir_with_ep(
                                    dir,
                                    intra_threads,
                                    EpKind::Cpu,
                                    0,
                                    Some(worker_profile),
                                )
                                .is_ok()
                        {
                            loaded = true;
                            process_result = process_once(&mut engine);
                        }
                    }
                    // A panicked worker must not keep using the corrupted engine.
                    let mut result = match process_result {
                        Ok(result) => result,
                        Err(_) => {
                            let _ = result_tx.send(FaceTaskOutcome::WorkerStopped(
                                "worker panicked while processing an image".to_string(),
                            ));
                            break;
                        }
                    };
                    // Small faces in a 512px thumbnail are upscaled to 112x112 and
                    // lose identity detail. Re-embed them from a scaled decode of
                    // the original — geometry comes from the thumbnail pass, so
                    // no second detection runs here (the old full re-detect at
                    // 1280-2048px dominated the per-image cost on people
                    // photos). The decision (and the face-scaled decode target)
                    // lives in `refine_decision`, shared with the bench so
                    // `--refine` reproduces production work.
                    if let Ok((faces, (proc_w, proc_h))) = &mut result
                        && let Some((refine_path, refine_target)) = refine_decision(
                            task.original_path.as_deref(),
                            task.original_width,
                            task.original_height,
                            (*proc_w, *proc_h),
                            faces,
                        )
                        && let Ok(decoded) =
                            load_for_face_analysis_with_target(&refine_path, refine_target)
                        && *proc_w > 0
                        && *proc_h > 0
                    {
                        let scale_x = decoded.width() as f32 / *proc_w as f32;
                        let scale_y = decoded.height() as f32 / *proc_h as f32;
                        engine.refine_small_face_embeddings(&decoded, scale_x, scale_y, faces);
                        worker_refined.fetch_add(1, Ordering::Relaxed);
                    }
                    let done = FaceTaskOutcome::Done {
                        file_id: task.file_id,
                        original_width: task.original_width,
                        original_height: task.original_height,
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

        // Producer: prefetch thumbnail bytes and enqueue compute tasks. The
        // queue is bounded, so this blocks instead of buffering a whole
        // library of thumbnails in memory (`push` returns false when the pool
        // has no consumer left, which ends production).
        //
        // It runs on its own thread so the consumer below can drain results
        // *while* production is still going. Without that, every result would
        // sit in the unbounded result channel until the last file was enqueued,
        // which is the same kind of memory growth the bounded queue removed on
        // the input side.
        let producer_queue = Arc::clone(&queue);
        let producer_cancel = cancel_token.clone();
        let producer_app = app_handle.clone();
        let producer_library_id = scan_library_id.clone();
        let producer = std::thread::spawn(move || {
            // Closes the queue even if this thread panics, so workers (and thus
            // the consumer) never wait forever for more tasks.
            let _guard = ProducerGuard {
                queue: Arc::clone(&producer_queue),
            };
            const PREWARM_CHUNK: usize = 128;
            const PREWARM_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
            let mut cancelled_by_producer = false;
            let mut index = 0usize;
            let library_active = || {
                crate::t_config::current_library_id().ok().as_deref()
                    == Some(producer_library_id.as_str())
            };
            'chunks: while index < files.len() {
                if *producer_cancel.lock().unwrap() || !library_active() {
                    cancelled_by_producer = true;
                    break;
                }
                let end = (index + PREWARM_CHUNK).min(files.len());
                let mut missing: Vec<usize> = Vec::new();
                for (i, (file_id, file_path, width, height)) in
                    files.iter().enumerate().take(end).skip(index)
                {
                    if *producer_cancel.lock().unwrap() || !library_active() {
                        cancelled_by_producer = true;
                        break;
                    }
                    let thumb = crate::t_cmds::with_current_library(&producer_library_id, || {
                        t_sqlite::AThumb::fetch(*file_id)
                    });
                    if let Ok(Some(thumb)) = &thumb {
                        if let Some(bytes) = &thumb.thumb_data {
                            if !producer_queue.push(FaceTask {
                                file_id: *file_id,
                                original_width: *width,
                                original_height: *height,
                                source: FaceImageSource::Bytes(bytes.clone()),
                                original_path: (!crate::t_utils::is_cloud_only_path(file_path))
                                    .then(|| file_path.clone()),
                            }) {
                                eprintln!("Face task queue closed; stopping production");
                                break 'chunks;
                            }
                            continue;
                        }
                        // A cached failure (error_code 1) cannot be regenerated;
                        // decode the original instead of waiting.
                        if thumb.error_code == 1 {
                            if crate::t_utils::content_readable(file_path)
                                && !producer_queue.push(FaceTask {
                                    file_id: *file_id,
                                    original_width: *width,
                                    original_height: *height,
                                    source: FaceImageSource::Path(file_path.clone()),
                                    original_path: None,
                                })
                            {
                                eprintln!("Face task queue closed; stopping production");
                                break 'chunks;
                            }
                            continue;
                        }
                    }
                    // Reading the online-only original would download it; retry once it is local.
                    if crate::t_utils::is_cloud_only_path(file_path) {
                        continue;
                    }
                    // Generate missing previews in parallel on the thumbnail
                    // pool instead of making two face workers decode originals.
                    let thumbnail_size = match &thumb {
                        Ok(Some(thumb)) => thumb
                            .thumb_size
                            .and_then(|size| u32::try_from(size).ok())
                            .filter(|size| (64..=4096).contains(size))
                            .unwrap_or(512),
                        _ => 512,
                    };
                    crate::t_thumb_queue::enqueue_priority(
                        &producer_app,
                        crate::t_thumb_queue::ThumbnailJob {
                            library_id: producer_library_id.clone(),
                            album_id: 0,
                            file_id: *file_id,
                            file_path: file_path.clone(),
                            file_type: 0,
                            invalidate: false,
                            priority: crate::t_thumb_queue::ThumbPriority::FacePrewarm,
                            kind: crate::t_thumb_queue::ThumbnailJobKind::FacePrewarm {
                                thumbnail_size,
                            },
                        },
                    );
                    missing.push(i);
                }
                if cancelled_by_producer {
                    break;
                }
                for i in missing {
                    if *producer_cancel.lock().unwrap() || !library_active() {
                        cancelled_by_producer = true;
                        break;
                    }
                    let (file_id, file_path, width, height) = &files[i];
                    let wait_start = Instant::now();
                    let mut bytes: Option<Vec<u8>> = None;
                    loop {
                        if *producer_cancel.lock().unwrap() || !library_active() {
                            cancelled_by_producer = true;
                            break;
                        }
                        match crate::t_cmds::with_current_library(&producer_library_id, || {
                            t_sqlite::AThumb::fetch(*file_id)
                        }) {
                            Ok(Some(thumb)) if thumb.thumb_data.is_some() => {
                                bytes = thumb.thumb_data;
                                break;
                            }
                            Ok(Some(thumb)) if thumb.error_code == 1 => break,
                            _ => {}
                        }
                        if crate::t_thumb_queue::prewarm_failed(*file_id) {
                            break;
                        }
                        if wait_start.elapsed() >= PREWARM_WAIT {
                            eprintln!(
                                "Face thumbnail prewarm timed out for {file_path}; decoding original"
                            );
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    if cancelled_by_producer {
                        break;
                    }
                    let source = match bytes {
                        Some(bytes) => Some(FaceImageSource::Bytes(bytes)),
                        None if crate::t_utils::content_readable(file_path) => {
                            Some(FaceImageSource::Path(file_path.clone()))
                        }
                        None => None,
                    };
                    let Some(source) = source else {
                        continue;
                    };
                    let original_path = match &source {
                        FaceImageSource::Bytes(_)
                            if !crate::t_utils::is_cloud_only_path(file_path) =>
                        {
                            Some(file_path.clone())
                        }
                        _ => None,
                    };
                    if !producer_queue.push(FaceTask {
                        file_id: *file_id,
                        original_width: *width,
                        original_height: *height,
                        source,
                        original_path,
                    }) {
                        eprintln!("Face task queue closed; stopping production");
                        break 'chunks;
                    }
                }
                index = end;
            }
            cancelled_by_producer
        });

        // Consumer: collect outcomes and write results in batches.
        let index_started = Instant::now();
        let mut last_emit_at = Instant::now();
        let mut last_emit_current = processed_count;
        let mut last_diag_log = Instant::now();
        let mut diag_refined_base = 0u64;
        let mut diag_current_base = processed_count;
        let mut library_switched = false;
        while let Ok(outcome) = result_rx.recv() {
            if !library_switched
                && crate::t_config::current_library_id().ok().as_deref()
                    != Some(scan_library_id.as_str())
            {
                library_switched = true;
            }
            if library_switched {
                cancelled = true;
                continue;
            }
            match outcome {
                FaceTaskOutcome::WorkerStopped(reason) => {
                    eprintln!("Face worker stopped early: {reason}");
                }
                FaceTaskOutcome::Done {
                    file_id,
                    original_width: width,
                    original_height: height,
                    result,
                } => {
                    current += 1;

                    match result {
                        Ok((mut faces, (proc_w, proc_h))) => {
                            // Bboxes come from the processed image (thumbnail or a
                            // scaled decode); map them back to original pixels.
                            if proc_w > 0 && proc_h > 0 && width > 0 && height > 0 {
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
                                    "quality": face_data.quality,
                                })
                                .to_string();
                                face_rows.push((bbox_json, face_data.embedding.clone()));
                            }
                            pending_writes.push((file_id, status, face_rows));
                        }
                        Err(e) => {
                            eprintln!("Failed to process image: {e}");
                            // Status 2 means the image was processed without a
                            // face result, so resume will not retry it.
                            pending_writes.push((file_id, 2, Vec::new()));
                        }
                    }

                    // Batch DB writes: one transaction per 32 images instead of
                    // one transaction per image.
                    if pending_writes.len() >= 32 {
                        let stored_faces = flush_pending_face_writes(
                            &db_conn,
                            &mut pending_writes,
                            &mut total_faces,
                            embedding_tag,
                        );
                        // P1-1: attach freshly stored faces to existing
                        // people right away so imports land organized.
                        if let Some(assigner) = incremental_assigner.as_mut() {
                            for row in stored_faces {
                                let _ = assigner.assign(
                                    row.face_id,
                                    &row.embedding,
                                    row.quality,
                                );
                            }
                        }
                    }

                    // Periodic progress update: every 50 files or 500ms
                    // (whichever comes first), plus the final image, so the UI
                    // stays live without flooding IPC on fast machines.
                    let since_emit = current.saturating_sub(last_emit_current);
                    if since_emit >= 50
                        || current == total_files
                        || last_emit_at.elapsed() >= std::time::Duration::from_millis(500)
                    {
                        last_emit_current = current;
                        last_emit_at = Instant::now();
                        let per_sec = if index_started.elapsed().as_secs_f64() > 0.0 {
                            (current.saturating_sub(processed_count)) as f64
                                / index_started.elapsed().as_secs_f64()
                        } else {
                            0.0
                        };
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
                                "phase": "indexing",
                                "processed_per_sec": (per_sec * 10.0).round() / 10.0
                            }),
                        );

                        // Diagnostic log every 30s: windowed rate plus the two
                        // signals that explain a mid-run speed collapse (a
                        // rising refine-trigger rate, GPU workers demoting to
                        // CPU). Numbers are windowed, not cumulative, so a
                        // change is visible immediately.
                        if last_diag_log.elapsed() >= std::time::Duration::from_secs(30) {
                            let window_secs = last_diag_log.elapsed().as_secs_f64();
                            let refined_now = run_refined.load(Ordering::Relaxed);
                            let window_current = current.saturating_sub(diag_current_base);
                            let window_refined = refined_now.saturating_sub(diag_refined_base);
                            crate::t_log::info(
                                "face-index",
                                &format!(
                                    "progress: {current}/{total_files}, {rate:.1}/s overall, {window_rate:.1}/s last {window_secs:.0}s, refined {window_refined} images in window ({refine_share:.0}%), gpu demotions {demotions}",
                                    rate = (current.saturating_sub(processed_count)) as f64
                                        / index_started.elapsed().as_secs_f64().max(0.001),
                                    window_rate = window_current as f64 / window_secs.max(0.001),
                                    window_refined = window_refined,
                                    refine_share = window_refined as f64
                                        / window_current.max(1) as f64
                                        * 100.0,
                                    demotions = GPU_RUNTIME_DEMOTIONS.load(Ordering::Relaxed),
                                ),
                            );
                            last_diag_log = Instant::now();
                            diag_refined_base = refined_now;
                            diag_current_base = current;
                        }
                    }
                }
            }
        }

        // Wait for all workers to exit, then flush whatever was gathered
        // (including results computed before a cancel).
        if producer.join().unwrap_or(false) {
            cancelled = true;
        }
        for worker in workers {
            let _ = worker.join();
        }
        let stored_faces =
            flush_pending_face_writes(&db_conn, &mut pending_writes, &mut total_faces, embedding_tag);
        if let Some(assigner) = incremental_assigner.as_mut() {
            for row in stored_faces {
                let _ = assigner.assign(row.face_id, &row.embedding, row.quality);
            }
        }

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
            let mut progress = progress_token.lock().unwrap_or_else(|e| e.into_inner());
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
        let cluster_library_id = scan_library_id.clone();
        // P1-1: when the incremental assigner covered essentially all faces of
        // this run (>=80%), the people set is already up to date and the full
        // graph clustering would only churn auto names. mode = "full" (the
        // rebuild menu) and low coverage (first run, reset, brand-new people)
        // still rerun the whole graph.
        let incremental_assigned = incremental_assigner
            .as_ref()
            .map(|assigner| assigner.assigned_count())
            .unwrap_or(0);
        let skip_full_clustering = !cluster_mode_full
            && incremental_assigned > 0
            && total_faces > 0
            && incremental_assigned * 5 >= total_faces;
        if skip_full_clustering {
            eprintln!(
                "[face-index] incremental clustering placed {incremental_assigned}/{total_faces} faces; full recluster skipped"
            );
        }
        let mut cluster_error: Option<String> = None;
        let total_persons = if skip_full_clustering {
            t_sqlite::Person::get_all(0).map(|list| list.len()).unwrap_or(0)
        } else {
            match crate::t_cmds::with_current_library(&scan_library_id, || {
                t_cluster::cluster_faces(
                    epsilon,
                    auto_calibrate,
                    embedding_tag,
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
                        *cancel_token_cluster.lock().unwrap_or_else(|e| e.into_inner())
                            || crate::t_config::current_library_id().ok().as_deref() != Some(cluster_library_id.as_str())
                    },
                )
            }) {
                Ok(count) => {
                    cluster_error = None;
                    count
                }
                Err(e) => {
                    // A windowed app's stderr is invisible: log it properly and
                    // surface it in the finished event, otherwise a failed
                    // clustering silently ends as "completed, 0 people".
                    crate::t_log::error("face-index", &format!("Clustering failed: {e}"));
                    cluster_error = Some(e);
                    0
                }
            }
        };
        let cancelled_during_cluster = *cancel_token.lock().unwrap_or_else(|e| e.into_inner())
            || crate::t_config::current_library_id().ok().as_deref() != Some(scan_library_id.as_str());

        // 5. Finished
        let _ = app_handle.emit(
            "face_index_finished",
            serde_json::json!({
                "total_faces": total_faces,
                "total_persons": total_persons,
                "cancelled": cancelled_during_cluster,
                "error": cluster_error,
            }),
        );
        reset_status();
    });

    Ok(())
}

pub mod bench;
pub mod dump;
pub mod eval;
pub mod eval_set;

/// Escape hatch used by `lap face-eval` to measure the pre-alignment pipeline:
/// `LAP_FACE_LEGACY_ALIGN=1` restores the padded box crop.
fn legacy_alignment_disabled() -> bool {
    std::env::var("LAP_FACE_LEGACY_ALIGN")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Escape hatch used by `lap face-eval`: `LAP_FACE_BGR=1` feeds the detector
/// BGR planes (the legacy behaviour) instead of RGB.
fn detection_plane_bgr() -> bool {
    std::env::var("LAP_FACE_BGR")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

#[cfg(test)]
mod queue_tests {
    use super::{FaceBox, FaceImageSource, FaceTask, TaskQueue, WorkerGuard, is_small_or_yawed_face, rescale_crop_centered};

    #[test]
    fn adaptive_multiscale_tta_keeps_template_size_and_triggers_only_for_small_or_yawed() {
        let mut img = image::RgbImage::new(112, 112);
        for pixel in img.pixels_mut() {
            *pixel = image::Rgb([128, 64, 32]);
        }
        let zoomed = rescale_crop_centered(&img, 1.15);
        assert_eq!(zoomed.dimensions(), (112, 112));
        assert_eq!(zoomed.get_pixel(56, 56), &image::Rgb([128, 64, 32]));

        let mut bbox = FaceBox {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            confidence: 0.9,
            landmarks: None,
        };
        assert!(!is_small_or_yawed_face(&bbox));
        bbox.width = 40.0;
        assert!(is_small_or_yawed_face(&bbox));
        bbox.width = 100.0;
        bbox.landmarks = Some(vec![
            (30.0, 40.0),
            (70.0, 40.0),
            (78.0, 70.0),
            (35.0, 95.0),
            (65.0, 95.0),
        ]);
        assert!(is_small_or_yawed_face(&bbox));
    }

    use std::sync::Arc;
    fn task(file_id: i64) -> FaceTask {
        FaceTask {
            file_id,
            original_width: 0,
            original_height: 0,
            source: FaceImageSource::Bytes(Vec::new()),
            original_path: None,
        }
    }

    /// A producer blocked on a full queue must give up once the last worker is
    /// gone, otherwise indexing would hang forever instead of finishing.
    #[test]
    fn producer_stops_when_the_last_worker_exits() {
        let queue = Arc::new(TaskQueue::with_capacity(1, 1));
        {
            // A worker that exits immediately (no task to consume, so no pop).
            let worker_queue = Arc::clone(&queue);
            std::thread::spawn(move || {
                let _guard = WorkerGuard {
                    queue: Arc::clone(&worker_queue),
                };
            })
            .join()
            .unwrap();
        }
        // No consumer is left: neither push may block.
        let started = std::time::Instant::now();
        assert!(!queue.push(task(2)));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    /// Closing the queue wakes a blocked producer, and a drained + closed queue
    /// makes `pop` return `None` so workers terminate.
    #[test]
    fn close_unblocks_producer_and_drains_workers() {
        let queue = Arc::new(TaskQueue::with_capacity(1, 2));
        assert!(queue.push(task(1)));
        queue.close();
        assert!(queue.pop().is_some());
        assert!(queue.pop().is_none());
        assert!(!queue.push(task(3)));
    }
}


#[cfg(test)]
mod accel_mode_tests {
    use super::{cached_decision_state, FaceAccelMode};

    #[test]
    fn a_cached_decision_keeps_its_age_and_its_history() {
        let decision = crate::t_ep::EpDecision {
            requested: "auto".to_string(),
            effective: crate::t_ep::EpKind::Cuda,
            device: Some(0),
            adapter: None,
            probes: vec![crate::t_ep::EpProbe {
                ep: crate::t_ep::EpKind::Cpu,
                device: None,
                adapter: None,
                latency_ms: Some(100.0),
                ok: true,
                reason: None,
            }],
            decided_at: 42,
        };
        let (age, probes) = cached_decision_state(Some(&decision));
        assert_eq!(age, Some(42));
        assert_eq!(probes.len(), 1);
        // No cached decision: there is nothing to keep.
        let (age, probes) = cached_decision_state(None);
        assert_eq!(age, None);
        assert!(probes.is_empty());
    }

    #[test]
    fn the_backend_preference_parses_to_its_provider() {
        assert_eq!(FaceAccelMode::parse(Some("auto")), FaceAccelMode::Auto);
        assert_eq!(FaceAccelMode::parse(Some("cpu")), FaceAccelMode::Cpu);
        assert_eq!(FaceAccelMode::parse(Some("cuda")), FaceAccelMode::Cuda);
        assert_eq!(FaceAccelMode::parse(Some("nvidia")), FaceAccelMode::Cuda);
        assert_eq!(FaceAccelMode::parse(Some("directml")), FaceAccelMode::DirectMl);
        assert_eq!(FaceAccelMode::parse(Some("dml")), FaceAccelMode::DirectMl);
        // The old "gpu" value meant "any working GPU"; CUDA is the strongest
        // provider and DirectML stays the fallback.
        assert_eq!(FaceAccelMode::parse(Some("gpu")), FaceAccelMode::Cuda);
        assert_eq!(FaceAccelMode::parse(None), FaceAccelMode::Auto);
        assert_eq!(FaceAccelMode::parse(Some("nonsense")), FaceAccelMode::Auto);
    }

    #[test]
    fn the_backend_preference_round_trips_through_its_name() {
        for mode in [
            FaceAccelMode::Auto,
            FaceAccelMode::Cpu,
            FaceAccelMode::Cuda,
            FaceAccelMode::DirectMl,
        ] {
            assert_eq!(FaceAccelMode::parse(Some(mode.as_str())), mode);
        }
    }

    #[test]
    fn a_cached_decision_is_reused_only_while_it_still_answers_the_question() {
        use super::can_reuse_decision;
        let decision = |effective: crate::t_ep::EpKind, device: Option<i32>| {
            crate::t_ep::EpDecision {
                requested: "auto".to_string(),
                effective,
                device,
                adapter: None,
                probes: Vec::new(),
                decided_at: 0,
            }
        };
        // CUDA needs the pack runtime and a device.
        assert!(can_reuse_decision(
            &decision(crate::t_ep::EpKind::Cuda, Some(0)),
            FaceAccelMode::Auto,
            true,
            true
        ));
        assert!(!can_reuse_decision(
            &decision(crate::t_ep::EpKind::Cuda, Some(0)),
            FaceAccelMode::Auto,
            false,
            true
        ));
        assert!(!can_reuse_decision(
            &decision(crate::t_ep::EpKind::Cuda, None),
            FaceAccelMode::Auto,
            true,
            true
        ));
        // A forced CPU run never reuses a GPU decision.
        assert!(!can_reuse_decision(
            &decision(crate::t_ep::EpKind::Cuda, Some(0)),
            FaceAccelMode::Cpu,
            true,
            true
        ));
        // DirectML needs the mode to allow it.
        assert!(can_reuse_decision(
            &decision(crate::t_ep::EpKind::DirectMl, Some(0)),
            FaceAccelMode::Auto,
            true,
            true
        ));
        assert!(!can_reuse_decision(
            &decision(crate::t_ep::EpKind::DirectMl, Some(0)),
            FaceAccelMode::Cuda,
            true,
            true
        ));
        // A CPU decision is reused while no pack is installed, and probed
        // again once one is.
        assert!(can_reuse_decision(
            &decision(crate::t_ep::EpKind::Cpu, None),
            FaceAccelMode::Auto,
            true,
            false
        ));
        assert!(!can_reuse_decision(
            &decision(crate::t_ep::EpKind::Cpu, None),
            FaceAccelMode::Auto,
            true,
            true
        ));
    }

    #[test]
    fn a_forced_provider_never_falls_back_to_another_gpu() {
        // A forced CUDA run must not end up on DirectML: the decision chain
        // falls back to the CPU as well.
        assert!(!FaceAccelMode::Cuda.allows_directml());
        assert!(FaceAccelMode::Cuda.allows_cuda());
        // The automatic mode may try both providers, in that order.
        assert!(FaceAccelMode::Auto.allows_cuda());
        assert!(FaceAccelMode::Auto.allows_directml());
        // A forced DirectML run never tries CUDA.
        assert!(FaceAccelMode::DirectMl.allows_directml());
        assert!(!FaceAccelMode::DirectMl.allows_cuda());
    }

    #[test]
    fn only_the_cpu_mode_forbids_the_gpu() {
        assert!(!FaceAccelMode::Cpu.allows_gpu());
        assert!(FaceAccelMode::Auto.allows_gpu());
        assert!(FaceAccelMode::Cuda.allows_gpu());
        assert!(FaceAccelMode::DirectMl.allows_gpu());
        // A forced provider does not need a speedup measurement.
        assert!(!FaceAccelMode::Auto.requires_gpu());
        assert!(FaceAccelMode::Cuda.requires_gpu());
        assert!(FaceAccelMode::DirectMl.requires_gpu());
        // DirectML was asked for explicitly, so CUDA stays out of the way.
        assert!(FaceAccelMode::Auto.allows_cuda());
        assert!(FaceAccelMode::Cuda.allows_cuda());
        assert!(!FaceAccelMode::DirectMl.allows_cuda());
    }
}

#[cfg(all(test, windows))]
mod gpu_selection_tests {
    use super::{GpuAdapter, is_discrete_adapter, probe_order};

    fn adapter(id: u32, name: &str, vram_mb: u64, software: bool) -> GpuAdapter {
        GpuAdapter {
            id,
            name: name.to_string(),
            dedicated_vram_mb: vram_mb,
            software,
        }
    }

    /// A typical hybrid laptop: id 0 is the iGPU, id 1 the discrete card. The
    /// discrete card must be probed first, otherwise "GPU acceleration" ends up
    /// running on the integrated GPU (the bug this ranking exists to prevent).
    #[test]
    fn discrete_adapter_is_probed_first() {
        let adapters = [
            adapter(0, "Intel(R) Iris(R) Xe Graphics", 128, false),
            adapter(1, "NVIDIA GeForce RTX 3060 Laptop GPU", 6144, false),
        ];
        assert!(!is_discrete_adapter(&adapters[0]));
        assert!(is_discrete_adapter(&adapters[1]));
        let order = probe_order(&adapters, 5);
        assert_eq!(order.first().copied(), Some(1));
        // Only ids backed by a real adapter may be probed: ORT accepts bogus
        // DirectML device ids and silently runs them on the default adapter,
        // which is how "GPU mode" can leave the discrete card idle.
        assert_eq!(order, vec![1, 0]);
    }

    /// Among several discrete cards the one with more VRAM wins, and software
    /// adapters are never probed.
    #[test]
    fn larger_discrete_wins_and_software_is_dropped() {
        let adapters = [
            adapter(0, "Microsoft Basic Render Driver", 0, true),
            adapter(1, "NVIDIA RTX 3060", 6144, false),
            adapter(2, "NVIDIA RTX 4090", 24564, false),
            adapter(3, "Intel UHD", 0, false),
        ];
        let order = probe_order(&adapters, 5);
        assert_eq!(order[0], 2);
        assert_eq!(order[1], 1);
        assert!(!order.contains(&0), "software adapter must not be probed");
    }
}

#[cfg(test)]
mod embed_plane_tests {
    use super::{build_embed_plane, normalize_embedding};

    /// The batched input must be byte-identical to what the old per-pass
    /// writer produced, or batched TTA would silently change every embedding.
    #[test]
    fn plane_matches_the_legacy_per_pixel_layout() {
        let mut img = image::RgbImage::new(112, 112);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            *pixel = image::Rgb([(x % 251) as u8, (y % 249) as u8, ((x + y) % 253) as u8]);
        }

        let plane = build_embed_plane(&img, false);
        for (x, y, pixel) in img.enumerate_pixels() {
            let expected = (f32::from(pixel[0]) - 127.5) / 128.0;
            assert!((plane[[0, y as usize, x as usize]] - expected).abs() < 1e-6);
            let expected_g = (f32::from(pixel[1]) - 127.5) / 128.0;
            assert!((plane[[1, y as usize, x as usize]] - expected_g).abs() < 1e-6);
            let expected_b = (f32::from(pixel[2]) - 127.5) / 128.0;
            assert!((plane[[2, y as usize, x as usize]] - expected_b).abs() < 1e-6);
        }

        let flipped = build_embed_plane(&img, true);
        for (x, y, pixel) in img.enumerate_pixels() {
            let dst = 111 - x as usize;
            let expected = (f32::from(pixel[0]) - 127.5) / 128.0;
            assert!((flipped[[0, y as usize, dst]] - expected).abs() < 1e-6);
        }
    }

    /// Zero and non-finite rows are rejected; a real row comes back normalized.
    #[test]
    fn normalize_rejects_degenerate_rows() {
        assert!(normalize_embedding(&[0.0; 4]).is_err());
        assert!(normalize_embedding(&[f32::NAN; 4]).is_err());
        let normalized = normalize_embedding(&[3.0, 4.0, 0.0, 0.0]).unwrap();
        assert!((normalized[0] - 0.6).abs() < 1e-6);
        assert!((normalized[1] - 0.8).abs() < 1e-6);
    }
}
