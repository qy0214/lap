//! Built-in face-indexing benchmark and equivalence measurement (P3).
//!
//! Two entry points use this module:
//!
//! * `lap bench --dir <photos> [--n 300] [--accel auto|cpu|gpu] [--out report.json]`
//!   (headless CLI, no window, no database);
//! * the ignored cargo test in `tests` below, kept for CI-less development.
//!
//! The report answers the acceptance questions from the performance plan:
//! how much faster the worker pool is than the original serial path, and
//! whether the results are equivalent (face count, bbox IoU, embedding
//! cosine), on the same machine and the same samples.

use super::{
    FaceData, FaceEngine, FaceTask, FaceTaskOutcome, StageTimings, TaskQueue, build_session,
    face_gpu_worker_count, face_worker_count, face_worker_intra_threads, probe_directml,
    refine_decision,
};
use crate::t_ep::EpKind;
use serde_json::{json, Value};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Instant;

/// Benchmark configuration (CLI flags land here).
#[derive(Debug, Clone)]
pub struct BenchOptions {
    /// Directory scanned for sample photos (jpg/jpeg/png).
    pub dir: PathBuf,
    /// Maximum number of samples to use.
    pub limit: usize,
    /// "auto" (default), "cpu" or "gpu".
    pub acceleration: String,
    /// Model directory override; defaults to the bundled resources.
    pub model_dir: Option<PathBuf>,
    /// Worker-count override; `None` uses the production rule. Lets a machine
    /// sweep `--workers` to check whether the adaptive rule is actually good.
    pub workers: Option<usize>,
    /// Model profile: None/"fast" = buffalo_s, "accurate" = buffalo_l,
    /// "ultra" = antelopev2 (R100).
    pub profile: Option<String>,
    /// Reproduce the production stage-2 small-face re-decode (needs original
    /// files readable at the sampled paths).
    pub refine: bool,
}

impl BenchOptions {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            limit: 300,
            acceleration: "auto".to_string(),
            model_dir: None,
            workers: None,
            profile: None,
            refine: false,
        }
    }
}

/// Result of one measured phase.
struct PhaseResult {
    seconds: f64,
    faces: usize,
    processed: usize,
    per_sample: Vec<Vec<FaceData>>,
    stages: StageTimings,
}

/// Corresponds to the `lap bench` CLI sub-command.
pub const USAGE: &str = "Usage: lap bench --dir <photos> [--n 300] [--accel auto|cpu|gpu|cuda] [--profile fast|accurate|ultra] [--refine] [--workers N] [--models <dir>] [--out report.json]";

/// Whether the directory carries a detector any profile can run (fast pack
/// ships det_500m, accurate pack det_10g, ultra pack scrfd_10g_bnkps).
fn model_dir_matches(dir: &Path) -> bool {
    dir.join(crate::t_common::DETECTION_MODEL).exists()
        || dir.join(crate::t_common::DETECTION_MODEL_HQ).exists()
        || dir.join(crate::t_common::DETECTION_MODEL_ULTRA).exists()
}

/// Resolve the model directory for a standalone (CLI) run.
pub(crate) fn resolve_model_dir(override_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = override_dir {
        if model_dir_matches(dir) {
            return Ok(dir.to_path_buf());
        }
        return Err(format!(
            "No {} / {} / {} in the given model directory {}",
            crate::t_common::DETECTION_MODEL,
            crate::t_common::DETECTION_MODEL_HQ,
            crate::t_common::DETECTION_MODEL_ULTRA,
            dir.display()
        ));
    }
    if let Ok(dir) = std::env::var("LAP_BENCH_MODELS") {
        let path = PathBuf::from(dir);
        if model_dir_matches(&path) {
            return Ok(path);
        }
    }
    let candidates = [
        // Installed / portable builds: models sit next to the executable
        // (`models\` per bundle.resources, `resources\models\` for dev layouts).
        // These win over the crate path so a shipped build never picks up a
        // developer checkout that happens to exist on the same machine.
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.join("models")))
            .unwrap_or_default(),
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.join("resources").join("models")))
            .unwrap_or_default(),
        // Development builds: resources live next to the crate manifest.
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("models"),
        // On-demand face model packs (insightface weights are not bundled in
        // distributed packages; see `t_model_pack`). Last resort.
        crate::t_model_pack::install_dir().unwrap_or_default(),
    ];
    for candidate in candidates {
        if model_dir_matches(&candidate) {
            return Ok(candidate);
        }
    }
    Err(
        "AI models not found; pass --models <dir> or run scripts/download_models.ps1"
            .to_string(),
    )
}

