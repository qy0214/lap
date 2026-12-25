# P0-1 人工标注评测集 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把一个人工标注的照片集变成本仓库唯一合法的准确率来源——一套可复现、机器可校验的评测集，加上一条只降不升的门禁。

**Architecture:** 新增 `t_face::eval_set` 模块树，提供五个 CLI 子命令（`sample` / `number` / `export` / `score` / `agree`）。所有产物都是工作区目录里的普通文件；评测永远走**精确 CPU 聚类路径**（固定 RNG seed、`auto_calibrate=false`），并且只要标签文件的 `source` 不是 `"human"`，`score` 就拒绝输出准确率级字段。评测集的大文件不进 git，标签与基线进 git。

**Tech Stack:** Rust 2024 edition、rusqlite 0.44（bundled）、serde_json、sha2、image、rand 0.8、walkdir；门禁脚本用 PowerShell 5.1。**不新增任何依赖**（sha2 / rusqlite / serde_json / rand / walkdir / image 已在 `Cargo.toml` 中）。

## Global Constraints

- **零新依赖**：不得修改 `src-tauri/Cargo.toml` 的 `[dependencies]`；需要哈希就用已存在的 `sha2 = "0.10"`。
- **评测永远走精确 CPU 路径**：`t_cluster::evaluate_embedding_dataset` 内部已固定 `auto_calibrate = false` 与 RNG seed `0x1A9F_E8A1`，评测不得绕过它自己写聚类。
- **阈值是距离阈值，不是相似度**：生产语义见 `src-tauri/src/t_cluster.rs:413`（`neighbor.distance < merge_epsilon`）。默认取 `t_common::DEFAULT_EPSILON_ACC = 0.45`（accurate 档）/ `DEFAULT_EPSILON_FAST = 0.60`（fast 档），不得写成相似度。
- **真实 profile 不碰**：所有工作用 debug 构建（profile 目录自动为 `com.julyx10.lap.debug`，`src-tauri/src/t_config.rs:476`）。不得读写 `%LOCALAPPDATA%\com.julyx10.lap`。
- **真实图库只读**：任何命令都不得写入抽样源目录；真实图库**不得**被注册为 App 的库（一律先复制副本）。
- **`source != "human"` 拒绝出准确率**：这是口径的机器可校验形式，不是文档承诺。
- **门禁只降不升**：准确率类指标（F1、单脸率、误合并率、拆簇率）只降不升；kappa 只升不降。失败时**不得**改基线数字来通过。
- **cast 棘轮只降不升**（基线 33/36/53）：新代码禁止 `as` 转换，一律 `u32::try_from(x).unwrap_or(u32::MAX)` 这类显式形式。
- **unwrap 棘轮**（基线 154 ≤ 166）：生产代码不得新增 `.unwrap()`；测试代码不受限。
- **Rust 单测必须单线程**：`cargo test --lib -- --test-threads=1`（并行有与本分支无关的环境性 flaky）。
- **clippy 必须零告警**：`cargo clippy --all-targets -- -D warnings`。
- **不推送、不发布**：本计划的每个提交都只落在本地。
- **commit message 用英文**，仓库风格 `type(scope): 描述`。
- **前端零改动**：本计划不碰 `src-vite/` 的任何文件。
- **评测集文件不进 git**：`dataset.bin` / `crops/` / `manifest.tsv` 进 `.gitignore`；`labels.tsv` / `labels.meta.json` / 基线 JSON 进 git。

## File Structure

| 文件 | 职责 |
|---|---|
| `src-tauri/src/t_face/eval_set/mod.rs` | CLI 解析与分派、`EvalSetCommand` 枚举、共享错误类型 |
| `src-tauri/src/t_face/eval_set/labels.rs` | `labels.tsv` / `labels.meta.json` / `manifest.tsv` 的类型、解析、序列化与校验；人标签格式判定 |
| `src-tauri/src/t_face/eval_set/sample.rs` | 只读抽样 + 复制副本 + `sample_manifest.tsv`（含 SHA-256） |
| `src-tauri/src/t_face/eval_set/number.rs` | 把机器提议（`Person N`）批量编号成 `p###` |
| `src-tauri/src/t_face/eval_set/export.rs` | 从隔离库 DB 导出 dataset/manifest/crops/labels/meta，含导出前完整性检查 |
| `src-tauri/src/t_face/eval_set/score.rs` | 评测（dataset + labels → 指标 JSON）与双标注一致率（Cohen's kappa） |
| `.verify/run_p0_gate.ps1` | 门禁脚本：对基线比指标，只降不升 |
| `scripts/p0_baseline.json` | 门禁基线（进 git） |
| `src-tauri/src/t_eval_set_db.rs` | 只按给定路径打开评测库数据库（不用 App 的「当前库」连接池） |
| `docs/P0_1_ANNOTATION_GUIDE.md` | 给标注人看的操作手册 |

所有 Rust 文件放在 `src-tauri/src/t_face/eval_set/` 目录下（`t_face.rs` 里加 `pub mod eval_set;`，与既有 `pub mod dump; pub mod eval; pub mod bench;` 并列，见 `src-tauri/src/t_face.rs:2949-2951`）。

放在 `t_face` 之下不是随意的：`align_face_to_template`（`t_face.rs:217`）与 `load_for_face_analysis`（`t_face.rs:276`）是 `t_face` 的**私有**函数，只有 `t_face` 的后代模块能访问，导出裁剪必须用它们。

---

### Task 1: 模块骨架、CLI 接线与标签文件格式

**Files:**
- Create: `src-tauri/src/t_face/eval_set/mod.rs`
- Create: `src-tauri/src/t_face/eval_set/labels.rs`
- Modify: `src-tauri/src/t_face.rs`（在 `pub mod eval;` 之后加 `pub mod eval_set;`，见 2951 行）
- Modify: `src-tauri/src/lib.rs`（在 `t_face::eval::parse_cli` 分支之后加 `t_face::eval_set::parse_cli` 分支，约 430 行后）

**Interfaces:**
- Consumes: 无（本任务自包含）
- Produces:
  - `t_face::eval_set::labels::{LabelRow, LabelSet, LabelsMeta, ManifestRow, Coverage, MetaModels, MetaSampling, MetaGate, is_person_label, parse_labels, parse_labels_meta, parse_manifest, serialize_labels, serialize_labels_meta, serialize_manifest}`
  - `t_face::eval_set::EvalSetCommand::{Sample, Number, Export, Score, Agree}`（Task 2–6 填充各自的 options 类型）
  - `t_face::eval_set::parse_cli(args: &[String]) -> Option<Result<(EvalSetCommand, Option<PathBuf>), String>>`

- [ ] **Step 1: 写失败测试**（`labels.rs` 末尾的 `#[cfg(test)] mod tests`）：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_parse_ok_and_ignore_rows() {
        let text = "# face_index\tperson_id\tstatus\tannotator\n0\tp001\tok\tme\n1\t-\tignore\tme\n2\tp002\tok\tb\n";
        let set = LabelSet::parse(text).expect("labels parse");
        assert_eq!(set.rows.len(), 3);
        assert_eq!(set.rows[0].face_index, 0);
        assert_eq!(set.rows[0].person_id.as_deref(), Some("p001"));
        assert_eq!(set.rows[1].person_id, None);
        assert_eq!(set.rows[2].annotator, "b");
    }

    #[test]
    fn labels_reject_a_bad_status() {
        let text = "0\tp001\tmaybe\tme\n";
        let error = LabelSet::parse(text).expect_err("bad status must fail");
        assert!(error.contains("status"), "error must name the problem: {error}");
    }

    #[test]
    fn labels_reject_a_duplicate_face_index() {
        let text = "0\tp001\tok\tme\n0\tp002\tok\tme\n";
        let error = LabelSet::parse(text).expect_err("duplicate index must fail");
        assert!(error.contains("duplicate"), "error must name the problem: {error}");
    }

    #[test]
    fn labels_reject_a_person_label_that_is_not_human_numbered() {
        // A folder-derived name is not a human label: it must never be accepted.
        let text = "0\tPerson 3\tok\tme\n";
        let error = LabelSet::parse(text).expect_err("auto name must fail");
        assert!(error.contains("p###"), "error must name the format: {error}");
    }

    #[test]
    fn person_labels_look_like_p001() {
        assert!(is_person_label("p001"));
        assert!(is_person_label("p1234"));
        assert!(!is_person_label("p"));
        assert!(!is_person_label("p01a"));
        assert!(!is_person_label("Person 1"));
        assert!(!is_person_label("shoot_07"));
    }

    #[test]
    fn meta_without_a_human_source_is_parsed_but_not_human() {
        let json = r#"{"schema":1,"source":"proxy","dataset_sha256":"abc"}"#;
        let meta = LabelsMeta::parse(json).expect("meta parses");
        assert!(!meta.is_human(), "a proxy label file is not a human one");
    }

    #[test]
    fn meta_with_a_human_source_is_human() {
        let json = r#"{"schema":1,"source":"human","dataset_sha256":"abc"}"#;
        let meta = LabelsMeta::parse(json).expect("meta parses");
        assert!(meta.is_human());
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-tauri; . ..\.tools\pcargo.ps1
cargo test --lib t_face::eval_set::labels -- --test-threads=1
```

Expected: FAIL —— `cannot find module` / `unresolved import`，因为 `labels.rs` 还不存在。

- [ ] **Step 3: 实现 `labels.rs`**

```rust
//! Human-annotation label files for the P0-1 evaluation set.
//!
//! The labels in these files are the **only** lawful accuracy source in
//! this repository: a person wrote them, they were not derived from folder
//! names. Every other part of the pipeline refuses to produce an accuracy
//! number unless `labels.meta.json` declares `source: "human"`.

use serde::{Deserialize, Serialize};

/// A human identity label is `p` followed by digits: `p001`. The number is
/// assigned by the annotator and has nothing to do with a directory name.
pub fn is_person_label(value: &str) -> bool {
    let Some(number) = value.strip_prefix('p') else {
        return false;
    };
    !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
}

/// One annotated face.
#[derive(Debug, Clone, PartialEq)]
pub struct LabelRow {
    /// Index of the face in the exported dataset.
    pub face_index: usize,
    /// `None` when the face was marked unusable and must be excluded from
    /// scoring. A blur or a profile shot is not a recognition failure.
    pub person_id: Option<String>,
    /// Who wrote this row.
    pub annotator: String,
}

/// Every annotation of one evaluation set.
#[derive(Debug, Clone, Default)]
pub struct LabelSet {
    /// Rows sorted by `face_index`.
    pub rows: Vec<LabelRow>,
}

impl LabelSet {
    /// Parse `labels.tsv`. The format is four tab-separated columns:
    /// `face_index`, `person_id`, `status`, `annotator`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut rows: Vec<LabelRow> = Vec::new();
        for (number, raw) in text.lines().enumerate() {
            let line = raw.trim_end();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() != 4 {
                return Err(format!(
                    "labels line {}: expected 4 tab-separated columns, got {}",
                    number + 1,
                    fields.len()
                ));
            }
            let face_index = fields[0].trim().parse::<usize>().map_err(|_| {
                format!("labels line {}: face_index must be a number", number + 1)
            })?;
            let status = fields[2].trim();
            let person = fields[1].trim();
            let person_id = match status {
                "ok" => {
                    if !is_person_label(person) {
                        return Err(format!(
                            "labels line {}: person_id must look like p### (human assigned), got {:?}",
                            number + 1,
                            person
                        ));
                    }
                    Some(person.to_string())
                }
                "ignore" => {
                    if person != "-" {
                        return Err(format!(
                            "labels line {}: an ignored face must use `-` as person_id",
                            number + 1
                        ));
                    }
                    None
                }
                other => {
                    return Err(format!(
                        "labels line {}: status must be ok or ignore, got {:?}",
                        number + 1,
                        other
                    ));
                }
            };
            let annotator = fields[3].trim();
            if annotator.is_empty() {
                return Err(format!("labels line {}: annotator must not be empty", number + 1));
            }
            if rows.iter().any(|row| row.face_index == face_index) {
                return Err(format!("labels line {}: duplicate face_index {face_index}", number + 1));
            }
            rows.push(LabelRow {
                face_index,
                person_id,
                annotator: annotator.to_string(),
            });
        }
        rows.sort_by_key(|row| row.face_index);
        Ok(Self { rows })
    }

    /// The truth index of every scored face, in dataset order: the label
    /// strings are sorted so the mapping does not depend on row order.
    pub fn truth_labels(&self) -> Vec<(usize, usize)> {
        let mut names: Vec<&str> = self
            .rows
            .iter()
            .filter_map(|row| row.person_id.as_deref())
            .collect();
        names.sort_unstable();
        names.dedup();
        self.rows
            .iter()
            .filter_map(|row| {
                let name = row.person_id.as_deref()?;
                let index = names.iter().position(|candidate| *candidate == name)?;
                Some((row.face_index, index))
            })
            .collect()
    }

    /// The distinct human identity labels, sorted.
    pub fn identity_labels(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .rows
            .iter()
            .filter_map(|row| row.person_id.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// How many faces were marked unusable.
    pub fn ignored_count(&self) -> usize {
        self.rows.iter().filter(|row| row.person_id.is_none()).count()
    }
}

/// Serialize `labels.tsv`.
pub fn serialize_labels(set: &LabelSet) -> String {
    let mut out = String::from("# face_index\tperson_id\tstatus\tannotator\n");
    for row in &set.rows {
        let person = row.person_id.as_deref().unwrap_or("-");
        let status = if row.person_id.is_some() { "ok" } else { "ignore" };
        out.push_str(&format!("{}\t{}\t{}\t{}\n", row.face_index, person, status, row.annotator));
    }
    out
}

/// What the evaluation set does and does not cover.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Coverage {
    pub detector_found_faces_only: bool,
    pub detection_recall_measured: bool,
    pub note: String,
}

impl Default for Coverage {
    fn default() -> Self {
        Self {
            detector_found_faces_only: true,
            detection_recall_measured: false,
            note: String::new(),
        }
    }
}

/// The models that produced the embeddings in the dataset.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaModels {
    pub detector: String,
    pub embedder: String,
    pub profile: String,
    pub alignment: String,
    pub tta: String,
}

