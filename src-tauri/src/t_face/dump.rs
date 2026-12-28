//! Face-embedding dataset builder: `lap face-dump ...`.
//!
//! The clustering evaluation harness (`t_cluster::evaluate_embedding_dataset`)
//! needs an embedding dataset with labels. `face-eval` builds one, but it also
//! computes an O(probes^2) pair metric and a closed-set 1-NN pass, which does
//! not scale to the tens of thousands of faces a real library produces.
//!
//! ⚠️ **Label provenance**: the labels this tool writes are **proxy** labels
//! (folder names, or the shoot/identity levels of `--identity-map`), not human
//! annotations. Scores computed on such a dataset are **relative comparisons**,
//! **not accuracy**, and must not be used as a baseline or for tuning; the only
//! valid accuracy source is a manually annotated evaluation set.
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

pub const USAGE: &str = "Usage: lap face-dump --dir <root> --out <dataset.bin> [--folders 200] [--per-folder 40] [--depth 1] [--full] [--sample 2000] [--seed 1] [--identity-map <file>] [--ep auto|cuda|cpu] [--workers 2] [--models <dir>]";

/// Magic + version of the binary dataset format.
const MAGIC: &[u8; 8] = b"LAPEMBD1";
/// Version 2 adds a second label axis (identity groups) next to the shoot
/// groups. Version 1 datasets stay readable: they simply have no identities.
const MAGIC_V2: &[u8; 8] = b"LAPEMBD2";
/// Version 3 adds the capture timestamp per face (EXIF DateTimeOriginal, 0
/// when missing) so the temporal-neighbourhood prior can be evaluated offline.
const MAGIC_V3: &[u8; 8] = b"LAPEMBD3";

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
    /// Model profile: "fast" (det_500m + MBF), "accurate" (det_10g + R50),
    /// or "ultra" (SCRFD-10GF + R100/glintr100).
    pub profile: Option<String>,
    /// Full-library mode: every image under the root is processed and the
    /// group label is the ancestor directory at `depth` level (the file's own
    /// parent when the file is shallower than that). The sampling limits
    /// (`folders`, `per_folder`) do not apply.
    pub full: bool,
    /// Take at most this many images, picked at random from the whole
    /// library. 0 means "every image". The sample is reproducible: the same
    /// seed always picks the same images.
    pub sample: usize,
    /// Seed of the random sample.
    pub seed: u64,
    /// Per-top-level-folder identity level: "<top-level folder> <level>".
    /// The identity of an image is its ancestor directory at that level. A
    /// top-level folder that is not listed uses level 1.
    pub identity_map: Option<PathBuf>,
}

/// One extracted face.
#[derive(Debug, Clone)]
pub struct DumpFace {
    pub group: u32,
    /// Identity group of the face (the ancestor folder at the identity level).
    pub identity: u32,
    pub file_index: u32,
    pub embedding: Vec<f32>,
    pub quality: f32,
    pub confidence: f32,
    /// Capture time (EXIF DateTimeOriginal, epoch seconds; 0 = unknown).
    pub taken_date: i64,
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

/// Capture time from the EXIF DateTimeOriginal tag, in epoch seconds.
/// 0 when the file has no usable tag — the temporal prior treats 0 as
/// "unknown" and stays neutral, so a missing timestamp never fabricates
/// an edge.
fn read_taken_epoch(path: &Path) -> i64 {
    let Ok(file) = std::fs::File::open(path) else {
        return 0;
    };
    let Ok(exif) = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file))
    else {
        return 0;
    };
    let Some(field) = exif.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY) else {
        return 0;
    };
    let exif::Value::Ascii(raw) = &field.value else {
        return 0;
    };
    let Some(bytes) = raw.first() else {
        return 0;
    };
    let text = String::from_utf8_lossy(bytes);
    chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y:%m:%d %H:%M:%S")
        .map(|dt| dt.and_utc().timestamp())
        .unwrap_or(0)
}

