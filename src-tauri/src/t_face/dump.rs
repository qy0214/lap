//! Labelled face-embedding dataset builder: `lap face-dump ...`.
//!
//! The clustering evaluation harness (`t_cluster::evaluate_embedding_dataset`)
//! needs a labelled embedding dataset. `face-eval` builds one, but it also
//! computes an O(probes^2) pair metric and a closed-set 1-NN pass, which does
//! not scale to the tens of thousands of faces a real library produces.
//!
//! This sub-command only extracts: it streams images, keeps the largest face
//! of each shot, and writes a compact binary dataset plus a JSON sidecar with
//! the metadata. Nothing in the photo library is written, moved or renamed.
//!
//! Labels are *group* labels, not identity labels: every immediate
//! sub-directory is one group (a shoot). Groups usually hold one dominant
//! person but may contain several, so "same group" is a conservative proxy
//! for "same person".

use super::FaceEngine;
use crate::t_ep::EpKind;
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const USAGE: &str = "Usage: lap face-dump --dir <root> --out <dataset.bin> [--folders 200] [--per-folder 40] [--depth 1] [--ep auto|cuda|cpu] [--workers 2] [--models <dir>]";

/// Magic + version of the binary dataset format.
const MAGIC: &[u8; 8] = b"LAPEMBD1";

#[derive(Debug, Clone)]
pub struct DumpOptions {
    pub dir: PathBuf,
    pub out: PathBuf,
    pub folders: usize,
    pub per_folder: usize,
    /// `None` = auto (CUDA when the accelerator pack is present, else CPU).
    pub ep: Option<EpKind>,
    pub workers: usize,
    pub model_dir: Option<PathBuf>,
    /// Directory level at which the group folders live (1 = immediate children).
    pub depth: usize,
    /// Model profile: "fast" (det_500m + MBF) or "accurate" (det_10g + R50).
    pub profile: Option<String>,
}

/// One extracted face.
#[derive(Debug, Clone)]
pub struct DumpFace {
    pub group: u32,
    pub file_index: u32,
    pub embedding: Vec<f32>,
    pub quality: f32,
    pub confidence: f32,
}

fn is_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "jfif"
    )
}

