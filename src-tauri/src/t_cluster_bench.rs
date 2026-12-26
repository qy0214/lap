//! GPU versus CPU comparison on a real face dataset: `lap sim-bench ...`.
//!
//! The clustering pipeline can run its dense similarity work on the GPU or on
//! the CPU. This tool measures both on the same data: how long each takes at
//! library scale, and whether they agree on the neighbours they find.
//!
//! The comparison uses a dataset built by `lap face-dump`. Nothing here
//! changes the photo library; the dataset is read-only input.

use crate::t_cluster_sim::{CpuSimEngine, GpuSimEngine, SimEngine, SimKind};
use crate::t_face::dump::read_dataset;
use serde_json::json;
use std::path::PathBuf;
use std::time::Instant;

pub const USAGE: &str =
    "Usage: lap sim-bench --dataset <dataset.bin> [--ep auto|cuda|cpu] [--k 64] [--limit 0]";

#[derive(Debug, Clone)]
pub struct BenchOptions {
    pub dataset: PathBuf,
    /// None = follow the provider the app probed for itself.
    pub ep: Option<crate::t_ep::EpKind>,
    pub k: usize,
    /// Use only the first N faces (0 = all).
    pub limit: usize,
}

/// Column-major base matrix: the embedding of column j is base[k * n + j].
fn base_matrix(embeddings: &[f32], count: usize, dim: usize) -> Vec<f32> {
    let mut base = vec![0.0f32; dim * count];
    for face in 0..count {
        for component in 0..dim {
            base[component * count + face] = embeddings[face * dim + component];
        }
    }
    base
}

/// Share of rows whose nearest neighbour lies in the same group.
///
/// A group is a shoot, so this is a proxy for "same person", not an identity
/// label: one shoot can hold several people and one person can shoot in
/// several folders. It measures the neighbourhood quality of a backend, not
/// the accuracy of the clustering.
fn same_group_top1(indices: &[usize], groups: &[u32], rows: usize, k: usize) -> f64 {
    let mut hits = 0usize;
    for row in 0..rows {
        let neighbour = indices[row * k];
        if neighbour != usize::MAX && neighbour < groups.len() && groups[neighbour] == groups[row] {
            hits += 1;
        }
    }
    hits as f64 / rows.max(1) as f64
}

/// Similarity the two backends assign to the neighbour they both found.
fn similarity_of(indices: &[usize], values: &[f32], row: usize, k: usize, wanted: usize) -> Option<f32> {
    for position in 0..k {
        if indices[row * k + position] == wanted {
            return Some(values[row * k + position]);
        }
    }
    None
}

fn kind_for(ep: crate::t_ep::EpKind) -> SimKind {
    match ep {
        crate::t_ep::EpKind::Cuda => SimKind::Cuda,
        crate::t_ep::EpKind::DirectMl => SimKind::DirectMl,
        crate::t_ep::EpKind::Cpu => SimKind::Cpu,
    }
}