fn collect_samples(dir: &Path, limit: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(dir).into_iter().filter_map(std::result::Result::ok) {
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

/// Decode each sample once and re-encode it at ~512px, which is what the real
/// indexing pipeline feeds workers (stored thumbnail bytes). Both phases then
/// measure detection + embedding, not disk IO. With `refine`, the original
/// path and real dimensions ride along so the stage-2 small-face re-decode of
/// the production pipeline is exercised too.
fn prepare_samples(paths: &[PathBuf], refine: bool) -> Vec<BenchSample> {
    paths
        .iter()
        .filter_map(|p| {
            let img = image::open(p).ok()?;
            let original = (img.width(), img.height());
            let small = if img.width() > 512 || img.height() > 512 {
                img.resize(512, 512, image::imageops::FilterType::Triangle)
            } else {
                img
            };
            let mut buf = Cursor::new(Vec::new());
            small.write_to(&mut buf, image::ImageFormat::Jpeg).ok()?;
            Some(BenchSample {
                bytes: buf.into_inner(),
                original_path: refine.then(|| p.clone()),
                original_width: original.0,
                original_height: original.1,
            })
        })
        .collect()
}

/// One prepared benchmark sample: thumbnail bytes plus (optionally) the
/// original file info the production pipeline carries for stage-2 refinement.
struct BenchSample {
    bytes: Vec<u8>,
    original_path: Option<PathBuf>,
    original_width: u32,
    original_height: u32,
}

/// Peak resident set size in MiB for this process (None where unsupported).
fn peak_rss_mb() -> Option<u64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[allow(non_snake_case)]
        struct ProcessMemoryCounters {
            cb: u32,
            PageFaultCount: u32,
            PeakWorkingSetSize: usize,
            WorkingSetSize: usize,
            QuotaPeakPagedPoolUsage: usize,
            QuotaPagedPoolUsage: usize,
            QuotaPeakNonPagedPoolUsage: usize,
            QuotaNonPagedPoolUsage: usize,
            PagefileUsage: usize,
            PeakPagefileUsage: usize,
        }

        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(
                process: isize,
                counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }

        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            PageFaultCount: 0,
            PeakWorkingSetSize: 0,
            WorkingSetSize: 0,
            QuotaPeakPagedPoolUsage: 0,
            QuotaPagedPoolUsage: 0,
            QuotaPeakNonPagedPoolUsage: 0,
            QuotaNonPagedPoolUsage: 0,
            PagefileUsage: 0,
            PeakPagefileUsage: 0,
        };
        // SAFETY: `counters` is a correctly sized stack structure; the call
        // only writes into it. Kernel32 exports K32GetProcessMemoryInfo.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        if ok == 0 {
            None
        } else {
            Some((counters.PeakWorkingSetSize / (1024 * 1024)) as u64)
        }
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kb / 1024);
            }
        }
        None
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