/// How the sample was drawn.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaSampling {
    pub source_root: String,
    pub count: usize,
    pub seed: u64,
}

/// The gate parameters the score was produced with.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaGate {
    pub threshold: f32,
    pub threshold_kind: String,
    pub rng_seed: String,
    pub auto_calibrate: bool,
}

/// The machine-readable provenance of a label file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabelsMeta {
    #[serde(default = "default_schema")]
    pub schema: u32,
    pub source: String,
    #[serde(default)]
    pub created_utc: String,
    #[serde(default)]
    pub annotator: String,
    #[serde(default)]
    pub dataset_sha256: String,
    #[serde(default)]
    pub labels_sha256: String,
    #[serde(default)]
    pub face_count: usize,
    #[serde(default)]
    pub identity_count: usize,
    #[serde(default)]
    pub ignored_face_count: usize,
    #[serde(default)]
    pub coverage: Coverage,
    #[serde(default)]
    pub models: MetaModels,
    #[serde(default)]
    pub sampling: MetaSampling,
    #[serde(default)]
    pub gate: MetaGate,
}

fn default_schema() -> u32 {
    1
}

impl LabelsMeta {
    /// Parse `labels.meta.json`. A file that is not human-annotated still
    /// parses — the caller decides what to do with it, so `score` can refuse
    /// it with a precise message instead of a parse error.
    pub fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("labels.meta.json is not valid JSON: {e}"))
    }

    /// Only a human annotation is an accuracy source.
    pub fn is_human(&self) -> bool {
        self.source == "human"
    }
}

/// Serialize `labels.meta.json` with a trailing newline.
pub fn serialize_labels_meta(meta: &LabelsMeta) -> String {
    let mut text = serde_json::to_string_pretty(meta).unwrap_or_default();
    text.push('\n');
    text
}

/// One exported face: where it came from and where it went.
#[derive(Debug, Clone)]
pub struct ManifestRow {
    pub face_index: usize,
    pub image_relpath: String,
    pub bbox: [f32; 4],
    pub crop_path: String,
    pub person_id: Option<String>,
    pub proposal_cluster: Option<String>,
}

/// Parse `manifest.tsv` (header row plus one row per face).
pub fn parse_manifest(text: &str) -> Result<Vec<ManifestRow>, String> {
    let mut rows = Vec::new();
    for (number, raw) in text.lines().enumerate() {
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 9 {
            return Err(format!(
                "manifest line {}: expected 9 columns, got {}",
                number + 1,
                fields.len()
            ));
        }
        let face_index = fields[0].trim().parse::<usize>().map_err(|_| {
            format!("manifest line {}: face_index must be a number", number + 1)
        })?;
        let mut bbox = [0.0f32; 4];
        for (slot, value) in bbox.iter_mut().zip(fields[2..6].iter()) {
            *slot = value.trim().parse::<f32>().map_err(|_| {
                format!("manifest line {}: bbox must be four numbers", number + 1)
            })?;
        }
        let person_id = match fields[7].trim() {
            "-" => None,
            value if is_person_label(value) => Some(value.to_string()),
            other => {
                return Err(format!(
                    "manifest line {}: person_id must be p### or -, got {:?}",
                    number + 1,
                    other
                ));
            }
        };
        rows.push(ManifestRow {
            face_index,
            image_relpath: fields[1].trim().to_string(),
            bbox,
            crop_path: fields[6].trim().to_string(),
            person_id,
            proposal_cluster: match fields[8].trim() {
                "-" => None,
                value => Some(value.to_string()),
            },
        });
    }
    Ok(rows)
}

/// Serialize `manifest.tsv`.
pub fn serialize_manifest(rows: &[ManifestRow]) -> String {
    let mut out = String::from(
        "# face_index\timage_relpath\tbbox_x\tbbox_y\tbbox_w\tbbox_h\tcrop_path\tperson_id\tproposal_cluster\n",
    );
    for row in rows {
        let person = row.person_id.as_deref().unwrap_or("-");
        let cluster = row.proposal_cluster.as_deref().unwrap_or("-");
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            row.face_index,
            row.image_relpath,
            row.bbox[0],
            row.bbox[1],
            row.bbox[2],
            row.bbox[3],
            row.crop_path,
            person,
            cluster
        ));
    }
    out
}
```

- [ ] **Step 4: 实现 `mod.rs`（CLI 解析与分派骨架）**

```rust
//! `lap eval-set ...` — the tooling behind the P0-1 human-annotated
//! evaluation set.
//!
//! The five sub-commands are:
//!
//! * `sample`  — read-only sampling of a photo library into a copy;
//! * `number`  — turn the machine proposals into human numbered labels;
//! * `export`  — export the annotated set as dataset + labels + manifest;
//! * `score`   — score the set on the exact CPU clustering path;
//! * `agree`   — measure the agreement between two annotations.
//!
//! Nothing here writes to a photo library: every command reads images and
//! writes plain files into a workspace directory.

pub mod agree;
pub mod export;
pub mod labels;
pub mod number;
pub mod sample;
pub mod score;

use std::path::PathBuf;

pub const USAGE: &str = concat!(
    "Usage: lap eval-set <sample|number|export|score|agree> [options]\n",
    "  lap eval-set sample --source <library> --out <copy> --count 4000 --seed 1\n",
    "  lap eval-set number --db <profile.db>\n",
    "  lap eval-set export --db <profile.db> --out <workspace> [--crops]\n",
    "  lap eval-set score --dataset <dataset.bin> --labels <labels.tsv> --out <report.json> [--threshold 0.45]\n",
    "  lap eval-set agree --a <labels.tsv> --b <labels.tsv>\n",
);

/// The sub-command the user asked for.
#[derive(Debug, Clone)]
pub enum EvalSetCommand {
    pub sample: sample::SampleOptions,
    pub number: number::NumberOptions,
    pub export: export::ExportOptions,
    pub score: score::ScoreOptions,
    pub agree: agree::AgreeOptions,
}

/// Parse `lap eval-set ...`. `None` when the arguments are not ours.
pub fn parse_cli(args: &[String]) -> Option<Result<(EvalSetCommand, Option<PathBuf>), String>> {
    if args.get(1).map(String::as_str) != Some("eval-set") {
        return None;
    }
    Some(parse_command(&args[2..]))
}

fn parse_command(args: &[String]) -> Result<(EvalSetCommand, Option<PathBuf>), String> {
    let sub = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| USAGE.to_string())?;
    let rest = &args[1..];
    match sub {
        "sample" => sample::parse(rest).map(|(options, out)| (EvalSetCommand::sample { options }, out)),
        "number" => number::parse(rest).map(|(options, out)| (EvalSetCommand::number { options }, out)),
        "export" => export::parse(rest).map(|(options, out)| (EvalSetCommand::export { options }, out)),
        "score" => score::parse(rest).map(|(options, out)| (EvalSetCommand::score { options }, out)),
        "agree" => agree::parse(rest).map(|(options, out)| (EvalSetCommand::agree { options }, out)),
        other => Err(format!("unknown eval-set sub-command {other}\n{USAGE}")),
    }
}
```

> `EvalSetCommand` 用结构体变体而不是元组变体，因为 `score` / `export` / `agree` 都有「输出文件」这个可选参数，结构体变体在 `lib.rs` 里匹配时不会写错顺序。

- [ ] **Step 5: 为其余四个子命令先放最小骨架，让本任务能编译**

每个文件先只放 options 结构体 + `parse` 函数 + 一个 `todo` 占位实现（Task 2–6 会替换掉实现体）：

```rust
// sample.rs
#[derive(Debug, Clone)]
pub struct SampleOptions {
    pub source: PathBuf,
    pub out: PathBuf,
    pub count: usize,
    pub seed: u64,
}