/// Group folders (sorted) with at least `per_folder` images, and the images
/// taken from each (sorted, first `per_folder`).
fn collect_groups(
    dir: &Path,
    folders: usize,
    per_folder: usize,
    depth: usize,
) -> Vec<(u32, Vec<PathBuf>)> {
    let mut subdirs: Vec<PathBuf> = if depth <= 1 {
        std::fs::read_dir(dir)
            .map_or_default(|it| {
                it.filter_map(std::result::Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
    } else {
        walkdir::WalkDir::new(dir)
            .min_depth(depth)
            .max_depth(depth)
            .into_iter()
            .filter_map(std::result::Result::ok)
            .filter(|e| e.file_type().is_dir())
            .map(|e| e.path().to_path_buf())
            .collect()
    };
    subdirs.sort();
    let mut out = Vec::new();
    for sub in subdirs {
        if out.len() >= folders {
            break;
        }
        let mut files: Vec<PathBuf> = walkdir::WalkDir::new(&sub)
            .max_depth(3)
            .into_iter()
            .filter_map(std::result::Result::ok)
            .filter(|e| e.file_type().is_file() && is_image(e.path()))
            .map(walkdir::DirEntry::into_path)
            .collect();
        if files.len() < per_folder {
            continue;
        }
        files.sort();
        files.truncate(per_folder);
        // The group id is the position in the list; it only stops fitting
        // after four billion folders, which cannot happen.
        out.push((u32::try_from(out.len()).unwrap_or(u32::MAX), files));
    }
    out
}

/// Load the models for one worker. Falls back to the CPU provider when the
/// requested one is unavailable, so a machine without the accelerator pack
/// still produces a dataset.
fn load_engine(
    model_dir: &Path,
    ep: Option<EpKind>,
    intra_threads: usize,
    profile: Option<&str>,
) -> Result<(FaceEngine, EpKind), String> {
    let mut engine = FaceEngine::new();
    let requested = ep.unwrap_or(EpKind::Cpu);
    if requested != EpKind::Cpu
        && engine
            .load_models_from_dir_with_ep(model_dir, intra_threads, requested, 0, profile)
            .is_ok()
    {
        return Ok((engine, requested));
    }
    let mut cpu = FaceEngine::new();
    cpu.load_models_from_dir_with_ep(model_dir, intra_threads, EpKind::Cpu, 0, profile)?;
    Ok((cpu, EpKind::Cpu))
}

/// Write the binary dataset: magic, count, dim, embeddings, groups, file ids,
/// quality and detection confidence.
pub(crate) fn write_dataset(out: &Path, faces: &[DumpFace]) -> Result<(), String> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create output dir: {e}"))?;
    }
    let file = std::fs::File::create(out).map_err(|e| format!("create output: {e}"))?;
    let mut writer = std::io::BufWriter::new(file);
    writer.write_all(MAGIC).map_err(|e| format!("write magic: {e}"))?;
    let count =
        u32::try_from(faces.len()).map_err(|_| "too many faces for the dataset format".to_string())?;
    let dim = faces.first().map_or(0usize, |f| f.embedding.len());
    let dim =
        u32::try_from(dim).map_err(|_| "embedding dimension does not fit the format".to_string())?;
    writer
        .write_all(&count.to_le_bytes())
        .map_err(|e| format!("write count: {e}"))?;
    writer
        .write_all(&dim.to_le_bytes())
        .map_err(|e| format!("write dim: {e}"))?;
    let mut embeddings = Vec::with_capacity(faces.len() * dim as usize);
    for face in faces {
        embeddings.extend_from_slice(&face.embedding);
    }
    writer
        .write_all(bytemuck_cast(&embeddings))
        .map_err(|e| format!("write embeddings: {e}"))?;
    let groups: Vec<u32> = faces.iter().map(|f| f.group).collect();
    writer
        .write_all(bytemuck_cast(&groups))
        .map_err(|e| format!("write groups: {e}"))?;
    let file_ids: Vec<u32> = faces.iter().map(|f| f.file_index).collect();
    writer
        .write_all(bytemuck_cast(&file_ids))
        .map_err(|e| format!("write file ids: {e}"))?;
    let quality: Vec<f32> = faces.iter().map(|f| f.quality).collect();
    writer
        .write_all(bytemuck_cast(&quality))
        .map_err(|e| format!("write quality: {e}"))?;
    let confidence: Vec<f32> = faces.iter().map(|f| f.confidence).collect();
    writer
        .write_all(bytemuck_cast(&confidence))
        .map_err(|e| format!("write confidence: {e}"))?;
    writer.flush().map_err(|e| format!("flush: {e}"))?;
    Ok(())
}

/// Reinterpret a typed slice as bytes without pulling in a dependency.
fn bytemuck_cast<T: Copy>(values: &[T]) -> &[u8] {
    // SAFETY: every bit pattern of T is valid for u8 and the byte order is
    // the platform's native little-endian order on the supported targets.
    unsafe { std::slice::from_raw_parts(values.as_ptr() as *const u8, std::mem::size_of_val(values)) }
}

/// Run the extraction.
pub fn run(options: &DumpOptions) -> Result<serde_json::Value, String> {
    let groups = collect_groups(
        &options.dir,
        options.folders,
        options.per_folder,
        options.depth,
    );
    if groups.is_empty() {
        return Err(format!(
            "no group folder under {} has {} images",
            options.dir.display(),
            options.per_folder
        ));
    }
    let model_dir = match &options.model_dir {
        Some(dir) => super::bench::resolve_model_dir(Some(dir))?,
        None => super::bench::resolve_model_dir(None)?,
    };

    let total_images: usize = groups.iter().map(|(_, files)| files.len()).sum();
    let started = std::time::Instant::now();
    let next = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let cancelled = Arc::new(AtomicBool::new(false));
    let results: Arc<Mutex<Vec<DumpFace>>> = Arc::new(Mutex::new(Vec::new()));
    let ep_used: Arc<Mutex<Vec<EpKind>>> = Arc::new(Mutex::new(Vec::new()));

    let workers = options.workers.max(1);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let next = Arc::clone(&next);
            let done = Arc::clone(&done);
            let cancelled = Arc::clone(&cancelled);
            let results = Arc::clone(&results);
            let ep_used = Arc::clone(&ep_used);
            let groups = &groups;
            let model_dir = &model_dir;
            let options = &options;
            let profile = options.profile.as_deref();
            scope.spawn(move || {
                let (mut engine, ep) = match load_engine(model_dir, options.ep, 2, profile) {
                    Ok(pair) => pair,
                    Err(_) => return,
                };
                ep_used.lock().map(|mut v| v.push(ep)).ok();
                loop {
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let mut file_index = 0usize;
                    let mut group = 0u32;
                    let mut path = PathBuf::new();
                    for (group_id, files) in groups {
                        if index < file_index + files.len() {
                            group = *group_id;
                            path = files[index - file_index].clone();
                            break;
                        }
                        file_index += files.len();
                    }
                    if path.as_os_str().is_empty() {
                        break;
                    }
                    let path_str = path.to_string_lossy().to_string();
                    if let Ok((faces, _)) = engine.process_image(&path_str) {
                        if let Some(face) = faces
                            .iter()
                            .max_by(|a, b| {
                                (a.bbox.width * a.bbox.height)
                                    .partial_cmp(&(b.bbox.width * b.bbox.height))
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            })
                        {
                            if let Ok(mut v) = results.lock() {
                                v.push(DumpFace {
                                    group,
                                    file_index: u32::try_from(index).unwrap_or(u32::MAX),
                                    embedding: face.embedding.clone(),
                                    quality: face.quality,
                                    confidence: face.bbox.confidence,
                                });
                            }
                        }
                    }
                    let processed = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if processed.is_multiple_of(200) {
                        eprintln!(
                            "face-dump: {processed}/{total_images} images, {:.1} img/s",
                            processed as f64 / started.elapsed().as_secs_f64().max(0.001)
                        );
                    }
                }
            });
        }
    });

    let mut faces = results.lock().map(|v| v.clone()).unwrap_or_default();
    faces.sort_by_key(|f| (f.group, f.file_index));
    let elapsed = started.elapsed().as_secs_f64();
    write_dataset(&options.out, &faces)?;

    let groups_covered = faces.iter().map(|f| f.group).collect::<std::collections::BTreeSet<_>>();
    let eps = ep_used.lock().map(|v| v.clone()).unwrap_or_default();
    let report = json!({
        "dataset": {
            "root": options.dir.to_string_lossy(),
            "groups": groups.len(),
            "groups_with_faces": groups_covered.len(),
            "images_scanned": total_images,
            "faces": faces.len(),
            "output": options.out.to_string_lossy(),
        },
        "runtime": {
            "elapsed_s": (elapsed * 1000.0).round() / 1000.0,
            "images_per_s": (total_images as f64 / elapsed.max(0.001) * 100.0).round() / 100.0,
            "workers": workers,
            "provider": eps.first().map_or("cpu", |e| e.as_str()),
        },
    });
    let sidecar = options.out.with_extension("json");
    if let Some(parent) = sidecar.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        &sidecar,
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    );
    Ok(report)
}