/// Serial baseline: one engine, four intra-op threads — the behavior of the
/// original implementation (always CPU).
fn run_serial(
    samples: &[BenchSample],
    model_dir: &Path,
    intra: usize,
    profile: Option<&str>,
) -> Result<PhaseResult, String> {
    let mut engine = FaceEngine::new();
    engine.load_models_from_dir_with_ep(model_dir, intra, EpKind::Cpu, 0, profile)?;
    let mut per_sample = Vec::with_capacity(samples.len());
    let mut faces = 0usize;
    let mut stages = StageTimings::default();
    let start = Instant::now();
    for sample in samples {
        let mut timings = StageTimings::default();
        let found = engine
            .process_bytes_timed(&sample.bytes, &mut timings)
            .map_or_default(|(faces, _)| faces);
        stages.merge(&timings);
        faces += found.len();
        per_sample.push(found);
    }
    Ok(PhaseResult {
        seconds: start.elapsed().as_secs_f64(),
        faces,
        processed: samples.len(),
        per_sample,
        stages,
    })
}

/// Pool phase: the production worker pool (bounded queue, per-worker engines),
/// on the given execution provider. `workers` overrides the adaptive rule when
/// set.
fn run_pool(
    samples: &[BenchSample],
    model_dir: &Path,
    ep: EpKind,
    device: i32,
    profile: Option<&str>,
    workers_override: Option<usize>,
) -> Result<PhaseResult, String> {
    let worker_count = match (workers_override, ep) {
        (Some(count), _) => count.max(1),
        (None, EpKind::Cpu) => face_worker_count(),
        (None, _) => face_gpu_worker_count(crate::t_common::profile_is_high_quality(profile)),
    };
    let intra = face_worker_intra_threads(worker_count);
    let profile_owned = profile.map(str::to_owned);
    let queue = Arc::new(TaskQueue::with_capacity(
        super::FACE_TASK_QUEUE_CAPACITY,
        worker_count,
    ));
    let (result_tx, result_rx) = mpsc::channel::<FaceTaskOutcome>();
    // Stage timings are summed across workers with atomics: bench-only cost.
    let stage_decode = Arc::new(AtomicU64::new(0));
    let stage_detect = Arc::new(AtomicU64::new(0));
    let stage_embed = Arc::new(AtomicU64::new(0));

    let mut workers = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let queue = Arc::clone(&queue);
        let result_tx = result_tx.clone();
        let model_dir = model_dir.to_path_buf();
        let profile = profile_owned.clone();
        let stage_decode = Arc::clone(&stage_decode);
        let stage_detect = Arc::clone(&stage_detect);
        let stage_embed = Arc::clone(&stage_embed);
        workers.push(std::thread::spawn(move || {
            let _guard = super::WorkerGuard {
                queue: Arc::clone(&queue),
            };
            let mut engine = FaceEngine::new();
            let mut loaded = false;
            while let Some(task) = queue.pop() {
                if !loaded {
                    if engine
                        .load_models_from_dir_with_ep(
                            &model_dir,
                            intra,
                            ep,
                            device,
                            profile.as_deref(),
                        )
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
                    super::FaceImageSource::Bytes(bytes) => bytes,
                    super::FaceImageSource::Path(_) => continue,
                };
                let mut timings = StageTimings::default();
                let mut result = engine.process_bytes_timed(bytes, &mut timings);
                // Mirror the production stage-2 refinement so --refine measures
                // the same re-decode + re-embed work (no second detection).
                if let Ok((faces, (proc_w, proc_h))) = &mut result
                    && let Some((refine_path, refine_target)) = refine_decision(
                        task.original_path.as_deref(),
                        task.original_width,
                        task.original_height,
                        (*proc_w, *proc_h),
                        faces,
                    )
                    && let Ok(decoded) =
                        super::load_for_face_analysis_with_target(&refine_path, refine_target)
                    && *proc_w > 0
                    && *proc_h > 0
                {
                    let scale_x = decoded.width() as f32 / *proc_w as f32;
                    let scale_y = decoded.height() as f32 / *proc_h as f32;
                    engine.refine_small_face_embeddings(&decoded, scale_x, scale_y, faces);
                }
                stage_decode.fetch_add(timings.decode_ns, Ordering::Relaxed);
                stage_detect.fetch_add(timings.detect_ns, Ordering::Relaxed);
                stage_embed.fetch_add(timings.embed_ns, Ordering::Relaxed);
                let done = FaceTaskOutcome::Done {
                    file_id: task.file_id,
                    original_width: 0,
                    original_height: 0,
                    result,
                };
                if result_tx.send(done).is_err() {
                    break;
                }
            }
        }));
    }
    drop(result_tx);

    let start = Instant::now();
    for (index, sample) in samples.iter().enumerate() {
        let queued = queue.push(FaceTask {
            file_id: index as i64,
            original_width: i64::from(sample.original_width),
            original_height: i64::from(sample.original_height),
            source: super::FaceImageSource::Bytes(sample.bytes.clone()),
            original_path: sample
                .original_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        });
        if !queued {
            break;
        }
    }
    queue.close();

    let mut per_sample: Vec<Vec<FaceData>> = vec![Vec::new(); samples.len()];
    let mut faces = 0usize;
    let mut processed = 0usize;
    while let Ok(outcome) = result_rx.recv() {
        if let FaceTaskOutcome::Done {
            file_id, result, ..
        } = outcome
        {
            processed += 1;
            let found = result.map_or_default(|(faces, _)| faces);
            faces += found.len();
            if let Some(slot) = per_sample.get_mut(file_id as usize) {
                *slot = found;
            }
        }
    }
    for worker in workers {
        let _ = worker.join();
    }
    Ok(PhaseResult {
        seconds: start.elapsed().as_secs_f64(),
        faces,
        processed,
        per_sample,
        stages: StageTimings {
            decode_ns: stage_decode.load(Ordering::Relaxed),
            detect_ns: stage_detect.load(Ordering::Relaxed),
            embed_ns: stage_embed.load(Ordering::Relaxed),
        },
    })
}