/// One image planned for extraction, with both label axes.
struct PlannedImage {
    path: PathBuf,
    /// Shoot group (the ancestor directory at the requested depth).
    group: u32,
    /// Identity group (the ancestor directory at the level the identity map
    /// assigns to the image's top-level folder).
    identity: u32,
}

/// Read the per-top-level-folder identity levels from an identity map file
/// ("<top-level folder> <level>" per line, `#` starts a comment). A folder
/// that is not listed uses level 1.
fn read_identity_levels(path: Option<&Path>) -> Result<std::collections::HashMap<String, usize>, String> {
    let Some(path) = path else {
        return Ok(std::collections::HashMap::new());
    };
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("read identity map {}: {e}", path.display()))?;
    let mut levels = std::collections::HashMap::new();
    // The line each folder was first seen on: a repeated folder is a mistake
    // and must not silently overwrite the first entry.
    let mut first_seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // An inline comment starts at a '#' that follows whitespace: a folder
        // name may contain a '#' ("C#"), so only a whitespace-delimited one
        // starts a comment. Any whitespace counts, not only a space.
        let mut comment_at: Option<usize> = None;
        let mut previous: Option<char> = None;
        for (index, character) in line.char_indices() {
            if character == '#' && previous.is_some_and(|before| before.is_whitespace()) {
                comment_at = Some(index);
                break;
            }
            previous = Some(character);
        }
        let line = match comment_at {
            Some(position) => line[..position].trim_end(),
            None => line,
        };
        // The level is the last token; the folder name may contain spaces.
        let Some((folder, level)) = line.rsplit_once(char::is_whitespace) else {
            return Err(format!("identity map line {} has no level", index + 1));
        };
        let folder = folder.trim();
        if folder.is_empty() {
            return Err(format!(
                "identity map line {} has no folder name",
                index + 1
            ));
        }
        let level = level
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("identity map line {} has no level", index + 1))?;
        if level == 0 {
            return Err(format!(
                "identity map line {} has level 0, which would mean the library root",
                index + 1
            ));
        }
        // Folder names are matched case-insensitively: a map that says "Site"
        // must not silently fall back to level 1 for "site".
        let key = folder.to_lowercase();
        if let Some(first) = first_seen.insert(key.clone(), index + 1) {
            return Err(format!(
                "identity map line {} repeats the folder {:?} (already set on line {first})",
                index + 1,
                folder
            ));
        }
        levels.insert(key, level);
    }
    Ok(levels)
}

/// The path of an image relative to the root, split into components.
fn relative_components(root: &Path, path: &Path) -> Vec<String> {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect()
}

/// The ancestor directory key at `level` (1 = top-level folder). A file that
/// lives shallower than that level belongs to its own parent directory, and a
/// file directly in the root belongs to the root itself.
fn ancestor_key(components: &[String], level: usize) -> String {
    let directories = &components[..components.len().saturating_sub(1)];
    let take = level.max(1).min(directories.len());
    directories[..take].join("/")
}

/// The identity key of an image: the ancestor directory at the level the
/// identity map assigns to the image's top-level folder.
fn identity_key_for(
    components: &[String],
    identity_levels: &std::collections::HashMap<String, usize>,
) -> String {
    let top = components.first().cloned().unwrap_or_default();
    let level = identity_levels
        .get(&top.to_lowercase())
        .copied()
        .unwrap_or(1);
    ancestor_key(components, level)
}

