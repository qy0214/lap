//! Identity separability evaluation: `lap face-eval --dir <root> ...`
//!
//! **Caveat (methodology)**: the "labels" used here are the *folder names* of
//! a photo library — a **proxy** label, not a human annotation (a shoot may
//! contain several people, one person may appear in several folders, and there
//! are group photos). The metrics below therefore only support **relative
//! comparisons between two configurations on the same sample**; they are
//! **not** accuracy numbers, **not** a baseline, and must not be used to tune
//! thresholds or parameters. The only valid accuracy source is a manually
//! annotated evaluation set, which does not exist yet.
//!//!
//! A speed benchmark cannot tell whether a pipeline change helped *accuracy*.
//! This sub-command builds a probe set from a photo library whose immediate
//! sub-directories are used as proxy identities, then reports the separability
//! metrics used to compare two pipeline configurations on that sample:
//!
//! * cosine distribution for genuine (same folder) and impostor (different
//!   folder) pairs, plus the gap between them;
//! * TAR at a fixed FAR (1e-3 / 1e-2), i.e. how much recall is available at a
//!   false-accept rate small enough for an archive-wide cluster;
//! * the best balanced threshold and its accuracy;
//! * closed-set 1-NN identification accuracy (nearest neighbour must share the
//!   folder), which tracks how well clustering will behave;
//! * face-count statistics, so a detector regression cannot hide.
//!
//! Everything is read-only and deterministic (sorted folders, first N files),
//! so two runs differing only by pipeline flags are directly comparable:
//!
//! ```text
//! lap face-eval --dir D:\faces --folders 40 --per-folder 5 --out new.json
//! $env:LAP_FACE_LEGACY_ALIGN=1; lap face-eval ... --out legacy.json
//! ```

use super::FaceEngine;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const USAGE: &str = "Usage: lap face-eval --dir <root> [--folders 40] [--per-folder 5] [--profile fast|accurate|ultra] [--models <dir>] [--out report.json]";

#[derive(Debug, Clone)]
pub struct EvalOptions {
    pub dir: PathBuf,
    pub folders: usize,
    pub per_folder: usize,
    pub model_dir: Option<PathBuf>,
    /// Model profile: None/"fast" = buffalo_s, "accurate" = buffalo_l,
    /// "ultra" = antelopev2 (R100).
    pub profile: Option<String>,
    /// When set, the aligned 112x112 crops are written here so an offline
    /// embedding model A/B can run on byte-identical inputs.
    pub dump_crops: Option<PathBuf>,
    /// Minimum detector confidence for a probe to enter the metric set. Bumping
    /// this strips label noise from hard/ambiguous shots when comparing models.
    pub min_conf: f32,
}

impl EvalOptions {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            folders: 40,
            per_folder: 5,
            model_dir: None,
            profile: None,
            dump_crops: None,
            min_conf: 0.0,
        }
    }
}

/// One probe: the folder index is a **proxy** identity (the folder name),
/// not a human annotation.
struct Probe {
    folder: usize,
    embedding: Vec<f32>,
}

fn is_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "jpg" | "jpeg" | "png" | "webp"
    )
}

/// Pick identity folders (sorted, at least `per_folder` images) and take the
/// first `per_folder` files from each. The folder name is a **proxy** identity,
/// not a human annotation.
fn collect_labelled(dir: &Path, folders: usize, per_folder: usize) -> Vec<(usize, Vec<PathBuf>)> {
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_or_default(|it| {
            it.filter_map(std::result::Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        });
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
        out.push((out.len(), files));
    }
    out
}