fn bbox_iou(a: &super::FaceBox, b: &super::FaceBox) -> f32 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.width).min(b.x + b.width);
    let y2 = (a.y + a.height).min(b.y + b.height);
    let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let union = a.width * a.height + b.width * b.height - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na <= 0.0 || nb <= 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

/// Pairs faces between the baseline and a candidate run, then reports bbox IoU
/// and embedding cosine over the matched pairs (P3-2 hard gates).
fn equivalence(baseline: &[Vec<FaceData>], candidate: &[Vec<FaceData>]) -> Value {
    let mut matched = 0usize;
    let mut unmatched = 0usize;
    let mut iou_sum = 0.0f64;
    let mut iou_min = f64::INFINITY;
    let mut cos_sum = 0.0f64;
    let mut cos_min = f64::INFINITY;
    let mut count_diff = 0usize;

    for (left, right) in baseline.iter().zip(candidate.iter()) {
        count_diff += left.len().abs_diff(right.len());
        let mut used = vec![false; right.len()];
        for face in left {
            let mut best: Option<(usize, f32)> = None;
            for (index, other) in right.iter().enumerate() {
                if used[index] {
                    continue;
                }
                let iou = bbox_iou(&face.bbox, &other.bbox);
                if best.is_none_or(|(_, best_iou)| iou > best_iou) {
                    best = Some((index, iou));
                }
            }
            match best {
                Some((index, iou)) if iou >= 0.5 => {
                    used[index] = true;
                    matched += 1;
                    iou_sum += iou as f64;
                    iou_min = iou_min.min(iou as f64);
                    let cos = cosine(&face.embedding, &right[index].embedding) as f64;
                    cos_sum += cos;
                    cos_min = cos_min.min(cos);
                }
                _ => unmatched += 1,
            }
        }
    }

    let mean_or = |sum: f64, min: f64, n: usize| -> Value {
        if n == 0 {
            Value::Null
        } else {
            json!({
                "mean": (sum / n as f64 * 1e6).round() / 1e6,
                "min": (min * 1e6).round() / 1e6,
            })
        }
    };

    json!({
        "face_count_baseline": baseline.iter().map(std::vec::Vec::len).sum::<usize>(),
        "face_count_candidate": candidate.iter().map(std::vec::Vec::len).sum::<usize>(),
        "per_sample_count_diff": count_diff,
        "matched_faces": matched,
        "unmatched_faces": unmatched,
        "bbox_iou": mean_or(iou_sum, iou_min, matched),
        "embedding_cosine": mean_or(cos_sum, cos_min, matched),
        "bbox_iou_threshold": 0.98,
        "embedding_cosine_threshold": 0.99,
        "passes": count_diff == 0
            && unmatched == 0
            && matched > 0
            && iou_min >= 0.98
            && cos_min >= 0.99,
    })
}