/// Plan every image to process, with both label axes.
///
/// Sampling mode keeps the historical behaviour: the directories at exactly
/// `depth` level, each contributing up to `per_folder` images, skipping the
/// ones with fewer images than that. Full mode walks the whole library and
/// labels every image by the ancestor directory at `depth` level, so a big
/// library is measured end to end instead of through a sample.
fn plan_images(
    options: &DumpOptions,
    identity_levels: &std::collections::HashMap<String, usize>,
) -> Vec<PlannedImage> {
    let mut keyed: Vec<(PathBuf, String, String)> = Vec::new();
    if options.full || options.sample > 0 {
        let mut images: Vec<PathBuf> = walkdir::WalkDir::new(&options.dir)
            .into_iter()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_type().is_file() && is_image(entry.path()))
            .map(walkdir::DirEntry::into_path)
            .collect();
        images.sort();
        if options.sample > 0 && images.len() > options.sample {
            // A random sample of the whole library: the same seed always picks
            // the same images, so a run can be reproduced.
            use rand::seq::SliceRandom;
            use rand::SeedableRng;
            let mut rng = rand::rngs::StdRng::seed_from_u64(options.seed);
            images.shuffle(&mut rng);
            images.truncate(options.sample);
            images.sort();
        }
        for path in images {
            let components = relative_components(&options.dir, &path);
            let group_key = ancestor_key(&components, options.depth);
            let identity_key = identity_key_for(&components, identity_levels);
            keyed.push((path, group_key, identity_key));
        }
    } else {
        let groups = collect_groups(
            &options.dir,
            options.folders,
            options.per_folder,
            options.depth,
        );
        for (group, files) in groups {
            for path in files {
                let components = relative_components(&options.dir, &path);
                let group_key = format!("g{group}");
                let identity_key = identity_key_for(&components, identity_levels);
                keyed.push((path, group_key, identity_key));
            }
        }
    }

    let mut group_ids: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut identity_ids: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    keyed
        .into_iter()
        .map(|(path, group_key, identity_key)| {
            let next_group = u32::try_from(group_ids.len()).unwrap_or(u32::MAX);
            let group = *group_ids.entry(group_key).or_insert(next_group);
            let next_identity = u32::try_from(identity_ids.len()).unwrap_or(u32::MAX);
            let identity = *identity_ids.entry(identity_key).or_insert(next_identity);
            PlannedImage {
                path,
                group,
                identity,
            }
        })
        .collect()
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