/// Run the comparison and return a JSON report.
pub fn run(options: &BenchOptions) -> Result<serde_json::Value, String> {
    let dataset = read_dataset(&options.dataset)?;
    let count = dataset.count;
    let dim = dataset.dim;
    if count == 0 || dim == 0 {
        return Err("dataset is empty".to_string());
    }
    let rows = if options.limit > 0 && options.limit < count {
        options.limit
    } else {
        count
    };
    let k = options.k.min(count).max(1);
    let base = base_matrix(&dataset.embeddings, count, dim);
    let queries = &dataset.embeddings[..rows * dim];
    let flops = 2.0 * rows as f64 * count as f64 * dim as f64;

    let mut cpu = CpuSimEngine::new();
    let started = Instant::now();
    let cpu_result = cpu.topk(queries, dim, &base, count, k)?;
    let cpu_ms = started.elapsed().as_secs_f64() * 1000.0;

    let requested = options
        .ep
        .or_else(crate::t_cluster_sim::cached_provider)
        .unwrap_or(crate::t_ep::EpKind::Cpu);
    let mut gpu_report = serde_json::Value::Null;
    let mut agreement = serde_json::Value::Null;
    let mut speedup = serde_json::Value::Null;

    if requested != crate::t_ep::EpKind::Cpu {
        match GpuSimEngine::new(kind_for(requested), dim) {
            Ok(mut gpu) => {
                let started = Instant::now();
                let gpu_result = gpu.topk(queries, dim, &base, count, k)?;
                let gpu_ms = started.elapsed().as_secs_f64() * 1000.0;

                let mut top1 = 0usize;
                let mut overlap = 0usize;
                let mut delta_sum = 0.0f64;
                let mut delta_max = 0.0f64;
                let mut compared = 0usize;
                for row in 0..rows {
                    if cpu_result.indices[row * k] == gpu_result.indices[row * k] {
                        top1 += 1;
                    }
                    let mut shared = 0usize;
                    for position in 0..k {
                        let wanted = cpu_result.indices[row * k + position];
                        if wanted != usize::MAX
                            && similarity_of(
                                &gpu_result.indices,
                                &gpu_result.values,
                                row,
                                k,
                                wanted,
                            )
                            .is_some()
                        {
                            shared += 1;
                        }
                    }
                    overlap += shared;
                    // Similarity error on the same pair: the CPU's nearest
                    // neighbour, looked up in the GPU's list.
                    let cpu_top = cpu_result.indices[row * k];
                    if let Some(gpu_value) =
                        similarity_of(&gpu_result.indices, &gpu_result.values, row, k, cpu_top)
                    {
                        let delta = (cpu_result.values[row * k] - gpu_value).abs() as f64;
                        delta_sum += delta;
                        delta_max = delta_max.max(delta);
                        compared += 1;
                    }
                }
                let rows_f = rows.max(1) as f64;
                agreement = json!({
                    "top1_match": (top1 as f64 / rows_f * 10000.0).round() / 10000.0,
                    "overlap_at_k": (overlap as f64 / (rows_f * k as f64) * 10000.0).round() / 10000.0,
                    "mean_abs_sim_delta": (delta_sum / compared.max(1) as f64 * 1e6).round() / 1e6,
                    "max_abs_sim_delta": (delta_max * 1e6).round() / 1e6,
                    "rows_compared": compared,
                });
                speedup = json!({
                    "cpu_over_gpu": (cpu_ms / gpu_ms.max(0.001) * 100.0).round() / 100.0,
                });
                gpu_report = json!({
                    "kind": gpu.kind().as_str(),
                    "elapsed_ms": (gpu_ms * 100.0).round() / 100.0,
                    "gflops": (flops / gpu_ms / 1e6 * 100.0).round() / 100.0,
                    "faces_per_s": (rows as f64 / (gpu_ms / 1000.0) * 100.0).round() / 100.0,
                    "same_group_top1": (same_group_top1(&gpu_result.indices, &dataset.groups, rows, k) * 10000.0).round() / 10000.0,
                    "same_identity_top1": (same_group_top1(&gpu_result.indices, &dataset.identities, rows, k) * 10000.0).round() / 10000.0,
                });
            }
            Err(error) => {
                gpu_report = json!({ "kind": requested.as_str(), "error": error });
            }
        }
    }

    let groups = dataset.groups.iter().collect::<std::collections::BTreeSet<_>>();
    let identities = dataset
        .identities
        .iter()
        .collect::<std::collections::BTreeSet<_>>();
    let files = dataset
        .file_ids
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let mean = |values: &[f32]| {
        if values.is_empty() {
            return 0.0;
        }
        let sum: f64 = values.iter().map(|value| f64::from(*value)).sum();
        ((sum / values.len() as f64) * 10000.0).round() / 10000.0
    };
    Ok(json!({
        "dataset": {
            "path": options.dataset.to_string_lossy(),
            "faces": count,
            "queried_rows": rows,
            "dim": dim,
            "groups": groups.len(),
            "identities": identities.len(),
            "files": files,
            "mean_quality": mean(&dataset.quality),
            "mean_detection_confidence": mean(&dataset.confidence),
        },
        "k": k,
        "cpu": {
            "kind": "cpu",
            "elapsed_ms": (cpu_ms * 100.0).round() / 100.0,
            "gflops": (flops / cpu_ms / 1e6 * 100.0).round() / 100.0,
            "faces_per_s": (rows as f64 / (cpu_ms / 1000.0) * 100.0).round() / 100.0,
            "same_group_top1": (same_group_top1(&cpu_result.indices, &dataset.groups, rows, k) * 10000.0).round() / 10000.0,
            "same_identity_top1": (same_group_top1(&cpu_result.indices, &dataset.identities, rows, k) * 10000.0).round() / 10000.0,
        },
        "gpu": gpu_report,
        "agreement": agreement,
        "speedup": speedup,
    }))
}