fn model_input_shapes(model_dir: &Path, profile: Option<&str>) -> Value {
    let profile = crate::t_common::face_profile(profile);
    let detection = match profile {
        "ultra" if model_dir.join(crate::t_common::DETECTION_MODEL_ULTRA).exists() => {
            crate::t_common::DETECTION_MODEL_ULTRA
        }
        "ultra" | "accurate" => crate::t_common::DETECTION_MODEL_HQ,
        _ => crate::t_common::DETECTION_MODEL,
    };
    let mut shapes = serde_json::Map::new();
    for (label, file) in [
        ("detection", detection),
        ("embedding", crate::t_common::profile_embedding_model(profile)),
    ] {
        let path = model_dir.join(file);
        let shape = build_session(&path, 1, false, 0)
            .ok()
            .and_then(|(session, _)| {
                session.inputs.first().map(|input| match &input.input_type {
                    ort::value::ValueType::Tensor { shape, .. } => {
                        shape.iter().copied().collect::<Vec<i64>>()
                    }
                    _ => Vec::new(),
                })
            })
            .unwrap_or_default();
        shapes.insert(label.to_string(), json!(shape));
    }
    Value::Object(shapes)
}

/// Per-image stage cost plus its share of the measured processing time.
/// Values are CPU time on the measured path (pool stages are summed across
/// workers), so they show where the work goes even when wall time is parallel.
fn stage_json(stages: &StageTimings, samples: usize) -> Value {
    let samples = samples.max(1) as f64;
    let decode = stages.decode_ns as f64 / samples / 1_000_000.0;
    let detect = stages.detect_ns as f64 / samples / 1_000_000.0;
    let embed = stages.embed_ns as f64 / samples / 1_000_000.0;
    let total = decode + detect + embed;
    let share = |part: f64| {
        if total > 0.0 {
            (part / total * 1000.0).round() / 10.0
        } else {
            0.0
        }
    };
    json!({
        "per_image_ms": {
            "decode": (decode * 100.0).round() / 100.0,
            "detect": (detect * 100.0).round() / 100.0,
            "embed": (embed * 100.0).round() / 100.0,
        },
        "share_percent": {
            "decode": share(decode),
            "detect": share(detect),
            "embed": share(embed),
        },
    })
}