/// Write the binary dataset: magic, count, dim, embeddings, groups,
/// identities, file ids, quality, detection confidence and capture times.
pub(crate) fn write_dataset(out: &Path, faces: &[DumpFace]) -> Result<(), String> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create output dir: {e}"))?;
    }
    let file = std::fs::File::create(out).map_err(|e| format!("create output: {e}"))?;
    let mut writer = std::io::BufWriter::new(file);
    writer.write_all(MAGIC_V3).map_err(|e| format!("write magic: {e}"))?;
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
    let identities: Vec<u32> = faces.iter().map(|f| f.identity).collect();
    writer
        .write_all(bytemuck_cast(&identities))
        .map_err(|e| format!("write identities: {e}"))?;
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
    let taken_dates: Vec<i64> = faces.iter().map(|f| f.taken_date).collect();
    writer
        .write_all(bytemuck_cast(&taken_dates))
        .map_err(|e| format!("write taken dates: {e}"))?;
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
    let identity_levels = read_identity_levels(options.identity_map.as_deref())?;
    let planned = plan_images(options, &identity_levels);
    if planned.is_empty() {
        return Err(format!(
            "no image found under {}",
            options.dir.display()
        ));
    }
    let model_dir = match &options.model_dir {
        Some(dir) => super::bench::resolve_model_dir(Some(dir))?,
        None => super::bench::resolve_model_dir(None)?,
    };

    let total_images: usize = planned.len();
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
            let planned = &planned;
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
                    let Some(item) = planned.get(index) else {
                        break;
                    };
                    let path = item.path.clone();
                    let group = item.group;
                    let identity = item.identity;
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
                                    identity,
                                    file_index: u32::try_from(index).unwrap_or(u32::MAX),
                                    embedding: face.embedding.clone(),
                                    quality: face.quality,
                                    confidence: face.bbox.confidence,
                                    taken_date: read_taken_epoch(&path),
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
    let identities_covered = faces
        .iter()
        .map(|f| f.identity)
        .collect::<std::collections::BTreeSet<_>>();
    let eps = ep_used.lock().map(|v| v.clone()).unwrap_or_default();
    let report = json!({
        "dataset": {
            "root": options.dir.to_string_lossy(),
            "groups": groups_covered.len(),
            "groups_with_faces": groups_covered.len(),
            "identities": identities_covered.len(),
            "identities_with_faces": identities_covered.len(),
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
        full: false,
        sample: 0,
        seed: 0,
        identity_map: None,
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
            "--full" => options.full = true,
            "--identity-map" => options.identity_map = Some(PathBuf::from(next("--identity-map")?)),
            "--sample" => {
                let value = next("--sample")?;
                options.sample = value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("--sample expects a number, got {value}"))?;
            }
            "--seed" => {
                let value = next("--seed")?;
                options.seed = value
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| format!("--seed expects a number, got {value}"))?;
            }
            "--profile" => {
                let value = next("--profile")?;
                if value != "fast" && value != "accurate" && value != "ultra" {
                    return Err(format!("--profile expects fast, accurate or ultra\n{USAGE}"));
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
    /// Identity labels. A version 1 dataset has no separate identity axis, so
    /// the shoot groups are repeated here.
    pub identities: Vec<u32>,
    pub file_ids: Vec<u32>,
    pub quality: Vec<f32>,
    pub confidence: Vec<f32>,
    /// Capture times (epoch seconds, 0 = unknown). Zeros for v1/v2 datasets.
    /// Read by the offline A/B harness; not used by the production pipeline.
    #[allow(dead_code)]
    pub taken_dates: Vec<i64>,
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
fn read_i64s(bytes: &[u8], offset: usize, count: usize) -> Vec<i64> {
    (0..count)
        .map(|index| {
            let at = offset + index * 8;
            i64::from_le_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
                bytes[at + 4],
                bytes[at + 5],
                bytes[at + 6],
                bytes[at + 7],
            ])
        })
        .collect()
}


/// Read a dataset written by `lap face-dump`.
pub fn read_dataset(path: &Path) -> Result<Dataset, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read dataset: {e}"))?;
    if bytes.len() < 16 {
        return Err(format!("{} is not a lap face dataset", path.display()));
    }
    // Version 1 stored the shoot groups only; version 2 adds the identity
    // axis. Both are readable so datasets built by an older build stay usable.
    // Version 1 stored the shoot groups only; version 2 adds the identity
    // axis; version 3 adds capture timestamps. Older datasets stay readable:
    // they simply have no timestamps, so the temporal prior stays inert.
    let version = if &bytes[0..8] == MAGIC_V3 {
        3
    } else if &bytes[0..8] == MAGIC_V2 {
        2
    } else if &bytes[0..8] == MAGIC {
        1
    } else {
        return Err(format!("{} is not a lap face dataset", path.display()));
    };
    let count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let dim = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    let label_blocks = if version == 1 { 4 } else { 5 };
    // Checked arithmetic: a corrupt header must not overflow into a panic.
    let vectors = count
        .checked_mul(dim)
        .ok_or_else(|| "dataset dimensions overflow the addressable size".to_string())?;
    let label_bytes = count
        .checked_mul(4)
        .and_then(|block| block.checked_mul(label_blocks))
        .ok_or_else(|| "dataset label size overflows".to_string())?;
    let expected = 16usize
        .checked_add(
            vectors
                .checked_mul(4)
                .ok_or_else(|| "dataset dimensions overflow the addressable size".to_string())?,
        )
        .and_then(|value| value.checked_add(label_bytes))
        .and_then(|value| {
            if version >= 3 {
                value.checked_add(count.saturating_mul(8))
            } else {
                Some(value)
            }
        })
        .ok_or_else(|| "dataset size overflows".to_string())?;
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
    let identities = if version >= 2 {
        let identities = read_u32s(&bytes, offset, count);
        offset += count * 4;
        identities
    } else {
        groups.clone()
    };
    let file_ids = read_u32s(&bytes, offset, count);
    offset += count * 4;
    let quality = read_f32s(&bytes, offset, count);
    offset += count * 4;
    let confidence = read_f32s(&bytes, offset, count);
    offset += count * 4;
    let taken_dates = if version >= 3 {
        read_i64s(&bytes, offset, count)
    } else {
        vec![0i64; count]
    };
    Ok(Dataset {
        count,
        dim,
        embeddings,
        groups,
        identities,
        file_ids,
        quality,
        confidence,
        taken_dates,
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
                identity: 0,
                file_index: 7,
                embedding: vec![0.5, -0.25],
                quality: 0.9,
                confidence: 0.8,
                taken_date: 1_700_000_000,
            },
            DumpFace {
                group: 1,
                identity: 1,
                file_index: 9,
                embedding: vec![1.0, 2.0],
                quality: 0.4,
                confidence: 0.7,
                taken_date: 0,
            },
        ];
        write_dataset(&path, &faces).expect("write dataset");
        let dataset = read_dataset(&path).expect("read dataset");
        assert_eq!(dataset.count, 2);
        assert_eq!(dataset.dim, 2);
        assert_eq!(dataset.embeddings, vec![0.5, -0.25, 1.0, 2.0]);
        assert_eq!(dataset.groups, vec![0, 1]);
        assert_eq!(dataset.identities, vec![0, 1]);
        assert_eq!(dataset.file_ids, vec![7, 9]);
        assert_eq!(dataset.quality, vec![0.9, 0.4]);
        assert_eq!(dataset.confidence, vec![0.8, 0.7]);
        assert_eq!(dataset.taken_dates, vec![1_700_000_000, 0]);
        let _ = std::fs::remove_file(&path);
    }

    /// The full-library planner must label every image on both axes: the
    /// shoot group from the requested depth and the identity from the level
    /// the identity map assigns to the image's top-level folder.
    #[test]
    fn full_mode_labels_every_image_with_both_axes() {
        use super::{ancestor_key, plan_images, read_identity_levels, DumpOptions};
        let root = std::env::temp_dir().join(format!("lap-dump-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for relative in ["site/performer/a.jpg", "site/performer/b.jpg", "solo/c.jpg"] {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(&path, b"x").expect("write");
        }
        let map = root.join("identity.txt");
        std::fs::write(&map, b"site 2\nsolo 1\n").expect("write map");
        let levels = read_identity_levels(Some(&map)).expect("map");
        let options = DumpOptions {
            dir: root.clone(),
            out: root.join("out.bin"),
            folders: 0,
            per_folder: 0,
            depth: 2,
            ep: None,
            workers: 1,
            model_dir: None,
            profile: None,
            full: true,
            sample: 0,
            seed: 0,
            identity_map: Some(map),
        };
        let planned = plan_images(&options, &levels);
        assert_eq!(planned.len(), 3, "every image is planned");
        // "site" is a container of performers, so the identity is the
        // performer directory; "solo" is a performer itself.
        let identity_of = |name: &str| {
            planned
                .iter()
                .find(|item| item.path.ends_with(name))
                .map(|item| item.identity)
                .expect("planned image")
        };
        assert_eq!(identity_of("a.jpg"), identity_of("b.jpg"));
        assert_ne!(identity_of("a.jpg"), identity_of("c.jpg"));
        // The shoot group follows the requested depth instead.
        assert_eq!(
            ancestor_key(
                &[
                    "site".to_string(),
                    "performer".to_string(),
                    "a.jpg".to_string()
                ],
                2
            ),
            "site/performer"
        );
        // A file that lives shallower than the level belongs to its own
        // parent directory.
        assert_eq!(
            ancestor_key(&["solo".to_string(), "c.jpg".to_string()], 2),
            "solo"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A random sample is reproducible: the same seed picks the same images.
    #[test]
    fn a_random_sample_is_reproducible() {
        use super::{plan_images, DumpOptions};
        let root = std::env::temp_dir().join(format!("lap-dump-sample-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for index in 0..20 {
            let path = root.join(format!("solo/{index}.jpg"));
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(&path, b"x").expect("write");
        }
        let options = |sample: usize, seed: u64| DumpOptions {
            dir: root.clone(),
            out: root.join("out.bin"),
            folders: 0,
            per_folder: 0,
            depth: 1,
            ep: None,
            workers: 1,
            model_dir: None,
            profile: None,
            full: false,
            sample,
            seed,
            identity_map: None,
        };
        let names = |planned: Vec<super::PlannedImage>| {
            planned
                .iter()
                .map(|item| {
                    item.path
                        .file_name()
                        .expect("name")
                        .to_string_lossy()
                        .to_string()
                })
                .collect::<Vec<String>>()
        };
        let empty = std::collections::HashMap::new();
        let first = names(plan_images(&options(5, 7), &empty));
        assert_eq!(first.len(), 5, "the sample has the requested size");
        // The same seed picks the same images.
        assert_eq!(first, names(plan_images(&options(5, 7), &empty)));
        // Another seed picks another sample.
        assert_ne!(first, names(plan_images(&options(5, 8), &empty)));
        // A sample larger than the library keeps every image.
        assert_eq!(
            names(plan_images(&options(50, 3), &empty)).len(),
            20
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The identity map must accept folder names with spaces and match them
    /// case-insensitively.
    #[test]
    fn the_identity_map_parses_spaces_and_ignores_case() {
        use super::read_identity_levels;
        let dir = std::env::temp_dir().join(format!("lap-dump-map-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let map = dir.join("identity.txt");
        std::fs::write(&map, b"# comment\nSite Folder 2\nother 1\n").expect("write map");
        let levels = read_identity_levels(Some(&map)).expect("map");
        assert_eq!(levels.get("site folder"), Some(&2));
        assert_eq!(levels.get("other"), Some(&1));
        // A line without a level is an error, not a silent default.
        std::fs::write(&map, b"folder\n").expect("write map");
        assert!(read_identity_levels(Some(&map)).is_err());
        // Level 0 would mean the library root.
        std::fs::write(&map, b"folder 0\n").expect("write map");
        assert!(read_identity_levels(Some(&map)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The identity map must not silently accept a repeated folder and must
    /// read an inline comment.
    #[test]
    fn the_identity_map_rejects_duplicates_and_reads_inline_comments() {
        use super::read_identity_levels;
        let dir = std::env::temp_dir().join(format!("lap-dump-map2-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let map = dir.join("identity.txt");
        // An inline comment after the level is not part of it.
        std::fs::write(&map, b"Site 2 # a site container\nOther 1\n").expect("write map");
        let levels = read_identity_levels(Some(&map)).expect("map");
        assert_eq!(levels.get("site"), Some(&2));
        assert_eq!(levels.get("other"), Some(&1));
        // Any whitespace separates the comment, not only a space.
        std::fs::write(&map, b"Site 2\t# a site container\nOther 1\n").expect("write map");
        let levels = read_identity_levels(Some(&map)).expect("map");
        assert_eq!(levels.get("site"), Some(&2));
        assert_eq!(levels.get("other"), Some(&1));
        // A folder name may contain a '#'.
        std::fs::write(&map, b"C# 2\n").expect("write map");
        let levels = read_identity_levels(Some(&map)).expect("map");
        assert_eq!(levels.get("c#"), Some(&2));
        // A repeated folder is an error, not a silent overwrite.
        std::fs::write(&map, b"Site 2\nsite 3\n").expect("write map");
        assert!(read_identity_levels(Some(&map)).is_err());
        // The same folder twice is a mistake too: the map is edited by hand.
        std::fs::write(&map, b"Site 2\nSite 2\n").expect("write map");
        assert!(read_identity_levels(Some(&map)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A corrupt header must not overflow into a panic.
    #[test]
    fn a_dataset_with_an_impossible_header_is_rejected() {
        let dir = std::env::temp_dir().join(format!("lap-dump-overflow-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("broken.bin");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"LAPEMBD2");
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(&path, &bytes).expect("write");
        assert!(read_dataset(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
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