/// Write the aligned 112x112 crop used for the embedding, so a model A/B can
/// run offline on identical pixels.
fn dump_crop(
    dir: &Path,
    image_path: &str,
    face: &super::FaceData,
    folder: usize,
    index: usize,
) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let img = match super::load_for_face_analysis(image_path) {
        Ok(img) => img,
        Err(_) => return false,
    };
    match super::align_face_to_template(&img, &face.bbox) {
        Some(crop) => crop
            .save(dir.join(format!("{folder:03}_{index:04}.png")))
            .is_ok(),
        None => false,
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

fn stats(values: &mut [f32]) -> Value {
    if values.is_empty() {
        return json!({ "count": 0 });
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = values.len();
    let mean = values.iter().sum::<f32>() / n as f32;
    let var = values.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n as f32;
    let pct = |p: f32| values[((n as f32 - 1.0) * p).round() as usize];
    json!({
        "count": n,
        "mean": (mean * 10000.0).round() / 10000.0,
        "std": ((var.sqrt()) * 10000.0).round() / 10000.0,
        "min": (values[0] * 10000.0).round() / 10000.0,
        "p01": (pct(0.01) * 10000.0).round() / 10000.0,
        "p50": (pct(0.5) * 10000.0).round() / 10000.0,
        "p99": (pct(0.99) * 10000.0).round() / 10000.0,
        "max": (values[n - 1] * 10000.0).round() / 10000.0,
    })
}

/// True accept rate at a false accept rate: walk the threshold down from 1.0
/// and stop before the impostor tail crosses `far`.
fn tar_at_far(genuine: &mut [f32], impostor: &mut [f32], far: f32) -> (f32, f32) {
    if genuine.is_empty() || impostor.is_empty() {
        return (0.0, 0.0);
    }
    genuine.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    impostor.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Allowed number of impostor pairs above the threshold.
    let budget = (impostor.len() as f32 * far).floor() as usize;
    let index = impostor.len() - budget;
    let threshold = if index == 0 {
        f32::NEG_INFINITY
    } else {
        impostor[index - 1]
    };
    let accepted = genuine.partition_point(|v| *v <= threshold);
    let tar = (genuine.len() - accepted) as f32 / genuine.len() as f32;
    ((tar * 10000.0).round() / 10000.0, (threshold * 10000.0).round() / 10000.0)
}

fn eval_impl(options: &EvalOptions) -> Result<Value, String> {
    let groups = collect_labelled(&options.dir, options.folders, options.per_folder);
    if groups.len() < 2 {
        return Err(format!(
            "need at least 2 identity folders with {} images under {}",
            options.per_folder,
            options.dir.display()
        ));
    }
    let model_dir = match &options.model_dir {
        Some(dir) => super::bench::resolve_model_dir(Some(dir)),
        None => super::bench::resolve_model_dir(None),
    }?;

    let mut engine = FaceEngine::new();
    engine.load_models_from_dir_with_ep(
        &model_dir,
        4,
        crate::t_ep::EpKind::Cpu,
        0,
        options.profile.as_deref(),
    )?;

    let mut probes: Vec<Probe> = Vec::new();
    let mut images = 0usize;
    let mut no_face = 0usize;
    let mut multi_face = 0usize;
    let mut per_folder_faces: BTreeMap<usize, usize> = BTreeMap::new();
    let mut failures = 0usize;
    let mut low_conf_filtered = 0usize;

    for (folder, files) in &groups {
        for path in files {
            images += 1;
            let path_str = path.to_string_lossy().to_string();
            match engine.process_image(&path_str) {
                Ok((faces, _)) => {
                    let chosen = match faces.len() {
                        0 => {
                            no_face += 1;
                            None
                        }
                        1 => Some(faces[0].clone()),
                        _ => {
                            multi_face += 1;
                            // Keep the largest face: it is the subject of the shot.
                            faces
                                .iter()
                                .max_by(|a, b| {
                                    (a.bbox.width * a.bbox.height)
                                        .partial_cmp(&(b.bbox.width * b.bbox.height))
                                        .unwrap_or(std::cmp::Ordering::Equal)
                                })
                                .cloned()
                        }
                    };
                    if let Some(face) = chosen {
                        if face.bbox.confidence < options.min_conf {
                            low_conf_filtered += 1;
                        } else {
                        if let Some(dump_dir) = &options.dump_crops {
                            let _ = dump_crop(dump_dir, &path_str, &face, *folder, probes.len());
                        }
                        probes.push(Probe {
                            folder: *folder,
                            embedding: face.embedding.clone(),
                        });
                        *per_folder_faces.entry(*folder).or_default() += 1;
                        }
                    }
                }
                Err(_) => failures += 1,
            }
        }
    }

    if probes.len() < 4 {
        return Err(format!(
            "only {} usable single-face probes; not enough to measure",
            probes.len()
        ));
    }

    let mut genuine: Vec<f32> = Vec::new();
    let mut impostor: Vec<f32> = Vec::new();
    for i in 0..probes.len() {
        for j in (i + 1)..probes.len() {
            let sim = cosine(&probes[i].embedding, &probes[j].embedding);
            if probes[i].folder == probes[j].folder {
                genuine.push(sim);
            } else {
                impostor.push(sim);
            }
        }
    }

    let genuine_stats = stats(&mut genuine.clone());
    let impostor_stats = stats(&mut impostor.clone());
    let (tar_1e3, thr_1e3) = tar_at_far(&mut genuine, &mut impostor, 1e-3);
    let (tar_1e2, thr_1e2) = tar_at_far(&mut genuine, &mut impostor, 1e-2);

    // Balanced accuracy over the pair set: the threshold that maximises
    // (TPR + TNR) / 2.
    let mut best = (0.0f32, 0.0f32);
    let mut candidates: Vec<f32> = genuine.iter().chain(impostor.iter()).copied().collect();
    candidates.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    for thr in candidates.iter().step_by(7) {
        let tpr = genuine.iter().filter(|v| *v > thr).count() as f32 / genuine.len() as f32;
        let tnr = impostor.iter().filter(|v| *v <= thr).count() as f32 / impostor.len() as f32;
        let score = (tpr + tnr) / 2.0;
        if score > best.0 {
            best = (score, *thr);
        }
    }

    // Closed-set 1-NN: nearest neighbour must share the identity folder.
    let mut correct = 0usize;
    for i in 0..probes.len() {
        let mut best_sim = f32::NEG_INFINITY;
        let mut best_j = usize::MAX;
        for j in 0..probes.len() {
            if i == j {
                continue;
            }
            let sim = cosine(&probes[i].embedding, &probes[j].embedding);
            if sim > best_sim {
                best_sim = sim;
                best_j = j;
            }
        }
        if best_j != usize::MAX && probes[best_j].folder == probes[i].folder {
            correct += 1;
        }
    }

    let gap = genuine_stats["mean"].as_f64().unwrap_or(0.0)
        - impostor_stats["mean"].as_f64().unwrap_or(0.0);

    Ok(json!({
        "pipeline": {
            "align": if std::env::var("LAP_FACE_LEGACY_ALIGN").is_ok_and(|v| v == "1") { "legacy_box_crop" } else { "arcface_5pt" },
            "plane_order": if std::env::var("LAP_FACE_BGR").is_ok_and(|v| v == "1") { "bgr" } else { "rgb" },
            "embedding_model": crate::t_common::profile_embedding_model(
                crate::t_common::face_profile(options.profile.as_deref())
            ),
        },
        "dataset": {
            "root": options.dir.to_string_lossy(),
            "identities": groups.len(),
            "images": images,
            "probes": probes.len(),
            "images_without_face": no_face,
            "images_with_multiple_faces": multi_face,
            "decode_failures": failures,
            "below_min_conf": low_conf_filtered,
            "identities_covered": per_folder_faces.len(),
        },
        "pairs": {
            "genuine": genuine_stats,
            "impostor": impostor_stats,
            "mean_gap": (gap * 10000.0).round() / 10000.0,
        },
        "decision": {
            "tar_at_far_1e-3": tar_1e3,
            "threshold_at_far_1e-3": thr_1e3,
            "tar_at_far_1e-2": tar_1e2,
            "threshold_at_far_1e-2": thr_1e2,
            "best_balanced_accuracy": (best.0 * 10000.0).round() / 10000.0,
            "best_threshold": (best.1 * 10000.0).round() / 10000.0,
        },
        "identification": {
            "top1_accuracy": (correct as f64 / probes.len() as f64 * 10000.0).round() / 10000.0,
            "probes": probes.len(),
        },
    }))
}

pub fn run(options: &EvalOptions) -> Result<Value, String> {
    eval_impl(options)
}

/// Parse `lap face-eval ...`. None when the sub-command does not match.
pub fn parse_cli(args: &[String]) -> Option<Result<(EvalOptions, Option<PathBuf>), String>> {
    if args.get(1).map(std::string::String::as_str) != Some("face-eval") {
        return None;
    }
    Some(parse_args(args))
}

fn parse_args(args: &[String]) -> Result<(EvalOptions, Option<PathBuf>), String> {
    let mut options = EvalOptions::new(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut out: Option<PathBuf> = None;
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
            "--dir" | "-d" => options.dir = PathBuf::from(next("--dir")?),
            "--folders" => {
                options.folders = next("--folders")?
                    .parse()
                    .map_err(|_| format!("--folders expects a number\n{USAGE}"))?
            }
            "--per-folder" | "--per" => {
                options.per_folder = next("--per-folder")?
                    .parse()
                    .map_err(|_| format!("--per-folder expects a number\n{USAGE}"))?
            }
            "--min-conf" => {
                options.min_conf = next("--min-conf")?
                    .parse()
                    .map_err(|_| format!("--min-conf expects a number\n{USAGE}"))?
            }
            "--models" => options.model_dir = Some(PathBuf::from(next("--models")?)),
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
            "--dump-crops" => {
                options.dump_crops = Some(PathBuf::from(next("--dump-crops")?))
            }
            "--out" | "-o" => out = Some(PathBuf::from(next("--out")?)),
            other => return Err(format!("Unknown argument {other}\n{USAGE}")),
        }
        index += 1;
    }
    Ok((options, out))
}