/// Run the benchmark and return the JSON report.
pub fn run(options: &BenchOptions) -> Result<Value, String> {
    let model_dir = resolve_model_dir(options.model_dir.as_deref())?;
    if !options.dir.exists() {
        return Err(format!("Sample directory does not exist: {}", options.dir.display()));
    }
    let paths = collect_samples(&options.dir, options.limit);
    if paths.is_empty() {
        return Err(format!(
            "No jpg/png samples found in {}",
            options.dir.display()
        ));
    }
    let samples = prepare_samples(&paths, options.refine);
    if samples.is_empty() {
        return Err("Sample decoding failed for every file".to_string());
    }
    let count = samples.len();
    let accel = super::FaceAccelMode::parse(Some(options.acceleration.as_str()));
    let profile = options.profile.as_deref();

    // Warm-up on the SAME provider the pool phase uses: the first ONNX
    // inference includes lazy graph init (and CUDA context/cuDNN init would
    // otherwise be charged to the serial phase).
    let warmup_ep = match accel {
        super::FaceAccelMode::Cpu => EpKind::Cpu,
        super::FaceAccelMode::Cuda => EpKind::Cuda,
        _ => EpKind::Cpu,
    };
    {
        let mut engine = FaceEngine::new();
        engine.load_models_from_dir_with_ep(&model_dir, 2, warmup_ep, 0, profile)?;
        for sample in samples.iter().take(3) {
            let _ = engine.process_image_from_bytes(&sample.bytes);
        }
    }

    let shapes = model_input_shapes(&model_dir, profile);
    let detection_batch_dynamic = shapes
        .get("detection")
        .and_then(|v| v.get(0))
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|dim| dim < 0);

    let serial = run_serial(&samples, &model_dir, 4, profile)?;
    let pool = run_pool(&samples, &model_dir, EpKind::Cpu, 0, profile, options.workers)?;

    let (gpu_probe, gpu_ep, gpu_device) = match accel {
        super::FaceAccelMode::Cpu => (None, None, None),
        super::FaceAccelMode::Cuda => {
            // CUDA needs no DirectML probe; the accelerator pack either loads
            // or the pool phase reports a descriptive load error.
            (None, Some(EpKind::Cuda), Some(0))
        }
        _ => {
            let probe = probe_directml(&model_dir, 3, !accel.requires_gpu());
            let device = probe.device;
            (Some(probe), Some(EpKind::DirectMl), device)
        }
    };
    let gpu = match (gpu_ep, gpu_device) {
        (Some(ep), Some(device)) => Some(run_pool(
            &samples,
            &model_dir,
            ep,
            device,
            profile,
            options.workers,
        )?),
        _ => None,
    };
    let effective = if gpu.is_some() {
        if gpu_ep == Some(EpKind::Cuda) { "cuda" } else { "directml" }
    } else {
        "cpu"
    };

    let peak_mb = peak_rss_mb();
    let pool_speedup = if pool.seconds > 0.0 {
        serial.seconds / pool.seconds
    } else {
        0.0
    };

    let report = json!({
        "tool": "lap bench",
        "generated_at": chrono::Utc::now().to_rfc3339(),
        "samples": count,
        "source": options.dir.display().to_string(),
        "hardware": {
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "logical_cores": std::thread::available_parallelism().map(std::num::NonZero::get).ok(),
            "available_memory_mb": super::available_memory_mb(),
            "peak_rss_mb": peak_mb,
        },
        "acceleration": {
            "requested": accel.as_str(),
            "effective": effective,
            "profile": profile.unwrap_or("fast"),
            "refine": options.refine,
            "device": gpu_device,
            "device_name": gpu_device.map(super::adapter_label),
            "adapters": super::list_dxgi_adapters(),
            "cpu_ms": gpu_probe.as_ref().map(|p| (p.cpu_ms * 100.0).round() / 100.0),
            "gpu_ms": gpu_probe.as_ref().and_then(|p| p.gpu_ms.map(|ms| (ms * 100.0).round() / 100.0)),
        },
        "models": {
            "dir": model_dir.display().to_string(),
            "input_shapes": shapes,
            "detection_batch_dynamic": detection_batch_dynamic,
            "batch_inference_available": detection_batch_dynamic,
        },
        "serial": {
            "seconds": (serial.seconds * 1000.0).round() / 1000.0,
            "ms_per_image": (serial.seconds * 1000.0 / count as f64 * 10.0).round() / 10.0,
            "faces": serial.faces,
            "processed": serial.processed,
            "stage": stage_json(&serial.stages, count),
        },
        "pool": {
            "seconds": (pool.seconds * 1000.0).round() / 1000.0,
            "ms_per_image": (pool.seconds * 1000.0 / count as f64 * 10.0).round() / 10.0,
            "faces": pool.faces,
            "processed": pool.processed,
            "workers": options.workers.unwrap_or_else(face_worker_count),
            "intra_threads": face_worker_intra_threads(options.workers.unwrap_or_else(face_worker_count)),
            "stage": stage_json(&pool.stages, count),
        },
        "gpu": gpu.as_ref().map(|g| json!({
            "seconds": (g.seconds * 1000.0).round() / 1000.0,
            "ms_per_image": (g.seconds * 1000.0 / count as f64 * 10.0).round() / 10.0,
            "faces": g.faces,
            "processed": g.processed,
            "workers": options
                .workers
                .unwrap_or_else(|| face_gpu_worker_count(crate::t_common::profile_is_high_quality(profile))),
            "stage": stage_json(&g.stages, count),
        })),
        "speedup": {
            "pool_vs_serial": (pool_speedup * 100.0).round() / 100.0,
            "gpu_vs_serial": gpu.as_ref().and_then(|g| {
                if g.seconds > 0.0 {
                    Some((serial.seconds / g.seconds * 100.0).round() / 100.0)
                } else {
                    None
                }
            }),
        },
        "equivalence": {
            "pool_vs_serial": equivalence(&serial.per_sample, &pool.per_sample),
            "gpu_vs_serial": gpu.as_ref().map(|g| equivalence(&serial.per_sample, &g.per_sample)),
        },
    });

    Ok(report)
}