/// Parse `lap face-dump ...`. `None` when the sub-command does not match.
pub fn parse_cli(args: &[String]) -> Option<Result<(DumpOptions, Option<PathBuf>), String>> {
    if args.get(1).map(std::string::String::as_str) != Some("face-dump") {
        return None;
    }
    Some(parse_args(args))
}

fn parse_args(args: &[String]) -> Result<(DumpOptions, Option<PathBuf>), String> {
    let mut options = DumpOptions {
        dir: PathBuf::new(),
        out: PathBuf::new(),
        folders: 200,
        per_folder: 40,
        ep: None,
        workers: 2,
        model_dir: None,
        depth: 1,
        profile: None,
    };
    let mut out_meta: Option<PathBuf> = None;
    let mut dir_set = false;
    let mut out_set = false;
    let mut index = 2;
    while index < args.len() {
        let arg = args[index].as_str();
        let mut next = |flag: &str| -> Result<String, String> {
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("Missing value for {flag}\n{USAGE}"))
        };
        match arg {
            "--dir" | "-d" => {
                options.dir = PathBuf::from(next("--dir")?);
                dir_set = true;
            }
            "--out" | "-o" => {
                options.out = PathBuf::from(next("--out")?);
                out_set = true;
            }
            "--folders" => {
                options.folders = next("--folders")?
                    .parse()
                    .map_err(|_| format!("--folders expects a number\n{USAGE}"))?;
            }
            "--per-folder" | "--per" => {
                options.per_folder = next("--per-folder")?
                    .parse()
                    .map_err(|_| format!("--per-folder expects a number\n{USAGE}"))?;
            }
            "--workers" => {
                options.workers = next("--workers")?
                    .parse()
                    .map_err(|_| format!("--workers expects a number\n{USAGE}"))?;
            }
            "--ep" => {
                let value = next("--ep")?;
                options.ep = match value.as_str() {
                    "cuda" => Some(EpKind::Cuda),
                    "directml" | "dml" => Some(EpKind::DirectMl),
                    "cpu" => Some(EpKind::Cpu),
                    "auto" => None,
                    other => return Err(format!("Unknown provider {other}\n{USAGE}")),
                };
            }
            "--depth" => {
                options.depth = next("--depth")?
                    .parse::<usize>()
                    .map_err(|_| format!("--depth expects a number\n{USAGE}"))?
                    .max(1);
            }
            "--models" => options.model_dir = Some(PathBuf::from(next("--models")?)),
            "--profile" => {
                let value = next("--profile")?;
                if value != "fast" && value != "accurate" {
                    return Err(format!("--profile expects fast or accurate\n{USAGE}"));
                }
                options.profile = Some(value);
            }
            "--meta" => out_meta = Some(PathBuf::from(next("--meta")?)),
            other => return Err(format!("Unknown argument {other}\n{USAGE}")),
        }
        index += 1;
    }
    if !dir_set {
        return Err(format!("--dir is required\n{USAGE}"));
    }
    if !out_set {
        return Err(format!("--out is required\n{USAGE}"));
    }
    Ok((options, out_meta))
}