/// Parse `lap sim-bench ...`. `None` when the sub-command does not match.
pub fn parse_cli(args: &[String]) -> Option<Result<(BenchOptions, Option<PathBuf>), String>> {
    if args.get(1).map(std::string::String::as_str) != Some("sim-bench") {
        return None;
    }
    Some(parse_args(args))
}

fn parse_args(args: &[String]) -> Result<(BenchOptions, Option<PathBuf>), String> {
    let mut options = BenchOptions {
        dataset: PathBuf::new(),
        ep: None,
        k: 64,
        limit: 0,
    };
    let mut out_meta: Option<PathBuf> = None;
    let mut dataset_set = false;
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
            "--dataset" | "--data" => {
                options.dataset = PathBuf::from(next("--dataset")?);
                dataset_set = true;
            }
            "--ep" => {
                let value = next("--ep")?;
                options.ep = match value.as_str() {
                    "cuda" => Some(crate::t_ep::EpKind::Cuda),
                    "directml" | "dml" => Some(crate::t_ep::EpKind::DirectMl),
                    "cpu" => Some(crate::t_ep::EpKind::Cpu),
                    "auto" => None,
                    other => return Err(format!("Unknown provider {other}\n{USAGE}")),
                };
            }
            "--k" => {
                options.k = next("--k")?
                    .parse()
                    .map_err(|_| format!("--k expects a number\n{USAGE}"))?;
            }
            "--limit" => {
                options.limit = next("--limit")?
                    .parse()
                    .map_err(|_| format!("--limit expects a number\n{USAGE}"))?;
            }
            "--out" => out_meta = Some(PathBuf::from(next("--out")?)),
            other => return Err(format!("Unknown argument {other}\n{USAGE}")),
        }
        index += 1;
    }
    if !dataset_set {
        return Err(format!("--dataset is required\n{USAGE}"));
    }
    Ok((options, out_meta))
}

#[cfg(test)]
mod tests {
    use super::{run, BenchOptions};
    use crate::t_face::dump::{write_dataset, DumpFace};

    fn sample_dataset(path: &std::path::Path, faces: usize, dim: usize) {
        let mut rows = Vec::new();
        for index in 0..faces {
            let embedding: Vec<f32> = (0..dim)
                .map(|component| ((index * 31 + component * 17) % 100) as f32 / 100.0 - 0.5)
                .collect();
            rows.push(DumpFace {
                group: u32::try_from(index % 5).unwrap_or(0),
                identity: u32::try_from(index % 5).unwrap_or(0),
                file_index: u32::try_from(index).unwrap_or(u32::MAX),
                embedding,
                quality: 0.8,
                confidence: 0.9,
                taken_date: 0,
            });
        }
        write_dataset(path, &rows).expect("write dataset");
    }

    /// The comparison tool must run on a dataset and report both backends.
    #[test]
    fn the_comparison_reports_the_cpu_backend() {
        let dir = std::env::temp_dir().join(format!("lap-bench-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("dataset.bin");
        sample_dataset(&path, 40, 8);
        let report = run(&BenchOptions {
            dataset: path.clone(),
            ep: Some(crate::t_ep::EpKind::Cpu),
            k: 4,
            limit: 0,
        })
        .expect("comparison");
        assert_eq!(report["dataset"]["faces"], 40);
        assert_eq!(report["dataset"]["groups"], 5);
        assert_eq!(report["k"], 4);
        assert!(report["cpu"]["elapsed_ms"].as_f64().is_some());
        assert!(report["cpu"]["same_group_top1"].as_f64().is_some());
        // No accelerator was requested, so no GPU numbers are claimed.
        assert!(report["gpu"].is_null());
        let _ = std::fs::remove_file(&path);
    }
}