/// Parse `lap bench ...` arguments. Returns None when the first argument is not
/// the `bench` sub-command.
pub fn parse_cli(args: &[String]) -> Option<Result<(BenchOptions, Option<PathBuf>), String>> {
    if args.get(1).map(std::string::String::as_str) != Some("bench") {
        return None;
    }
    Some(parse_bench_args(args))
}

fn parse_bench_args(args: &[String]) -> Result<(BenchOptions, Option<PathBuf>), String> {
    let mut options = BenchOptions::new(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut out: Option<PathBuf> = None;
    let mut dir_set = false;
    let mut index = 2;
    while index < args.len() {
        let arg = args[index].as_str();
        let mut next = |what: &str| -> Result<String, String> {
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("Missing value for {what}\n{USAGE}"))
        };
        match arg {
            "--dir" | "-d" => {
                options.dir = PathBuf::from(next("--dir")?);
                dir_set = true;
            }
            "--n" | "--limit" => {
                options.limit = next("--n")?
                    .parse()
                    .map_err(|_| format!("--n expects a number\n{USAGE}"))?;
            }
            "--accel" => options.acceleration = next("--accel")?,
            "--profile" => {
                let value = next("--profile")?;
                match value.as_str() {
                    "fast" => options.profile = None,
                    "accurate" => options.profile = Some("accurate".to_string()),
                    "ultra" => options.profile = Some("ultra".to_string()),
                    other => {
                        return Err(format!(
                            "--profile expects fast|accurate|ultra, got {other}\n{USAGE}"
                        ));
                    }
                }
            }
            "--refine" => options.refine = true,
            "--workers" | "-w" => {
                options.workers = Some(
                    next("--workers")?
                        .parse()
                        .map_err(|_| format!("--workers expects a number\n{USAGE}"))?,
                );
            }
            "--models" => options.model_dir = Some(PathBuf::from(next("--models")?)),
            "--out" | "-o" => out = Some(PathBuf::from(next("--out")?)),
            "--help" | "-h" => return Err(USAGE.to_string()),
            other => {
                return Err(format!("Unknown argument {other}\n{USAGE}"));
            }
        }
        index += 1;
    }
    if !dir_set {
        return Err(format!("--dir is required\n{USAGE}"));
    }
    if options.limit == 0 {
        return Err(format!("--n must be greater than 0\n{USAGE}"));
    }
    Ok((options, out))
}