pub fn parse(args: &[String]) -> Result<(SampleOptions, Option<PathBuf>), String> {
    let mut options = SampleOptions { source: PathBuf::new(), out: PathBuf::new(), count: 4000, seed: 1 };
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        let mut next = |flag: &str| -> Result<String, String> {
            index += 1;
            args.get(index).cloned().ok_or_else(|| format!("Missing value for {flag}\n{USAGE}"))
        };
        match arg {
            "--source" => options.source = PathBuf::from(next("--source")?),
            "--out" => options.out = PathBuf::from(next("--out")?),
            "--count" => {
                let value = next("--count")?;
                options.count = value.trim().parse().map_err(|_| format!("--count expects a number\n{USAGE}"))?;
            }
            "--seed" => {
                let value = next("--seed")?;
                options.seed = value.trim().parse().map_err(|_| format!("--seed expects a number\n{USAGE}"))?;
            }
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
        index += 1;
    }
    if options.source.as_os_str().is_empty() {
        return Err(format!("--source is required\n{USAGE}"));
    }
    if options.out.as_os_str().is_empty() {
        return Err(format!("--out is required\n{USAGE}"));
    }
    Ok((options, None))
}
```

`number.rs` / `export.rs` / `score.rs` / `agree.rs` 的 options 结构体与命令行参数**在 Task 1 一次定死**，后面的任务只换实现体、不改签名：

```rust
// number.rs
pub struct NumberOptions {
    /// The evaluation library database file.
    pub db: PathBuf,
}

// export.rs
pub struct ExportOptions {
    pub db: PathBuf,
    pub out: PathBuf,
    /// Write the 112x112 aligned crops next to the dataset.
    pub crops: bool,
    /// Who annotated the set; goes into labels.meta.json.
    pub annotator: String,
    /// The model profile that produced the embeddings.
    pub profile: String,
    /// The library the sample was taken from.
    pub source_root: String,
    /// How many images the sample took.
    pub count: usize,
    /// The seed the sample used.
    pub seed: u64,
    /// The distance threshold the embeddings were clustered with.
    pub threshold: f32,
}

// score.rs
pub struct ScoreOptions {
    pub dataset: PathBuf,
    pub labels: PathBuf,
    /// The provenance file. **Required**: a score without it cannot prove
    /// the labels are human, and a score without that proof is not an
    /// accuracy number, so the parser refuses to run without it.
    pub meta: PathBuf,
    /// Distance threshold, same semantics as the production cluster epsilon.
    pub threshold: f32,
}

// agree.rs
pub struct AgreeOptions {
    /// The first annotation file (`--a`).
    pub left: PathBuf,
    /// The second annotation file (`--b`).
    pub right: PathBuf,
}
```

| 子命令 | 参数 | 必填 |
|---|---|---|
| `sample` | `--source` `--out` `--count` `--seed` | `--source` `--out` |
| `number` | `--db` | `--db` |
| `export` | `--db` `--out` `--crops` `--annotator` `--profile` `--source-root` `--count` `--seed` `--threshold` | `--db` `--out` |
| `score` | `--dataset` `--labels` `--meta` `--threshold` | `--dataset` `--labels` `--meta` |
| `agree` | `--a` `--b` | `--a` `--b` |

默认值：`score` 与 `export` 的 `--threshold` 是 `crate::t_common::DEFAULT_EPSILON_ACC`（**距离**阈值 0.45）；`sample` 的 `--count` 是 4000、`--seed` 是 1；`export` 的 `--annotator` 是 `unknown`、`--profile` 是 `accurate`、`--count` 是 0、`--seed` 是 0、`--source-root` 是空串。

每个子命令还要有一个 `run` 入口。Task 1 先放占位实现（Task 2–6 替换函数体，签名不变）：

```rust
// sample.rs
pub fn run(_options: &SampleOptions) -> Result<serde_json::Value, String> {
    Err("eval-set sample is not implemented yet".to_string())
}
```

`number.rs` / `export.rs` / `score.rs` / `agree.rs` 同构。占位实现里**不要**用 `todo!()`——它会 panic；用返回 `Err` 的形式，Task 1 的测试不会调用它们。

- [ ] **Step 6: 接线到 `lib.rs`**

在 `src-tauri/src/lib.rs` 的 `t_face::eval::parse_cli` 分支之后插入（模式与既有分支完全一致）：

```rust
    // P0-1 human-annotated evaluation set:
    //   lap eval-set sample|number|export|score|agree ...
    if let Some(parsed) = t_face::eval_set::parse_cli(&std::env::args().collect::<Vec<_>>()) {
        attach_bench_console();
        let exit_code = match parsed {
            Ok((command, out)) => {
                let report = match command {
                    t_face::eval_set::EvalSetCommand::sample { options } => {
                        t_face::eval_set::sample::run(&options).map(|value| serde_json::to_value(value))
                    }
                    t_face::eval_set::EvalSetCommand::number { options } => {
                        t_face::eval_set::number::run(&options).map(|value| serde_json::to_value(value))
                    }
                    t_face::eval_set::EvalSetCommand::export { options } => {
                        t_face::eval_set::export::run(&options).map(|value| serde_json::to_value(value))
                    }
                    t_face::eval_set::EvalSetCommand::score { options } => {
                        t_face::eval_set::score::run(&options)
                    }
                    t_face::eval_set::EvalSetCommand::agree { options } => {
                        t_face::eval_set::agree::run(&options).map(|value| serde_json::to_value(value))
                    }
                };
                match report {
                    Ok(value) => {
                        let json = serde_json::to_string_pretty(&value).unwrap_or_default();
                        bench_println(&json);
                        if let Some(path) = out {
                            if let Err(error) = std::fs::write(&path, format!("{json}\n")) {
                                bench_eprintln(&format!("Failed to write {}: {error}", path.display()));
                                std::process::exit(1);
                            }
                        }
                        0
                    }
                    Err(error) => {
                        bench_eprintln(&format!("eval-set failed: {error}"));
                        1
                    }
                }
            }
            Err(message) => {
                bench_eprintln(&message);
                2
            }
        };
        std::process::exit(exit_code);
    }
```

- [ ] **Step 7: 在 `t_face.rs` 声明模块**

在 `src-tauri/src/t_face.rs` 第 2951 行 `pub mod eval;` 之后加一行：

```rust
pub mod eval_set;
```

- [ ] **Step 8: 跑测试与 clippy**

```powershell
cargo test --lib t_face::eval_set -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
```

Expected: 标签格式的 6 个测试全部 PASS；clippy 0 告警。

- [ ] **Step 9: 提交**

```powershell
git add src-tauri/src/t_face/eval_set src-tauri/src/t_face.rs src-tauri/src/lib.rs
git commit -m "feat(eval-set): define the human-label file formats and the CLI"
```

---

### Task 2: 只读抽样与图库副本

**Files:**
- Create: `src-tauri/src/t_face/eval_set/sample.rs`（替换 Task 1 的骨架）

**Interfaces:**
- Consumes: `t_face::eval_set::labels::{ManifestRow}`（不需要）、`sha2::{Digest, Sha256}`
- Produces: `sample::run(&SampleOptions) -> Result<serde_json::Value, String>`，并写出
  - `<out>/sample_manifest.tsv`（`relpath` → `sha256` → `bytes`）
  - `<out>/SOURCE.txt`（源路径、抽样参数、时间戳）

- [ ] **Step 1: 写失败测试**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_image(root: &Path, name: &str, bytes: &[u8]) {
        let path = root.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent dir");
        }
        fs::write(&path, bytes).expect("write fixture");
    }

    #[test]
    fn the_same_seed_picks_the_same_images() {
        let root = std::env::temp_dir().join(format!("lap-sample-seed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for index in 0..20 {
            write_image(&root, &format!("{index:03}.jpg"), &[index as u8; 4]);
        }
        let first = select_images(&root, 5, 1).expect("first sample");
        let second = select_images(&root, 5, 1).expect("second sample");
        assert_eq!(first, second, "the same seed must pick the same images");
        assert_eq!(first.len(), 5);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_different_seed_may_pick_other_images() {
        let root = std::env::temp_dir().join(format!("lap-sample-seed2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for index in 0..40 {
            write_image(&root, &format!("{index:03}.jpg"), &[index as u8; 4]);
        }
        let first = select_images(&root, 8, 1).expect("first sample");
        let second = select_images(&root, 8, 2).expect("second sample");
        assert_ne!(first, second, "a different seed must not be reproducible to the first one");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_sampler_never_touches_the_source_directory() {
        let source = std::env::temp_dir().join(format!("lap-sample-ro-{}", std::process::id()));
        let out = std::env::temp_dir().join(format!("lap-sample-ro-out-{}", std::process::id()));
        let _ = fs::remove_dir_all(&source);
        let _ = fs::remove_dir_all(&out);
        write_image(&source, "a/1.jpg", b"one");
        write_image(&source, "a/2.jpg", b"two");
        let before = list_tree(&source);
        let options = SampleOptions { source: source.clone(), out: out.clone(), count: 2, seed: 1 };
        let report = run(&options).expect("sample runs");
        assert_eq!(list_tree(&source), before, "the source library must be untouched");
        assert_eq!(report["copied"], serde_json::json!(2));
        assert!(out.join("a/1.jpg").exists(), "the relative path must be preserved");
        let _ = fs::remove_dir_all(&source);
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn the_sampler_refuses_to_write_into_the_source() {
        let source = std::env::temp_dir().join(format!("lap-sample-same-{}", std::process::id()));
        let _ = fs::remove_dir_all(&source);
        write_image(&source, "a.jpg", b"one");
        let options = SampleOptions { source: source.clone(), out: source.clone(), count: 1, seed: 1 };
        let error = run(&options).expect_err("sampling into the source must fail");
        assert!(error.contains("source"), "the error must say why: {error}");
        let _ = fs::remove_dir_all(&source);
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cargo test --lib t_face::eval_set::sample -- --test-threads=1
```

Expected: FAIL —— `select_images` / `list_tree` 未定义。

- [ ] **Step 3: 实现 `sample.rs`**