/// A dataset read back from disk.
#[derive(Debug, Clone)]
pub struct Dataset {
    pub count: usize,
    pub dim: usize,
    /// Row-major: the embedding of face i is embeddings[i * dim..(i + 1) * dim].
    pub embeddings: Vec<f32>,
    pub groups: Vec<u32>,
    pub file_ids: Vec<u32>,
    pub quality: Vec<f32>,
    pub confidence: Vec<f32>,
}

fn read_f32s(bytes: &[u8], offset: usize, count: usize) -> Vec<f32> {
    bytes[offset..offset + count * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

fn read_u32s(bytes: &[u8], offset: usize, count: usize) -> Vec<u32> {
    bytes[offset..offset + count * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect()
}

/// Read a dataset written by `lap face-dump`.
pub fn read_dataset(path: &Path) -> Result<Dataset, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read dataset: {e}"))?;
    if bytes.len() < 16 || &bytes[0..8] != MAGIC {
        return Err(format!("{} is not a lap face dataset", path.display()));
    }
    let count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let dim = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    let vectors = count.saturating_mul(dim);
    let expected = 16 + vectors * 4 + count * 4 * 4;
    if bytes.len() < expected {
        return Err(format!(
            "dataset is truncated: {} bytes, expected {expected}",
            bytes.len()
        ));
    }
    let mut offset = 16;
    let embeddings = read_f32s(&bytes, offset, vectors);
    offset += vectors * 4;
    let groups = read_u32s(&bytes, offset, count);
    offset += count * 4;
    let file_ids = read_u32s(&bytes, offset, count);
    offset += count * 4;
    let quality = read_f32s(&bytes, offset, count);
    offset += count * 4;
    let confidence = read_f32s(&bytes, offset, count);
    Ok(Dataset {
        count,
        dim,
        embeddings,
        groups,
        file_ids,
        quality,
        confidence,
    })
}

#[cfg(test)]
mod tests {
    use super::{read_dataset, write_dataset, DumpFace};

    /// The binary format is the contract between the dataset builder and
    /// every tool that reads it, so it gets a round-trip test.
    #[test]
    fn the_dataset_round_trip_keeps_every_field() {
        let dir = std::env::temp_dir().join(format!("lap-dump-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("dataset.bin");
        let faces = vec![
            DumpFace {
                group: 0,
                file_index: 7,
                embedding: vec![0.5, -0.25],
                quality: 0.9,
                confidence: 0.8,
            },
            DumpFace {
                group: 1,
                file_index: 9,
                embedding: vec![1.0, 2.0],
                quality: 0.4,
                confidence: 0.7,
            },
        ];
        write_dataset(&path, &faces).expect("write dataset");
        let dataset = read_dataset(&path).expect("read dataset");
        assert_eq!(dataset.count, 2);
        assert_eq!(dataset.dim, 2);
        assert_eq!(dataset.embeddings, vec![0.5, -0.25, 1.0, 2.0]);
        assert_eq!(dataset.groups, vec![0, 1]);
        assert_eq!(dataset.file_ids, vec![7, 9]);
        assert_eq!(dataset.quality, vec![0.9, 0.4]);
        assert_eq!(dataset.confidence, vec![0.8, 0.7]);
        let _ = std::fs::remove_file(&path);
    }

    /// A file that is not a dataset must be rejected instead of misread.
    #[test]
    fn a_foreign_file_is_rejected() {
        let dir = std::env::temp_dir().join(format!("lap-dump-test-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("not-a-dataset.bin");
        std::fs::write(&path, b"not a dataset at all").expect("write file");
        assert!(read_dataset(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