/// Format the report for the CLI: pretty JSON on stdout.
pub fn to_json(report: &Value) -> String {
    serde_json::to_string_pretty(report).unwrap_or_else(|_| report.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real-sample benchmark; ignored so `cargo test` stays fast:
    ///
    ///   FACE_BENCH_DIR=D:/photos FACE_BENCH_N=300 \
    ///     cargo test bench_serial_vs_pool -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_serial_vs_pool() {
        let dir = std::env::var("FACE_BENCH_DIR").unwrap_or_else(|_| "D:/2006".to_string());
        let limit = std::env::var("FACE_BENCH_N")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let mut options = BenchOptions::new(dir);
        options.limit = limit;
        options.acceleration =
            std::env::var("FACE_BENCH_ACCEL").unwrap_or_else(|_| "auto".to_string());
        let report = run(&options).expect("benchmark failed");
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
        let equivalence = &report["equivalence"]["pool_vs_serial"];
        assert_eq!(report["pool"]["processed"], report["samples"]);
        assert!(
            equivalence["face_count_baseline"] == equivalence["face_count_candidate"],
            "pool must detect the same faces as the serial baseline: {equivalence}"
        );
    }
}
#[cfg(all(test, windows))]
mod gpu_ep_probe {
    //! Diagnostic: does the DirectML EP actually execute on a GPU?
    //!
    //! Runs a GPU-friendly model (the CLIP vision encoder, 85 MB) on the CPU and
    //! on DirectML devices with a real batch, and prints the timings. Ignored so
    //! a plain `cargo test` stays fast:
    //!
    //!   cargo test --lib dml_vs_cpu_heavy_model -- --ignored --nocapture
    use ort::execution_providers::DirectMLExecutionProvider;
    use ort::session::Session;
    use ort::value::Value;
    use std::time::Instant;

    fn model_path() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("models")
            .join("vision_model.onnx")
    }

    fn build(path: &std::path::Path, gpu: Option<i32>) -> Session {
        let builder = Session::builder().expect("builder");
        let builder = match gpu {
            Some(id) => builder
                .with_execution_providers([DirectMLExecutionProvider::default()
                    .with_device_id(id)
                    .build()])
                .expect("register dml")
                .with_intra_threads(8)
                .expect("threads"),
            None => builder.with_intra_threads(8).expect("threads"),
        };
        builder.commit_from_file(path).expect("commit")
    }

    fn time_runs(session: &mut Session, shape: &[usize], runs: usize) -> Vec<f64> {
        let name = session.inputs[0].name.clone();
        let mut times = Vec::new();
        for _ in 0..runs {
            let data = vec![0.0f32; shape.iter().product::<usize>()];
            let input = Value::from_array((shape.to_vec(), data)).expect("input");
            let start = Instant::now();
            let outputs = session
                .run(ort::inputs![name.as_str() => input])
                .expect("run");
            let _ = outputs.len();
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times
    }

    #[test]
    #[ignore]
    fn dml_vs_cpu_heavy_model() {
        let path = model_path();
        assert!(path.exists(), "missing {}", path.display());

        let mut cpu = build(&path, None);
        let shape: Vec<i64> = match &cpu.inputs[0].input_type {
            ort::value::ValueType::Tensor { shape, .. } => shape.iter().copied().collect(),
            _ => panic!("input is not a tensor"),
        };
        let batch: usize = std::env::var("LAP_GPU_EP_PROBE_BATCH")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8);
        // The CLIP encoders in this project are exported NHWC: [N, H, W, 3].
        let mut filled: Vec<usize> = shape
            .iter()
            .map(|d| if *d < 0 { 0 } else { *d as usize })
            .collect();
        if filled.len() == 4 {
            filled = vec![batch, 3, 224, 224];
        } else if let Some(first) = filled.first_mut() {
            *first = batch;
        }
        println!("model {} input {:?} -> {:?}", path.display(), shape, filled);

        let cpu_times = time_runs(&mut cpu, &filled, 3);
        println!("cpu   : {cpu_times:?}");

        let devices: Vec<i32> = std::env::var("LAP_GPU_EP_PROBE_DEVICES")
            .ok().map_or_else(|| vec![0, 1], |v| v.split(',').filter_map(|s| s.trim().parse().ok()).collect());
        for device in devices {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut gpu = build(&path, Some(device));
                time_runs(&mut gpu, &filled, 3)
            })) {
                Ok(times) => println!("dml{device} : {times:?}"),
                Err(_) => println!("dml{device} : session failed"),
            }
        }
    }
}