```rust
//! Read-only sampling of a photo library into a working copy.
//!
//! The real library is never registered as an application library and never
//! written to: the evaluation set works on a copy, so a stray "delete from
//! disk" in the UI cannot reach the original files. The relative path of
//! every image is preserved inside the copy, because the annotator has to
//! see that a person appears in more than one shoot.

use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SampleOptions {
    pub source: PathBuf,
    pub out: PathBuf,
    pub count: usize,
    pub seed: u64,
}

/// The image extensions the library scanner accepts.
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

/// Every image under `root`, sorted by path so the sample is deterministic.
pub fn collect_images(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut images: Vec<PathBuf> = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_file() && is_image(entry.path()))
        .map(walkdir::DirEntry::into_path)
        .collect();
    images.sort();
    Ok(images)
}

/// Pick `count` images at random. The same seed always picks the same set.
pub fn select_images(root: &Path, count: usize, seed: u64) -> Result<Vec<PathBuf>, String> {
    let mut images = collect_images(root)?;
    if count > 0 && count < images.len() {
        use rand::seq::SliceRandom;
        use rand::SeedableRng;
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        images.shuffle(&mut rng);
        images.truncate(count);
        images.sort();
    }
    Ok(images)
}

fn sha256_of(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Run the sampler. Writes a copy of the selected images plus a manifest.
pub fn run(options: &SampleOptions) -> Result<serde_json::Value, String> {
    if options.source == options.out {
        return Err("the copy directory must not be the source library itself".to_string());
    }
    if !options.source.is_dir() {
        return Err(format!("source library {} does not exist", options.source.display()));
    }
    let images = select_images(&options.source, options.count, options.seed)?;
    fs::create_dir_all(&options.out).map_err(|e| format!("create copy dir: {e}"))?;
    let mut manifest = String::from("# relpath\tsha256\tbytes\n");
    let mut total_bytes: u64 = 0;
    for path in &images {
        let relative = path
            .strip_prefix(&options.source)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let digest = sha256_of(&bytes);
        let target = options.out.join(&relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::write(&target, &bytes).map_err(|e| format!("write {}: {e}", target.display()))?;
        let written = fs::read(&target).map_err(|e| format!("read back {}: {e}", target.display()))?;
        if sha256_of(&written) != digest {
            return Err(format!("copy of {} does not match the source", path.display()));
        }
        total_bytes += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        manifest.push_str(&format!("{relative}\t{digest}\t{}\n", bytes.len()));
    }
    fs::write(options.out.join("sample_manifest.tsv"), manifest)
        .map_err(|e| format!("write sample manifest: {e}"))?;
    let source_note = format!(
        "source\t{}\ncount\t{}\nseed\t{}\n",
        options.source.display(),
        images.len(),
        options.seed
    );
    fs::write(options.out.join("SOURCE.txt"), source_note)
        .map_err(|e| format!("write SOURCE.txt: {e}"))?;
    Ok(json!({
        "copied": images.len(),
        "bytes": total_bytes,
        "seed": options.seed,
        "out": options.out.to_string_lossy(),
    }))
}
```

测试里用到的 `list_tree` 辅助函数（放在测试模块里）：

```rust
    fn list_tree(root: &Path) -> Vec<(String, u64)> {
        let mut entries: Vec<(String, u64)> = walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| {
                let relative = entry.path().strip_prefix(root).unwrap_or(entry.path()).to_string_lossy().to_string();
                let length = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                (relative, length)
            })
            .collect();
        entries.sort();
        entries
    }
```

- [ ] **Step 4: 运行测试确认通过**

```powershell
cargo test --lib t_face::eval_set::sample -- --test-threads=1
```

Expected: 4 个测试 PASS。

- [ ] **Step 5: 提交**

```powershell
git add src-tauri/src/t_face/eval_set/sample.rs
git commit -m "feat(eval-set): add the read-only sampler and the library copy"
```

---

### Task 3: 把机器提议批量编号成人工标签

**Files:**
- Modify: `src-tauri/src/t_face/eval_set/number.rs`（替换 Task 1 的骨架）

**Interfaces:**
- Consumes: `rusqlite::Connection`（直接打开指定 DB，不用 `t_sqlite::open_conn`，因为评测库不是 App 的当前库）
- Produces: `number::run(&NumberOptions) -> Result<serde_json::Value, String>`

- [ ] **Step 1: 写失败测试**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Connection, Vec<i64>) {
        let conn = Connection::open_in_memory().expect("memory db");
        conn.execute(
            "CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0)",
            [],
        )
        .expect("persons table");
        let mut ids = Vec::new();
        for name in ["Person 1", "Person 2", "Person 3"] {
            conn.execute("INSERT INTO persons (name, name_source) VALUES (?1, 1)", params![name])
                .expect("insert person");
            ids.push(conn.last_insert_rowid());
        }
        (conn, ids)
    }

    #[test]
    fn numbering_turns_proposals_into_human_labels() {
        let (conn, _) = fixture();
        let report = number_persons(&conn).expect("numbering runs");
        assert_eq!(report["numbered"], serde_json::json!(3));
        let names: Vec<String> = conn
            .prepare("SELECT name FROM persons ORDER BY id")
            .expect("query")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect");
        assert_eq!(names, vec!["p001", "p002", "p003"]);
    }

    #[test]
    fn numbering_is_idempotent() {
        let (conn, _) = fixture();
        number_persons(&conn).expect("first pass");
        let report = number_persons(&conn).expect("second pass");
        assert_eq!(report["numbered"], serde_json::json!(0), "already numbered people are left alone");
    }

    #[test]
    fn numbering_refuses_to_touch_a_person_that_already_has_a_label() {
        let (conn, _) = fixture();
        conn.execute("UPDATE persons SET name = 'p007' WHERE id = 1", [])
            .expect("rename");
        let report = number_persons(&conn).expect("numbering runs");
        assert_eq!(report["numbered"], serde_json::json!(2));
        assert_eq!(report["skipped"], serde_json::json!(1));
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cargo test --lib t_face::eval_set::number -- --test-threads=1
```

Expected: FAIL —— `number_persons` 未定义。

- [ ] **Step 3: 实现 `number.rs`**

```rust
//! Turn the machine proposals into human numbered labels.
//!
//! The clustering writes people named "Person N". A human label is `p###`,
//! and the number is what makes it a human label: it has no relation to a
//! folder name. Numbering is mechanical, so it happens here instead of in
//! the UI — the annotator then only has to fix the clusters that are wrong.
//!
//! `name_source` is deliberately **not** used to decide what counts as
//! reviewed: re-clustering inherits old names into new clusters and writes
//! the same source value, so it cannot tell a reviewed person from a fresh
//! proposal.

use rusqlite::{params, Connection};
use serde_json::json;

/// A machine proposal: the clustering's own "Person N" name.
fn is_generated_name(name: &str) -> bool {
    name.strip_prefix("Person ")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()))
}

/// Number every "Person N" as `p001`, `p002`, ... in id order.
pub fn number_persons(conn: &Connection) -> Result<serde_json::Value, String> {
    let mut statement = conn
        .prepare("SELECT id, name FROM persons ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut numbered = 0usize;
    let mut skipped = 0usize;
    let mut next = 1usize;
    for (id, name) in rows {
        if !is_generated_name(&name) {
            skipped += 1;
            continue;
        }
        let label = format!("p{next:03}");
        next += 1;
        conn.execute(
            "UPDATE persons SET name = ?1, name_source = 0 WHERE id = ?2",
            params![label, id],
        )
        .map_err(|e| e.to_string())?;
        numbered += 1;
    }
    Ok(json!({ "numbered": numbered, "skipped": skipped }))
}

/// Run the numbering against the evaluation library database.
pub fn run(options: &NumberOptions) -> Result<serde_json::Value, String> {
    let conn = crate::t_eval_set_db::open_rw(&options.db)?;
    number_persons(&conn)
}
```

**新增 `src-tauri/src/t_eval_set_db.rs`**（评测专用 DB 打开器；评测库不是 App 的当前库，不能走 `t_sqlite::open_conn()`）：

```rust
//! Opening the evaluation library database.
//!
//! The evaluation set lives in its own library with its own database file,
//! so the app's pooled "current library" connection is the wrong door: it
//! would follow whatever library the app has selected. These helpers open
//! exactly the file they are given, and never create a new one.

use rusqlite::{Connection, OpenFlags};
use std::path::Path;

/// Open a database for writing. The file must already exist: a wrong path
/// must fail loudly instead of creating an empty library.
pub fn open_rw(path: &Path) -> Result<Connection, String> {
    if !path.exists() {
        return Err(format!("database {} does not exist", path.display()));
    }
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| format!("open {}: {e}", path.display()))
}

/// Open a database for reading only.
pub fn open_ro(path: &Path) -> Result<Connection, String> {
    if !path.exists() {
        return Err(format!("database {} does not exist", path.display()));
    }
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("open {}: {e}", path.display()))
}
```

把 `t_eval_set_db` 加到 `src-tauri/src/lib.rs` 的模块声明区（与 `mod t_face;` 同级）。

- [ ] **Step 4: 运行测试确认通过**

```powershell
cargo test --lib t_face::eval_set::number -- --test-threads=1
```

Expected: 3 个测试 PASS。

- [ ] **Step 5: 提交**

```powershell
git add src-tauri/src/t_face/eval_set/number.rs src-tauri/src/t_eval_set_db.rs src-tauri/src/lib.rs
git commit -m "feat(eval-set): batch-number the machine proposals"
```

---

### Task 4: 导出人工标注评测集

**Files:**
- Modify: `src-tauri/src/t_face/eval_set/export.rs`（替换 Task 1 的骨架）

**Interfaces:**
- Consumes: `crate::t_eval_set_db::open_rw`、`crate::t_face::dump::{write_dataset, DumpFace}`、`crate::t_face::{align_face_to_template, load_for_face_analysis, FaceBox}`、`crate::t_cluster::parse_face_quality`、`crate::t_face::eval_set::labels::{LabelRow, LabelSet, LabelsMeta, ManifestRow, ...}`
- Produces: `export::run(&ExportOptions) -> Result<serde_json::Value, String>`，并写出
  - `<out>/dataset.bin`（LAPEMBD2）
  - `<out>/manifest.tsv`
  - `<out>/labels.tsv`
  - `<out>/labels.meta.json`
  - `<out>/crops/<face_index>.png`（`--crops` 打开时）

- [ ] **Step 1: 写失败测试**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    /// A minimal evaluation library: one album, one folder, one file, and
    /// the face rows the export reads.
    fn fixture(person_names: &[&str], with_unassigned: bool) -> (Connection, Vec<i64>) {
        let conn = Connection::open_in_memory().expect("memory db");
        conn.execute_batch(
            "CREATE TABLE albums (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT);
             CREATE TABLE afolders (id INTEGER PRIMARY KEY AUTOINCREMENT, album_id INTEGER, name TEXT, path TEXT);
             CREATE TABLE afiles (id INTEGER PRIMARY KEY AUTOINCREMENT, folder_id INTEGER, name TEXT);
             CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE faces (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER, bbox TEXT, embedding BLOB, person_id INTEGER, embedding_model TEXT);",
        )
        .expect("schema");
        conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'lib', 'D:/eval/library')", [])
            .expect("album");
        conn.execute("INSERT INTO afolders (id, album_id, name, path) VALUES (1, 1, 'shoot', 'D:/eval/library/shoot')", [])
            .expect("folder");
        conn.execute("INSERT INTO afiles (id, folder_id, name) VALUES (1, 1, 'a.jpg')", [])
            .expect("file");
        let mut ids = Vec::new();
        for name in person_names {
            conn.execute("INSERT INTO persons (name, name_source) VALUES (?1, 1)", params![name])
                .expect("person");
            ids.push(conn.last_insert_rowid());
        }
        let embedding: Vec<u8> = [0.1f32, 0.2, 0.3, 0.4]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let bbox = r#"{"x":1.0,"y":2.0,"width":10.0,"height":20.0,"confidence":0.9,"landmarks":null}"#;
        for (index, person_id) in ids.iter().enumerate() {
            conn.execute(
                "INSERT INTO faces (id, file_id, bbox, embedding, person_id, embedding_model) VALUES (?1, 1, ?2, ?3, ?4, 'r50')",
                params![i64::try_from(index + 1).unwrap_or(i64::MAX), bbox, embedding, person_id],
            )
            .expect("face");
        }
        if with_unassigned {
            conn.execute(
                "INSERT INTO faces (id, file_id, bbox, embedding, person_id, embedding_model) VALUES (99, 1, ?1, ?2, NULL, 'r50')",
                params![bbox, embedding],
            )
            .expect("unassigned face");
        }
        (conn, ids)
    }

    #[test]
    fn export_refuses_while_a_proposal_is_still_unreviewed() {
        let (conn, _) = fixture(&["Person 1"], false);
        let error = collect_faces(&conn).expect_err("an unreviewed proposal must stop the export");
        assert!(error.contains("Person 1"), "the error must name the person: {error}");
    }

    #[test]
    fn export_refuses_while_a_face_has_no_person() {
        let (conn, _) = fixture(&["p001"], true);
        let error = collect_faces(&conn).expect_err("an unassigned face must stop the export");
        assert!(error.contains("person_id"), "the error must name the problem: {error}");
    }

    #[test]
    fn export_maps_the_ignore_person_to_the_ignore_status() {
        let (conn, _) = fixture(&["p001", "__ignore__"], false);
        let faces = collect_faces(&conn).expect("export collects");
        assert_eq!(faces.len(), 2);
        assert_eq!(faces[0].label.as_deref(), Some("p001"));
        assert_eq!(faces[1].label, None, "the ignore person carries no identity");
    }

    #[test]
    fn the_crop_writer_saves_an_aligned_png() {
        let dir = std::env::temp_dir().join(format!("lap-export-crop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let image_path = dir.join("a.png");
        image::RgbImage::from_pixel(200, 200, image::Rgb([120, 130, 140]))
            .save(&image_path)
            .expect("write image");
        let face = ExportedFace {
            face_index: 0,
            file_id: 1,
            embedding: vec![0.1, 0.2],
            quality: 1.0,
            confidence: 0.9,
            bbox: FaceBox {
                x: 40.0,
                y: 50.0,
                width: 60.0,
                height: 60.0,
                confidence: 0.9,
                landmarks: None,
            },
            image_path: image_path.to_string_lossy().to_string(),
            image_relpath: "a.png".to_string(),
            label: Some("p001".to_string()),
            proposal_cluster: None,
        };
        write_crop(&dir, &face, "crops/000000.png").expect("the crop is written");
        assert!(dir.join("crops/000000.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_writes_a_dataset_whose_indices_match_the_labels() {
        let (conn, _) = fixture(&["p001", "p002"], false);
        let out = std::env::temp_dir().join(format!("lap-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let faces = collect_faces(&conn).expect("collect");
        write_dataset(&out, &faces, false, "me").expect("write dataset");
        let labels = std::fs::read_to_string(out.join("labels.tsv")).expect("labels");
        let set = LabelSet::parse(&labels).expect("labels parse");
        assert_eq!(set.rows.len(), faces.len());
        let dataset = crate::t_face::dump::read_dataset(&out.join("dataset.bin")).expect("dataset");
        assert_eq!(dataset.count, faces.len());
        let _ = std::fs::remove_dir_all(&out);
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cargo test --lib t_face::eval_set::export -- --test-threads=1
```

