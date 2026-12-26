//! Score the derived evaluation set.
//!
//! Two blocks, never mixed: the accuracy metrics (which need a human
//! confirmed ground truth) and the intervention metrics (which only need
//! the clustering snapshot and the current person assignment).

use super::{LabelsMeta, parse_labels, sha256_hex, write_json};
use crate::t_cluster::{EvalFace, evaluate_embedding_dataset};
use crate::t_face::dump::read_dataset;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ScoreOptions {
    pub dataset: PathBuf,
    pub labels: PathBuf,
    pub meta: PathBuf,
    pub threshold: f32,
    pub out: Option<PathBuf>,
}

impl Default for ScoreOptions {
    fn default() -> Self {
        Self {
            dataset: PathBuf::new(),
            labels: PathBuf::new(),
            meta: PathBuf::new(),
            threshold: 0.45,
            out: None,
        }
    }
}

pub fn run(options: &ScoreOptions) -> Result<Value, String> {
    // The provenance file is mandatory: a score without proof that the
    // labels are human is not an accuracy number.
    let meta_text = std::fs::read_to_string(&options.meta)
        .map_err(|e| format!("read {}: {e}", options.meta.display()))?;
    let meta = LabelsMeta::parse(&meta_text)?;
    if !meta.is_human() {
        return Err(format!(
            "{} declares source {:?}: only a human annotation is an accuracy source",
            options.meta.display(),
            meta.source
        ));
    }

    let dataset_bytes = std::fs::read(&options.dataset)
        .map_err(|e| format!("read {}: {e}", options.dataset.display()))?;
    if let Some(expected) = &meta.dataset_sha256 {
        let actual = sha256_hex(&dataset_bytes);
        if &actual != expected {
            return Err(format!(
                "dataset SHA-256 mismatch: {} != {expected}",
                options.dataset.display()
            ));
        }
    }
    let dataset = read_dataset(&options.dataset)?;
    let labels_text = std::fs::read_to_string(&options.labels)
        .map_err(|e| format!("read {}: {e}", options.labels.display()))?;
    let labels = parse_labels(&labels_text)?;

    // Read the dataset and the labels, build the truth vector, and call
    // `t_cluster::evaluate_embedding_dataset` — the exact CPU path with a
    // fixed RNG seed. Never re-implement the clustering here.
    let mut eval_faces = Vec::new();
    for row in labels {
        if row.status != "ok" || row.source != "reviewed" || row.person_id < 0 {
            continue;
        }
        if row.face_index >= dataset.count {
            return Err(format!(
                "labels.tsv references face_index {} outside the dataset (count {})",
                row.face_index, dataset.count
            ));
        }
        let start = row
            .face_index
            .checked_mul(dataset.dim)
            .ok_or_else(|| "face embedding offset overflows".to_string())?;
        let end = start.checked_add(dataset.dim).ok_or_else(|| "face embedding offset overflows".to_string())?;
        let truth = usize::try_from(row.person_id)
            .map_err(|_| format!("invalid person_id {}", row.person_id))?;
        eval_faces.push(EvalFace {
            embedding: dataset.embeddings[start..end].to_vec(),
            quality: dataset.quality[row.face_index],
            file_id: i64::from(dataset.file_ids[row.face_index]),
            truth,
        });
    }
    if eval_faces.is_empty() {
        return Err("no reviewed faces to score".to_string());
    }
    let metrics = evaluate_embedding_dataset(&eval_faces, options.threshold, None)?;

    // The intervention block comes from interventions.json, never recomputed
    // here: the口径 lives in one place only.
    let intervention_path = options
        .meta
        .parent()
        .map(|parent| parent.join("interventions.json"));
    let intervention = match intervention_path {
        Some(path) if path.exists() => {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("read {}: {e}", path.display()))?;
            serde_json::from_str(&text)
                .map_err(|e| format!("parse {}: {e}", path.display()))?
        }
        _ => json!({}),
    };

    let report = json!({
        "faces_scored": eval_faces.len(),
        "threshold": options.threshold,
        "threshold_kind": "distance",
        "source": meta.source,
        "snapshot_id": meta.snapshot_id,
        "embedding_model": meta.embedding_model,
        "metrics": metrics,
        "intervention": intervention,
    });
    if let Some(out) = &options.out {
        write_json(out, &report)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::t_face::dump::{DumpFace, write_dataset};
    use crate::t_face::eval_set::LABELS_HEADER;

    fn fixture() -> (PathBuf, ScoreOptions) {
        let dir = std::env::temp_dir().join(format!(
            "lap-score-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut faces = Vec::new();
        // Two tight identity clusters, clearly separated in embedding space.
        for (i, base) in [(1.0f32, 0.0f32), (1.0, 0.05), (0.0, 1.0), (0.05, 1.0)]
            .into_iter()
            .enumerate()
        {
            faces.push(DumpFace {
                group: if i < 2 { 1 } else { 2 },
                identity: if i < 2 { 1 } else { 2 },
                file_index: u32::try_from(i + 1).unwrap(),
                embedding: vec![base.0, base.1],
                quality: 0.8,
                confidence: 0.9,
                taken_date: 0,
            });
        }
        let dataset = dir.join("dataset.bin");
        write_dataset(&dataset, &faces).unwrap();
        let bytes = std::fs::read(&dataset).unwrap();
        let labels = format!(
            "{LABELS_HEADER}\n0\t1\tok\treviewed\n1\t1\tok\treviewed\n2\t2\tok\treviewed\n3\t2\tok\treviewed\n"
        );
        std::fs::write(dir.join("labels.tsv"), labels).unwrap();
        let meta = json!({
            "schema": 1,
            "source": "human",
            "dataset_sha256": sha256_hex(&bytes),
            "snapshot_id": 1,
            "embedding_model": "r50",
            "threshold": 0.45
        });
        std::fs::write(dir.join("labels.meta.json"), serde_json::to_string(&meta).unwrap()).unwrap();
        std::fs::write(
            dir.join("interventions.json"),
            r#"{"over_merge_events":1,"under_merge_events":0,"intervention_rate_per_1000":250.0}"#,
        )
        .unwrap();
        let options = ScoreOptions {
            dataset,
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
            out: None,
        };
        (dir, options)
    }

    #[test]
    fn score_refuses_a_label_file_that_is_not_human() {
        let (dir, mut options) = fixture();
        std::fs::write(dir.join("labels.meta.json"), r#"{"schema":1,"source":"partial"}"#)
            .expect("meta");
        let error = run(&options).expect_err("a partial label file must be refused");
        assert!(error.contains("human"), "the error must say what is missing: {error}");
        let _ = std::fs::remove_dir_all(&dir);
        options.out = None;
    }

    #[test]
    fn score_is_reproducible_byte_for_byte() {
        let (dir, options) = fixture();
        let first = serde_json::to_string(&run(&options).expect("first")).expect("json");
        let second = serde_json::to_string(&run(&options).expect("second")).expect("json");
        assert_eq!(first, second, "the same input must produce the same report");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn score_reports_the_intervention_rate_separately_from_the_accuracy() {
        let (dir, options) = fixture();
        let report = run(&options).expect("score");
        assert!(report.get("intervention").is_some(), "the intervention block is present");
        assert!(report.get("metrics").is_some(), "the accuracy block is present");
        assert_eq!(report["intervention"]["over_merge_events"], 1);
        assert!(report["metrics"]["bcubed_f1"].as_f64().unwrap_or(0.0) > 0.99);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
