//! P0-1 evaluation set tooling.
//!
//! `lap eval-set export` derives an evaluation set from the product state
//! (the newest clustering snapshot + confirmed persons). `lap eval-set score`
//! measures accuracy only when the labels are proven human, and reports the
//! human intervention rate in a separate block. `lap eval-set agree` measures
//! the pairwise agreement between two independent annotations.

pub mod agree;
pub mod export;
pub mod score;

use serde_json::Value;
use std::path::PathBuf;

pub(crate) const LABELS_HEADER: &str = "face_index\tperson_id\tstatus\tsource";

/// Provenance of a derived or annotated label file. A score without proof
/// that the labels are human is not an accuracy number.
#[derive(Debug, Clone)]
pub struct LabelsMeta {
    pub schema: u32,
    pub source: String,
    pub dataset_sha256: Option<String>,
    pub snapshot_id: Option<i64>,
    pub embedding_model: Option<String>,
    pub threshold: Option<f32>,
    pub kappa: Option<f64>,
}

impl LabelsMeta {
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| format!("parse labels.meta.json: {e}"))?;
        let source = value
            .get("source")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "labels.meta.json is missing its source".to_string())?
            .to_string();
        Ok(Self {
            schema: value
                .get("schema")
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1),
            source,
            dataset_sha256: value
                .get("dataset_sha256")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            snapshot_id: value.get("snapshot_id").and_then(|v| v.as_i64()),
            embedding_model: value
                .get("embedding_model")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            threshold: value
                .get("threshold")
                .and_then(|v| v.as_f64())
                .map(export::clamp_f32),
            kappa: value.get("kappa").and_then(|v| v.as_f64()),
        })
    }

    pub fn is_human(&self) -> bool {
        self.source == "human"
    }
}

/// One row of `labels.tsv`.
#[derive(Debug, Clone)]
pub struct LabelRow {
    pub face_index: usize,
    pub person_id: i64,
    pub status: String,
    pub source: String,
}

pub fn parse_labels(text: &str) -> Result<Vec<LabelRow>, String> {
    let mut rows = Vec::new();
    for (line_index, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line == LABELS_HEADER {
            continue;
        }
        let columns: Vec<&str> = line.split('\t').collect();
        if columns.len() != 4 {
            return Err(format!(
                "labels.tsv line {} has {} columns, expected 4",
                line_index + 1,
                columns.len()
            ));
        }
        let face_index = columns[0]
            .parse::<usize>()
            .map_err(|_| format!("labels.tsv line {} has a bad face_index", line_index + 1))?;
        let person_id = columns[1]
            .parse::<i64>()
            .map_err(|_| format!("labels.tsv line {} has a bad person_id", line_index + 1))?;
        rows.push(LabelRow {
            face_index,
            person_id,
            status: columns[2].to_string(),
            source: columns[3].to_string(),
        });
    }
    Ok(rows)
}

pub enum EvalSetCommand {
    Export(export::ExportOptions),
    Score(score::ScoreOptions),
    Agree(agree::AgreeOptions),
}

impl EvalSetCommand {
    pub fn run(&self) -> Result<Value, String> {
        match self {
            Self::Export(options) => export::run(options),
            Self::Score(options) => score::run(options),
            Self::Agree(options) => agree::run(options),
        }
    }
}

fn take_value(args: &[String], index: &mut usize, what: &str) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("Missing value for {what}"))
}

/// Parse `lap eval-set export|score|agree ...`. None when the sub-command
/// does not match.
pub fn parse_cli(args: &[String]) -> Option<Result<EvalSetCommand, String>> {
    if args.get(1).map(String::as_str) != Some("eval-set") {
        return None;
    }
    Some(parse_args(args))
}

fn parse_args(args: &[String]) -> Result<EvalSetCommand, String> {
    let sub = args
        .get(2)
        .ok_or_else(|| "eval-set expects export, score or agree".to_string())?;
    let mut index = 3;
    match sub.as_str() {
        "export" => {
            let mut db: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            while index < args.len() {
                match args[index].as_str() {
                    "--db" => db = Some(PathBuf::from(take_value(args, &mut index, "--db")?)),
                    "--out" => out = Some(PathBuf::from(take_value(args, &mut index, "--out")?)),
                    other => return Err(format!("Unknown eval-set export argument {other}")),
                }
                index += 1;
            }
            Ok(EvalSetCommand::Export(export::ExportOptions {
                db: db.ok_or_else(|| "eval-set export requires --db".to_string())?,
                out: out.ok_or_else(|| "eval-set export requires --out".to_string())?,
            }))
        }
        "score" => {
            let mut options = score::ScoreOptions::default();
            let mut out: Option<PathBuf> = None;
            while index < args.len() {
                match args[index].as_str() {
                    "--dataset" => {
                        options.dataset = PathBuf::from(take_value(args, &mut index, "--dataset")?)
                    }
                    "--labels" => {
                        options.labels = PathBuf::from(take_value(args, &mut index, "--labels")?)
                    }
                    "--meta" => options.meta = PathBuf::from(take_value(args, &mut index, "--meta")?),
                    "--threshold" => {
                        options.threshold = take_value(args, &mut index, "--threshold")?
                            .parse()
                            .map_err(|_| "--threshold expects a number".to_string())?
                    }
                    "--out" => out = Some(PathBuf::from(take_value(args, &mut index, "--out")?)),
                    other => return Err(format!("Unknown eval-set score argument {other}")),
                }
                index += 1;
            }
            if options.dataset.as_os_str().is_empty()
                || options.labels.as_os_str().is_empty()
                || options.meta.as_os_str().is_empty()
            {
                return Err(
                    "eval-set score requires --dataset, --labels and --meta".to_string(),
                );
            }
            options.out = out;
            Ok(EvalSetCommand::Score(options))
        }
        "agree" => {
            let mut options = agree::AgreeOptions::default();
            while index < args.len() {
                match args[index].as_str() {
                    "--a" => options.a = PathBuf::from(take_value(args, &mut index, "--a")?),
                    "--b" => options.b = PathBuf::from(take_value(args, &mut index, "--b")?),
                    "--out" => options.out = Some(PathBuf::from(take_value(args, &mut index, "--out")?)),
                    other => return Err(format!("Unknown eval-set agree argument {other}")),
                }
                index += 1;
            }
            if options.a.as_os_str().is_empty() || options.b.as_os_str().is_empty() {
                return Err("eval-set agree requires --a and --b".to_string());
            }
            Ok(EvalSetCommand::Agree(options))
        }
        other => Err(format!("Unknown eval-set sub-command {other}")),
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(64);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

pub(crate) fn write_json(path: &std::path::Path, report: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, format!("{}\n", serde_json::to_string_pretty(report).map_err(|e| e.to_string())?))
        .map_err(|e| format!("write {}: {e}", path.display()))
}