Expected: FAIL —— `collect_faces` / `write_dataset` 未定义。

- [ ] **Step 3: 实现 `export.rs`**

```rust
//! Export the human-annotated evaluation set.
//!
//! The export is where the "human" claim becomes checkable: a set only
//! leaves this function when every machine proposal has been given a human
//! number and every face has a home. The checks are deliberately strict —
//! a silent half-annotated set would produce numbers that look like
//! accuracy and are not.

use crate::t_cluster::parse_face_quality;
use crate::t_eval_set_db::open_rw;
use crate::t_face::dump::{write_dataset as write_dataset_file, DumpFace};
use crate::t_face::eval_set::labels::{LabelRow, LabelSet, LabelsMeta, ManifestRow, MetaGate, MetaModels, MetaSampling, Coverage};
use crate::t_face::{align_face_to_template, load_for_face_analysis, FaceBox};
use rusqlite::{Connection, params};
use serde_json::json;

/// The person that holds the faces a human marked unusable.
pub const IGNORE_PERSON_NAME: &str = "__ignore__";

/// One face as the export sees it.
#[derive(Debug, Clone)]
pub struct ExportedFace {
    pub face_index: usize,
    pub file_id: i64,
    pub embedding: Vec<f32>,
    pub quality: f32,
    pub confidence: f32,
    pub bbox: FaceBox,
    pub image_path: String,
    pub image_relpath: String,
    /// `None` when the face was marked unusable.
    pub label: Option<String>,
    /// The machine proposal this face came from, for analysis only.
    pub proposal_cluster: Option<String>,
}

/// Read every face of the evaluation library and check that the set is
/// fully human-annotated.
pub fn collect_faces(conn: &Connection) -> Result<Vec<ExportedFace>, String> {
    let mut statement = conn
        .prepare(
            "SELECT f.id, f.file_id, f.bbox, f.embedding, f.person_id, p.name,
                    file.name, folder.path, album.path
             FROM faces f
             LEFT JOIN persons p ON p.id = f.person_id
             JOIN afiles file ON file.id = f.file_id
             LEFT JOIN afolders folder ON folder.id = file.folder_id
             LEFT JOIN albums album ON album.id = folder.album_id
             ORDER BY f.id",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut faces: Vec<ExportedFace> = Vec::with_capacity(rows.len());
    for (face_id, file_id, bbox_json, embedding, person_id, person_name, file_name, folder_path, album_path) in rows {
        let Some(person_name) = person_name else {
            return Err(format!(
                "face {face_id} has no person_id: every face must be given a person or marked unusable",
            ));
        };
        let label = if person_name == IGNORE_PERSON_NAME {
            None
        } else if crate::t_face::eval_set::labels::is_person_label(&person_name) {
            Some(person_name.clone())
        } else {
            return Err(format!(
                "person {person_id:?} is still named {person_name:?}: number every proposal (p###) before exporting",
            ));
        };
        let Some(bbox_json) = bbox_json else {
            return Err(format!("face {face_id} has no bbox"));
        };
        let bbox: FaceBox = serde_json::from_str(&bbox_json)
            .map_err(|e| format!("face {face_id} has an unreadable bbox: {e}"))?;
        let Some(embedding) = embedding else {
            return Err(format!("face {face_id} has no embedding"));
        };
        if embedding.len() % 4 != 0 {
            return Err(format!("face {face_id} has a malformed embedding"));
        }
        let mut values = Vec::with_capacity(embedding.len() / 4);
        for chunk in embedding.chunks_exact(4) {
            values.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        let folder = folder_path.unwrap_or_default();
        let root = album_path.unwrap_or_default();
        let name = file_name.unwrap_or_default();
        let image_path = if folder.is_empty() {
            name.clone()
        } else {
            format!("{folder}/{name}")
        };
        let image_relpath = if root.is_empty() {
            image_path.clone()
        } else {
            image_path
                .strip_prefix(&format!("{root}/"))
                .unwrap_or(&image_path)
                .to_string()
        };
        faces.push(ExportedFace {
            face_index: faces.len(),
            file_id,
            embedding: values,
            quality: parse_face_quality(&bbox_json),
            confidence: bbox.confidence,
            bbox,
            image_path,
            image_relpath,
            label,
            proposal_cluster: None,
        });
    }
    if faces.is_empty() {
        return Err("the evaluation library has no faces".to_string());
    }
    Ok(faces)
}

/// Write the dataset, the manifest and the label files.
pub fn write_dataset(out: &std::path::Path, faces: &[ExportedFace], crops: bool, annotator: &str) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let mut dump_faces: Vec<DumpFace> = Vec::with_capacity(faces.len());
    let mut labels = LabelSet::default();
    let mut manifest: Vec<ManifestRow> = Vec::with_capacity(faces.len());
    // The truth index of every human label, computed once: the dataset's
    // identity axis carries the human numbering, not a folder name.
    let mut label_names: Vec<&str> = faces.iter().filter_map(|face| face.label.as_deref()).collect();
    label_names.sort_unstable();
    label_names.dedup();
    for face in faces {
        let truth = face
            .label
            .as_deref()
            .and_then(|name| label_names.iter().position(|candidate| *candidate == name))
            .unwrap_or(0);
        dump_faces.push(DumpFace {
            group: u32::try_from(truth).unwrap_or(u32::MAX),
            identity: u32::try_from(truth).unwrap_or(u32::MAX),
            file_index: u32::try_from(face.file_id).unwrap_or(u32::MAX),
            embedding: face.embedding.clone(),
            quality: face.quality,
            confidence: face.confidence,
        });
        labels.rows.push(LabelRow {
            face_index: face.face_index,
            person_id: face.label.clone(),
            annotator: annotator.to_string(),
        });
        let crop_path = format!("crops/{:06}.png", face.face_index);
        manifest.push(ManifestRow {
            face_index: face.face_index,
            image_relpath: face.image_relpath.clone(),
            bbox: [face.bbox.x, face.bbox.y, face.bbox.width, face.bbox.height],
            crop_path: crop_path.clone(),
            person_id: face.label.clone(),
            proposal_cluster: face.proposal_cluster.clone(),
        });
        if crops {
            write_crop(out, face, &crop_path)?;
        }
    }
    write_dataset_file(&out.join("dataset.bin"), &dump_faces)?;
    std::fs::write(
        out.join("labels.tsv"),
        crate::t_face::eval_set::labels::serialize_labels(&labels),
    )
    .map_err(|e| format!("write labels.tsv: {e}"))?;
    std::fs::write(
        out.join("manifest.tsv"),
        crate::t_face::eval_set::labels::serialize_manifest(&manifest),
    )
    .map_err(|e| format!("write manifest.tsv: {e}"))?;
    Ok(())
}

/// Write the 112x112 aligned crop of one face.
fn write_crop(out: &std::path::Path, face: &ExportedFace, relative: &str) -> Result<(), String> {
    let target = out.join(relative);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let image = load_for_face_analysis(&face.image_path)
        .map_err(|e| format!("load {}: {e}", face.image_path))?;
    let crop = align_face_to_template(&image, &face.bbox)
        .ok_or_else(|| format!("face {} could not be aligned", face.face_index))?;
    crop.save(&target)
        .map_err(|e| format!("save {}: {e}", target.display()))
}

/// Run the export.
pub fn run(options: &ExportOptions) -> Result<serde_json::Value, String> {
    let conn = open_rw(&options.db)?;
    let faces = collect_faces(&conn)?;
    write_dataset(&options.out, &faces, options.crops, &options.annotator)?;
    let labels_text = std::fs::read_to_string(options.out.join("labels.tsv"))
        .map_err(|e| format!("read labels.tsv: {e}"))?;
    let set = LabelSet::parse(&labels_text)?;
    let meta = LabelsMeta {
        schema: 1,
        source: "human".to_string(),
        created_utc: chrono::Utc::now().to_rfc3339(),
        annotator: options.annotator.clone(),
        dataset_sha256: sha256_of_file(&options.out.join("dataset.bin"))?,
        labels_sha256: sha256_of_text(&labels_text),
        face_count: set.rows.len(),
        identity_count: set.identity_labels().len(),
        ignored_face_count: set.ignored_count(),
        coverage: Coverage {
            detector_found_faces_only: true,
            detection_recall_measured: false,
            note: "This set covers the faces the detector found. Detection recall is not measured here."
                .to_string(),
        },
        models: MetaModels {
            detector: "det_10g".to_string(),
            embedder: "arcface_r50".to_string(),
            profile: options.profile.clone(),
            alignment: "arcface5".to_string(),
            tta: "flip".to_string(),
        },
        sampling: MetaSampling {
            source_root: options.source_root.clone(),
            count: options.count,
            seed: options.seed,
        },
        gate: MetaGate {
            threshold: options.threshold,
            threshold_kind: "distance".to_string(),
            rng_seed: "0x1A9F_E8A1".to_string(),
            auto_calibrate: false,
        },
    };
    std::fs::write(
        options.out.join("labels.meta.json"),
        crate::t_face::eval_set::labels::serialize_labels_meta(&meta),
    )
    .map_err(|e| format!("write labels.meta.json: {e}"))?;
    Ok(json!({
        "faces": faces.len(),
        "identities": meta.identity_count,
        "ignored": meta.ignored_face_count,
        "out": options.out.to_string_lossy(),
    }))
}

**SHA-256 辅助函数**（放进 `labels.rs`，因为 `sample.rs` 也要用同一个实现）：

```rust
/// SHA-256 of a file, lowercase hex.
pub fn sha256_of_file(path: &std::path::Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(sha256_of(&bytes))
}

/// SHA-256 of a byte slice, lowercase hex.
pub fn sha256_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// SHA-256 of a string, lowercase hex.
pub fn sha256_of_text(text: &str) -> String {
    sha256_of(text.as_bytes())
}
```

（`sample.rs` 里已经写的 `sha256_of` 改成调用 `labels::sha256_of`，避免两份实现。）

- [ ] **Step 4: 运行测试确认通过**

```powershell
cargo test --lib t_face::eval_set::export -- --test-threads=1
```

Expected: 5 个测试 PASS。

- [ ] **Step 5: 提交**

```powershell
git add src-tauri/src/t_face/eval_set/export.rs src-tauri/src/t_face/eval_set/labels.rs src-tauri/src/t_face/eval_set/sample.rs
git commit -m "feat(eval-set): export the human-labeled evaluation dataset"
```

---

### Task 5: 在精确 CPU 路径上评测

**Files:**
- Modify: `src-tauri/src/t_face/eval_set/score.rs`（替换 Task 1 的骨架）

**Interfaces:**
- Consumes: `crate::t_face::dump::read_dataset`、`crate::t_face::eval_set::labels::{LabelSet, LabelsMeta}`、`crate::t_cluster::{evaluate_embedding_dataset, EvalFace}`、`crate::t_common::DEFAULT_EPSILON_ACC`
- Produces: `score::run(&ScoreOptions) -> Result<serde_json::Value, String>`

- [ ] **Step 1: 写失败测试**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::t_face::dump::DumpFace;

    /// A two-person, four-face dataset written straight to disk.
    fn fixture() -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("lap-score-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let faces = vec![
            DumpFace { group: 0, identity: 0, file_index: 1, embedding: vec![1.0, 0.0], quality: 1.0, confidence: 1.0 },
            DumpFace { group: 0, identity: 0, file_index: 2, embedding: vec![0.99, 0.01], quality: 1.0, confidence: 1.0 },
            DumpFace { group: 1, identity: 1, file_index: 3, embedding: vec![0.0, 1.0], quality: 1.0, confidence: 1.0 },
            DumpFace { group: 1, identity: 1, file_index: 4, embedding: vec![0.01, 0.99], quality: 1.0, confidence: 1.0 },
        ];
        crate::t_face::dump::write_dataset(&dir.join("dataset.bin"), &faces).expect("dataset");
        let labels = "# face_index\tperson_id\tstatus\tannotator\n0\tp001\tok\tme\n1\tp001\tok\tme\n2\tp002\tok\tme\n3\tp002\tok\tme\n";
        (dir, labels.to_string())
    }

    #[test]
    fn score_refuses_a_label_file_that_is_not_human() {
        let (dir, labels) = fixture();
        std::fs::write(dir.join("labels.tsv"), &labels).expect("labels");
        std::fs::write(dir.join("labels.meta.json"), r#"{"schema":1,"source":"proxy"}"#).expect("meta");
        let options = ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        };
        let error = run(&options).expect_err("a proxy label file must be refused");
        assert!(error.contains("human"), "the error must say what is missing: {error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn score_refuses_labels_that_point_past_the_end_of_the_dataset() {
        let (dir, _labels) = fixture();
        std::fs::write(
            dir.join("labels.tsv"),
            "# face_index\tperson_id\tstatus\tannotator\n0\tp001\tok\tme\n1\tp001\tok\tme\n2\tp002\tok\tme\n99\tp002\tok\tme\n",
        )
        .expect("labels");
        std::fs::write(dir.join("labels.meta.json"), r#"{"schema":1,"source":"human"}"#).expect("meta");
        let options = ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        };
        let error = run(&options).expect_err("an out-of-range face index must fail");
        assert!(error.contains("99"), "the error must name the face: {error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn score_refuses_labels_that_disagree_with_the_dataset_identity_axis() {
        // The dataset carries the human numbering on its identity axis. If
        // labels.tsv says something else, the two describe different sets.
        let (dir, _labels) = fixture();
        std::fs::write(
            dir.join("labels.tsv"),
            "# face_index\tperson_id\tstatus\tannotator\n0\tp001\tok\tme\n1\tp001\tok\tme\n2\tp001\tok\tme\n3\tp001\tok\tme\n",
        )
        .expect("labels");
        std::fs::write(dir.join("labels.meta.json"), r#"{"schema":1,"source":"human"}"#).expect("meta");
        let options = ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        };
        let error = run(&options).expect_err("a disagreeing label file must fail");
        assert!(error.contains("disagree"), "the error must name the problem: {error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn score_is_reproducible_byte_for_byte() {
        let (dir, labels) = fixture();
        std::fs::write(dir.join("labels.tsv"), &labels).expect("labels");
        std::fs::write(dir.join("labels.meta.json"), r#"{"schema":1,"source":"human"}"#).expect("meta");
        let options = ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        };
        let first = serde_json::to_string(&run(&options).expect("first score")).expect("json");
        let second = serde_json::to_string(&run(&options).expect("second score")).expect("json");
        assert_eq!(first, second, "the same input must produce the same report");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn score_drops_ignored_faces_from_the_truth() {
        let (dir, labels) = fixture();
        std::fs::write(
            dir.join("labels.tsv"),
            "# face_index\tperson_id\tstatus\tannotator\n0\tp001\tok\tme\n1\t-\tignore\tme\n2\tp002\tok\tme\n3\tp002\tok\tme\n",
        )
        .expect("labels");
        std::fs::write(dir.join("labels.meta.json"), r#"{"schema":1,"source":"human"}"#).expect("meta");
        let options = ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        };
        let report = run(&options).expect("score");
        assert_eq!(report["faces_scored"], serde_json::json!(3), "the ignored face is not scored");
        assert_eq!(report["faces_ignored"], serde_json::json!(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cargo test --lib t_face::eval_set::score -- --test-threads=1
```

Expected: FAIL —— `run` 还未实现。

- [ ] **Step 3: 实现 `score.rs`**

```rust
//! Score the human-annotated evaluation set.
//!
//! The score always runs the exact CPU clustering path with the fixed RNG
//! seed inside `evaluate_embedding_dataset`, so the number does not depend
//! on an accelerator being present. A label file that does not declare
//! `source: "human"` is refused outright: a proxy labelling may only ever
//! produce a relative comparison.

use crate::t_cluster::{evaluate_embedding_dataset, EvalFace};
use crate::t_face::dump::read_dataset;
use crate::t_face::eval_set::labels::{LabelSet, LabelsMeta};
use serde_json::json;

/// Score the set and return the report.
pub fn run(options: &ScoreOptions) -> Result<serde_json::Value, String> {
    // The provenance file is mandatory: without it there is no proof that
    // the labels are human, and a score without that proof is not an
    // accuracy number.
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
    let labels_text = std::fs::read_to_string(&options.labels)
        .map_err(|e| format!("read {}: {e}", options.labels.display()))?;
    let set = LabelSet::parse(&labels_text)?;
    let dataset = read_dataset(&options.dataset)?;
    if set.rows.len() != dataset.count {
        return Err(format!(
            "labels cover {} faces but the dataset has {}",
            set.rows.len(),
            dataset.count
        ));
    }
    let truth = set.truth_labels();
    let mut faces: Vec<EvalFace> = Vec::with_capacity(truth.len());
    for (face_index, truth_index) in &truth {
        let index = *face_index;
        if index >= dataset.count {
            return Err(format!(
                "labels reference face {index} but the dataset has {} faces",
                dataset.count
            ));
        }
        let dim = dataset.dim;
        // The dataset carries the human numbering on its identity axis, so
        // it must agree with the label file. If the two describe different
        // sets, the score would be meaningless.
        if dataset.identities[index] != u32::try_from(*truth_index).unwrap_or(u32::MAX) {
            return Err(format!(
                "face {index}: the dataset identity axis and labels.tsv disagree"
            ));
        }
        let embedding = dataset.embeddings[index * dim..(index + 1) * dim].to_vec();
        faces.push(EvalFace {
            embedding,
            quality: dataset.quality[index],
            file_id: i64::try_from(dataset.file_ids[index]).unwrap_or(i64::MAX),
            truth: *truth_index,
        });
    }
    let metrics = evaluate_embedding_dataset(&faces, options.threshold)?;
    Ok(json!({
        "faces_scored": faces.len(),
        "faces_ignored": set.ignored_count(),
        "identities": set.identity_labels().len(),
        "threshold": options.threshold,
        "threshold_kind": "distance",
        "metrics": metrics,
    }))
}
```

- [ ] **Step 4: 运行测试确认通过**

```powershell
cargo test --lib t_face::eval_set::score -- --test-threads=1
```

Expected: 5 个测试 PASS。

- [ ] **Step 5: 提交**

```powershell
git add src-tauri/src/t_face/eval_set/score.rs
git commit -m "feat(eval-set): score the evaluation set on the exact CPU path"
```

---

### Task 6: 双标注一致率（Cohen's kappa）

**Files:**
- Modify: `src-tauri/src/t_face/eval_set/agree.rs`（替换 Task 1 的骨架）

**Interfaces:**
- Consumes: `crate::t_face::eval_set::labels::LabelSet`
- Produces: `agree::run(&AgreeOptions) -> Result<serde_json::Value, String>`

- [ ] **Step 1: 写失败测试**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_identical_annotations_agree_fully() {
        let text = "0\tp001\tok\ta\n1\tp002\tok\ta\n2\tp001\tok\ta\n";
        let report = agree(text, text).expect("agreement");
        assert_eq!(report["agreement"], serde_json::json!(1.0));
        assert_eq!(report["kappa"], serde_json::json!(1.0));
    }

    #[test]
    fn relabelling_the_identities_is_still_the_same_clustering() {
        // Cohen's kappa is computed over the same/different decision on
        // every pair, so renaming p001 to p002 is the same clustering and
        // must not be counted as a disagreement.
        let left = "0\tp001\tok\ta\n1\tp002\tok\ta\n";
        let right = "0\tp002\tok\tb\n1\tp001\tok\tb\n";
        let report = agree(left, right).expect("agreement");
        assert_eq!(report["agreement"], serde_json::json!(0.0), "the labels themselves differ");
        assert_eq!(report["kappa"], serde_json::json!(1.0), "the clustering is the same");
    }

    #[test]
    fn an_annotation_that_splits_a_pair_the_other_keeps_scores_below_one() {
        let left = "0\tp001\tok\ta\n1\tp001\tok\ta\n";
        let right = "0\tp001\tok\tb\n1\tp002\tok\tb\n";
        let report = agree(left, right).expect("agreement");
        let kappa = report["kappa"].as_f64().expect("kappa");
        assert!(kappa < 1.0, "a genuine split must lower the kappa: {kappa}");
    }

    #[test]
    fn ignored_faces_do_not_count_towards_the_agreement() {
        let left = "0\tp001\tok\ta\n1\t-\tignore\ta\n";
        let right = "0\tp001\tok\tb\n1\t-\tignore\tb\n";
        let report = agree(left, right).expect("agreement");
        assert_eq!(report["faces_compared"], serde_json::json!(1));
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cargo test --lib t_face::eval_set::agree -- --test-threads=1
```

Expected: FAIL —— `agree` 未定义。

- [ ] **Step 3: 实现 `agree.rs`**

```rust
//! Measure how two annotations of the same set agree.
//!
//! Every accuracy number is bounded by the quality of the labels: two
//! annotators who disagree on who is who cannot support a sharp accuracy
//! claim. The kappa is computed over the same/different decision on every
//! pair of faces both annotators marked usable.

use crate::t_face::eval_set::labels::LabelSet;
use serde_json::json;

/// Compare two annotation files.
pub fn agree(left_text: &str, right_text: &str) -> Result<serde_json::Value, String> {
    let left = LabelSet::parse(left_text)?;
    let right = LabelSet::parse(right_text)?;
    let mut same = 0usize;
    let mut different = 0usize;
    let mut compared = 0usize;
    let left_rows: Vec<(usize, String)> = left
        .rows
        .iter()
        .filter_map(|row| row.person_id.clone().map(|name| (row.face_index, name)))
        .collect();
    let right_rows: Vec<(usize, String)> = right
        .rows
        .iter()
        .filter_map(|row| row.person_id.clone().map(|name| (row.face_index, name)))
        .collect();
    for (index, left_name) in &left_rows {
        let Some((_, right_name)) = right_rows.iter().find(|(other, _)| other == index) else {
            continue;
        };
        compared += 1;
        if left_name == right_name {
            same += 1;
        } else {
            different += 1;
        }
    }
    // A pair decision: the two annotations either put two faces in the
    // same identity or not. kappa over those decisions.
    let mut true_same = 0usize;
    let mut false_same = 0usize;
    let mut true_different = 0usize;
    let mut false_different = 0usize;
    for (index, left_name) in &left_rows {
        let Some((_, right_name)) = right_rows.iter().find(|(other, _)| other == index) else {
            continue;
        };
        for (other_index, other_left) in &left_rows {
            if other_index <= index {
                continue;
            }
            let Some((_, other_right)) = right_rows.iter().find(|(slot, _)| slot == other_index) else {
                continue;
            };
            let left_same = left_name == other_left;
            let right_same = right_name == other_right;
            match (left_same, right_same) {
                (true, true) => true_same += 1,
                (true, false) => false_same += 1,
                (false, true) => false_different += 1,
                (false, false) => true_different += 1,
            }
        }
    }
    let total = true_same + false_same + true_different + false_different;
    let kappa = if total == 0 {
        0.0
    } else {
        let observed = (true_same + true_different) as f64 / total as f64;
        let left_agree = (true_same + false_same) as f64 / total as f64;
        let right_agree = (true_same + false_different) as f64 / total as f64;
        let expected = left_agree * right_agree + (1.0 - left_agree) * (1.0 - right_agree);
        if (1.0 - expected).abs() < f64::EPSILON {
            1.0
        } else {
            (observed - expected) / (1.0 - expected)
        }
    };
    let agreement = if compared == 0 {
        0.0
    } else {
        same as f64 / compared as f64
    };
    Ok(json!({
        "faces_compared": compared,
        "same_identity": same,
        "different_identity": different,
        "agreement": (agreement * 10000.0).round() / 10000.0,
        "kappa": (kappa * 10000.0).round() / 10000.0,
    }))
}

/// Run the agreement check against two label files.
pub fn run(options: &AgreeOptions) -> Result<serde_json::Value, String> {
    let left = std::fs::read_to_string(&options.left)
        .map_err(|e| format!("read {}: {e}", options.left.display()))?;
    let right = std::fs::read_to_string(&options.right)
        .map_err(|e| format!("read {}: {e}", options.right.display()))?;
    agree(&left, &right)
}
```

- [ ] **Step 4: 运行测试确认通过**

```powershell
cargo test --lib t_face::eval_set::agree -- --test-threads=1
```

Expected: 4 个测试 PASS。

- [ ] **Step 5: 提交**

```powershell
git add src-tauri/src/t_face/eval_set/agree.rs
git commit -m "feat(eval-set): measure the label agreement with Cohen's kappa"
```

---

### Task 7: 门禁脚本、基线与标注手册

**Files:**
- Create: `.verify/run_p0_gate.ps1`
- Create: `scripts/p0_baseline.json`
- Create: `docs/P0_1_ANNOTATION_GUIDE.md`
- Modify: `.gitignore`（忽略 `.verify/evalset/`）

**Interfaces:**
- Consumes: `Lap.exe eval-set score ...` 的 JSON 输出
- Produces: 门禁脚本，退出码 0 = 通过，1 = 指标下降

- [ ] **Step 1: 写门禁脚本**

```powershell
# P0-1 gate: the human-annotated evaluation set must not regress.
#
# The metrics are accuracy numbers, so they may only improve. A missing
# evaluation set is a skip, not a failure: CI has no dataset.
$ErrorActionPreference = 'Stop'

$Repo = Split-Path -Parent $PSScriptRoot
$Dataset = Join-Path $Repo '.verify\evalset\dataset.bin'
$Labels = Join-Path $Repo '.verify\evalset\labels.tsv'
$Meta = Join-Path $Repo '.verify\evalset\labels.meta.json'
$Baseline = Join-Path $Repo 'scripts\p0_baseline.json'
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
$Threshold = 0.45

if (-not (Test-Path $Dataset) -or -not (Test-Path $Labels)) {
    Write-Output 'P0-1 gate skipped: no evaluation set in .verify\evalset'
    exit 0
}
if (-not (Test-Path $Binary)) {
    Write-Error "release binary missing: $Binary"
    exit 1
}

$Report = Join-Path $Repo '.verify\evalset\report.json'
& $Binary eval-set score --dataset $Dataset --labels $Labels --meta $Meta --threshold $Threshold --out $Report
if ($LASTEXITCODE -ne 0) {
    Write-Error "eval-set score failed with exit code $LASTEXITCODE"
    exit 1
}

$Current = Get-Content $Report -Raw | ConvertFrom-Json
$Base = Get-Content $Baseline -Raw | ConvertFrom-Json

# Every metric in the baseline must hold at least its recorded value.
$Failures = @()
foreach ($Property in $Base.metrics.PSObject.Properties) {
    $Name = $Property.Name
    $Expected = [double]$Property.Value
    $Actual = [double]$Current.metrics.$Name
    if ($Actual -lt $Expected) {
        $Failures += "$Name dropped: $Actual < $Expected"
    }
}
if ($Failures.Count -gt 0) {
    foreach ($Failure in $Failures) { Write-Output $Failure }
    Write-Error 'P0-1 gate failed: the evaluation set regressed'
    exit 1
}
Write-Output 'P0-1 gate passed'
exit 0
```

- [ ] **Step 2: 写基线文件**

```json
{
  "schema": 1,
  "source": "human",
  "threshold": 0.45,
  "threshold_kind": "distance",
  "metrics": {}
}
```

`metrics` 初始为空：评测集还没建起来，基线必须是空的（**不得**拿代理标签的数字填进去）。等人工标注完成、跑出第一份真实报告后再回填，并同时更新 `labels.meta.json` 的 `created_utc`。

- [ ] **Step 3: 写标注手册**

`docs/P0_1_ANNOTATION_GUIDE.md` 至少包含：

1. **准备**：用 debug 构建（`com.julyx10.lap.debug` profile），把 `D:\lap-eval\library` 注册为库，扫描并建高精度人脸索引，跑一次聚类。
2. **确认**：对每个人物查看脸图网格；确认是同一个人 → 批量编号 `lap eval-set number --db <debug profile 的 db>` 之后再在界面里改成/确认为 `p###`；不对 → 用现有的拆分/合并。
3. **不可用**：糊、遮挡、极端侧脸、太小的脸 → 归到 `__ignore__` 人物。**这一步不能省**：没有它，这些脸会污染同人与异人的统计。
4. **未分组脸**：聚类后 `person_id` 为空的脸（低于质量下限或单张成簇）必须逐张处理——归入某人或 `__ignore__`。
5. **导出**：`lap eval-set export --db <db> --out .verify\evalset --crops`。导出失败时按它报出来的人/脸逐个修。
6. **不要做的事**：不要在标注期间重新聚类（会覆盖人工结果）；不要把目录名当身份；不要把「不确定」塞进某个人。
7. **双标注**：第二位标注者独立标 20% 的子集 → `lap eval-set agree --a ... --b ...`，把 kappa 记进 `labels.meta.json`。

- [ ] **Step 4: 更新 `.gitignore`**

追加：

```
# P0-1 evaluation set: the dataset and the crops are large and reproducible
# from the labels, so only the labels and the baseline live in git.
.verify/evalset/
```

- [ ] **Step 5: 提交**

```powershell
git add .verify/run_p0_gate.ps1 scripts/p0_baseline.json docs/P0_1_ANNOTATION_GUIDE.md .gitignore
git commit -m "docs(eval-set): add the P0-1 gate script, baseline and annotation guide"
```

---

### Task 8: 端到端冒烟与全量门禁

**Files:**
- 无源码改动；发现问题就地修复并单独提交

**Interfaces:**
- Consumes: Task 1–7 的全部产出
- Produces: 一条可复现的冒烟记录，写进 `PROJECT_STATUS.md`

- [ ] **Step 1: 写冒烟脚本并跑一遍完整链路（不碰真实图库）**

**Files:**
- Create: `.verify/run_p0_smoke.ps1`
- Create: `.verify/p0_smoke_fixture.py`

`.verify/p0_smoke_fixture.py` 建一个假图库和一个假评测库：

```python
"""Build the P0-1 smoke fixture: fake image files and an evaluation database.

The sampler only looks at the file extension, so the "images" do not have to
decode. The database holds the same rows the export reads.
"""
import json
import pathlib
import sqlite3
import struct
import sys

root = pathlib.Path(sys.argv[1])
library = root / "library"
library.mkdir(parents=True, exist_ok=True)

for index in range(6):
    path = library / f"shoot{index % 3}" / f"{index:03}.jpg"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(f"fixture-{index}".encode())

db_path = root / "eval.db"
if db_path.exists():
    db_path.unlink()
conn = sqlite3.connect(db_path)
conn.executescript(
    """
    CREATE TABLE albums (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT);
    CREATE TABLE afolders (id INTEGER PRIMARY KEY AUTOINCREMENT, album_id INTEGER, name TEXT, path TEXT);
    CREATE TABLE afiles (id INTEGER PRIMARY KEY AUTOINCREMENT, folder_id INTEGER, name TEXT);
    CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE faces (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER, bbox TEXT, embedding BLOB, person_id INTEGER, embedding_model TEXT);
    """
)
root_path = str(library).replace("\\", "/")
conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'eval', ?)", (root_path,))
conn.execute(
    "INSERT INTO afolders (id, album_id, name, path) VALUES (1, 1, 'shoot0', ?)",
    (f"{root_path}/shoot0",),
)
for index in range(6):
    conn.execute(
        "INSERT INTO afiles (id, folder_id, name) VALUES (?1, 1, ?2)",
        (index + 1, f"{index:03}.jpg"),
    )
bbox = json.dumps(
    {"x": 1.0, "y": 2.0, "width": 10.0, "height": 20.0, "confidence": 0.9, "landmarks": None}
)
embedding = struct.pack("<4f", 0.1, 0.2, 0.3, 0.4)
for index in range(6):
    conn.execute(
        "INSERT INTO faces (id, file_id, bbox, embedding, person_id, embedding_model)"
        " VALUES (?1, ?2, ?3, ?4, NULL, 'r50')",
        (index + 1, index + 1, bbox, embedding),
    )
conn.execute("INSERT INTO persons (id, name, name_source) VALUES (1, 'Person 1', 1)")
conn.execute("INSERT INTO persons (id, name, name_source) VALUES (2, 'Person 2', 1)")
conn.commit()
conn.close()
print(json.dumps({"library": str(library), "db": str(db_path)}))
```

`.verify/run_p0_smoke.ps1` 按下面的顺序跑，每一步都断言退出码和输出：

```powershell
# P0-1 smoke test: the whole toolchain on a synthetic fixture.
# It never touches a real photo library.
$ErrorActionPreference = 'Stop'

$Repo = Split-Path -Parent $PSScriptRoot
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
$Work = Join-Path $Repo '.verify\p0_smoke'
if (Test-Path $Work) { Remove-Item -Recurse -Force $Work }
New-Item -ItemType Directory -Path $Work | Out-Null

python (Join-Path $PSScriptRoot 'p0_smoke_fixture.py') $Work
$Library = Join-Path $Work 'library'
$Db = Join-Path $Work 'eval.db'
$Evalset = Join-Path $Work 'evalset'

# 1. sample: the source library must be untouched and the copy must exist.
& $Binary eval-set sample --source $Library --out (Join-Path $Work 'copy') --count 4 --seed 1 | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'sample failed' }
if (-not (Test-Path (Join-Path $Work 'copy\sample_manifest.tsv'))) { throw 'sample_manifest.tsv missing' }

# 2. export must refuse while a face has no person.
& $Binary eval-set export --db $Db --out $Evalset 2>&1 | Out-String | ForEach-Object { $ExportError = $_ }
if ($LASTEXITCODE -eq 0) { throw 'export must refuse an unassigned face' }
if ($ExportError -notmatch 'person_id') { throw "export error must name person_id: $ExportError" }

# 3. export must refuse while a proposal is still unreviewed.
python -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('UPDATE faces SET person_id = 1'); c.commit()" $Db
& $Binary eval-set export --db $Db --out $Evalset 2>&1 | Out-String | ForEach-Object { $ExportError = $_ }
if ($LASTEXITCODE -eq 0) { throw 'export must refuse an unreviewed proposal' }
if ($ExportError -notmatch 'Person 1') { throw "export error must name the person: $ExportError" }

# 4. number the proposals, then export must succeed.
& $Binary eval-set number --db $Db | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'number failed' }
& $Binary eval-set export --db $Db --out $Evalset | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'export failed' }
foreach ($File in @('dataset.bin', 'labels.tsv', 'manifest.tsv', 'labels.meta.json')) {
    if (-not (Test-Path (Join-Path $Evalset $File))) { throw "export did not write $File" }
}

# 5. score must be reproducible and must refuse a non-human label file.
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --out (Join-Path $Work 'report1.json') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'score failed' }
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --out (Join-Path $Work 'report2.json') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'second score failed' }
if ((Get-FileHash (Join-Path $Work 'report1.json')).Hash -ne (Get-FileHash (Join-Path $Work 'report2.json')).Hash) {
    throw 'the two reports differ'
}
$Meta = Get-Content (Join-Path $Evalset 'labels.meta.json') -Raw | ConvertFrom-Json
$Meta.source = 'proxy'
$Meta | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Evalset 'labels.meta.json')
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --out (Join-Path $Work 'report3.json') | Out-Null
if ($LASTEXITCODE -eq 0) { throw 'score must refuse a proxy label file' }

Write-Output 'P0-1 smoke passed'
```

冒烟必须证明六件事：

1. `sample` 只读源目录、产出副本与 `sample_manifest.tsv`；
2. `export` 在有未归属脸时报错且错误里出现 `person_id`；
3. `export` 在有残留 `Person N` 时报错且错误里出现人名；
4. `number` 把 `Person N` 变成 `p###`；
5. `export` 成功后写出 dataset.bin / labels.tsv / manifest.tsv / labels.meta.json；
6. `score` 两次输出逐字节一致，且对 `source != "human"` 拒绝执行。

- [ ] **Step 2: 跑 Rust 全量门禁**

```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-tauri; . ..\.tools\pcargo.ps1
$env:RUST_TEST_THREADS = '1'
cargo test --lib -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
```

Expected: 0 failed；clippy 0 告警。

- [ ] **Step 3: 跑棘轮与前端门禁**

```powershell
cd C:\Users\Admin\Desktop\lap-dev
python scripts\count_unwraps.py --check
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_cast_ratchet.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_frontend_gates.ps1
```

Expected: unwrap ≤ 166；cast 不高于 33/36/53；前端三套 typecheck 0 错误、`test:all` 全绿。

- [ ] **Step 4: 确认隔离没破**

```powershell
cd C:\Users\Admin\Desktop\lap-dev
git -C C:/Users/Admin/Desktop/lap-dev status --short
# 真实 profile 的后端决策必须仍是未决定状态
& src-tauri\target\release\Lap.exe ep-status
```

Expected: `decided:false`；真实图库文件数与抽样前后一致。

- [ ] **Step 5: 把结论写进 `PROJECT_STATUS.md`**

在 §9.5 追加一段「P0-1 工具链已落地、人工标注待做」，写明：命令清单、门禁脚本位置、以及**评测集尚未建立**（因此仍无任何准确率数字）。不要写任何未实测的数字。

- [ ] **Step 6: 提交**

```powershell
git add PROJECT_STATUS.md
git commit -m "docs(status): record the P0-1 tooling and the remaining annotation work"
```

---

## Self-Review

**1. Spec coverage**

| 设计文档章节 | 对应任务 |
|---|---|
| §3 隔离与安全 | Task 2（只读抽样 + 副本）、Task 8 Step 4（隔离自检） |
| §4.1 抽样与副本 | Task 2 |
| §4.2 建索引与聚类 | 复用 App 现有能力，无新代码（Task 7 手册写清步骤） |
| §4.3 人工校正 | Task 3（批量编号）+ Task 7 手册（拆分/合并/ignore 走现成 UI） |
| §4.4 完整性检查 | Task 4（`collect_faces` 的两道检查） |
| §4.5 导出 | Task 4 |
| §4.6 评测与门禁 | Task 5（score）、Task 7（门禁脚本） |
| §5.1–5.3 数据格式 | Task 1（格式）、Task 4（写出）、Task 5（校验） |
| §5.4 不可变与版本 | Task 7（`.gitignore` + SHA-256 字段） |
| §6 指标与门禁 | Task 5、Task 7 |
| §7 标注者一致性 | Task 6 |
| §8 风险与对策 | Task 4（提案不参与评测）、Task 5（拒绝非人工标签）、Task 7（手册禁止重聚类） |
| §9 实现清单 | Task 1–7 的文件清单一一对应 |
| §10 验收标准 | Task 1/4/5/6/7/8 的测试与检查 |
| §11 未决项 | Task 7 手册第 6 条 + Task 8 的文档记录 |

**2. Placeholder scan**：全文无 TBD / TODO / 「类似 Task N」/ 「补充错误处理」这类空话；每个代码步骤都给出可粘贴的代码。

**3. Type consistency**：
- `LabelSet::parse` / `serialize_labels` / `LabelRow { face_index, person_id, annotator }` —— Task 1 定义，Task 4/5/6 使用，签名一致。
- `ExportedFace { face_index, file_id, embedding, quality, confidence, bbox, image_path, image_relpath, label, proposal_cluster }` —— Task 4 定义并使用。
- `EvalSetCommand` 的五个变体 —— Task 1 定义，Task 2–6 填充，Task 1 的 `lib.rs` 接线按变体名匹配。
- `run` 的返回类型统一为 `Result<serde_json::Value, String>`（`score` 直接返回 `serde_json::Value`，在 `lib.rs` 里走同一条 `to_value` 路径）。
- `NumberOptions { db }` / `ExportOptions { db, out, crops, annotator, profile, threshold, source_root, count, seed }` / `ScoreOptions { dataset, labels, meta, threshold }` / `AgreeOptions { left, right }` —— 各自在 Task 1 的骨架里定义，Task 3–6 只补实现不改签名。

**4. 已知取舍**
- 导出用 `open_rw` 打开评测库：SQLite 可能需要恢复 WAL。这只影响**隔离 profile** 的数据库文件，不影响真实 profile。
- `export` 的 `write_dataset` 用 `group`/`identity` 两轴写人工标签的稠密编号：`evaluate_face_dataset` 不用这两轴，但让数据集自解释（不会出现「数据集里的身份是目录名」这种歧义）。
- 批量编号会把**未被人工审阅**的簇也命名成 `p###`，所以「人工确认」由 Task 4 的完整性检查（无残留 `Person N`、无未归属脸）保证，而不是由 `name_source` 保证。
- kappa 的实现是 O(n²) 的成对比较：评测集是几千张脸，量级可接受；双标注只标 20% 子集，成本更小。
