# P0-1 人工标注评测集：设计与实现方案

- 日期：2026-12-25
- 状态：设计已批准，待实现
- 关联文档：`PROJECT_STATUS.md` §9.4 P0-1、`AUDIT_REPORT.md` §16、`FACE_ACCURACY.md`

## 1. 背景

本仓库当前**没有任何准确率数字**，而且这是有意的：所有本机真实图库的目录层级只是**代理标签**（一次拍摄可能有多人、同一人可能出现在多个拍摄集、存在多人合影），不是人工标注的真实身份。因此：

- 可以用它们测吞吐、峰值内存、稳定性、GPU/CPU 一致性、可复现性；
- **不得**从中得出识别率/精度/质量结论，**不得**据此调阈值或调参，**不得**当「泛化基线」。

准确率口径**只能**来自**人工标注**的评测集（P0-1）。本设计定义这个评测集如何构造、如何产生、如何评测、如何进门禁。

在 P0-1 就绪之前，下列产品决策都只是**工程取舍**而非被证明的收益：模型分档（ArcFace R50 vs MobileFaceNet）、`det_10g` 默认、水平翻转 TTA、每库自适应阈值校准、k-reciprocal + AHC + 桥接守卫。

## 2. 目标与非目标

### 2.1 目标

1. 产出一个**在构造上 100% 人工标注**的身份评测集（≥2,000 张脸、≥100 人；按实测换算 ≈0.57 脸/图、≈0.0375 身份/图，4,000 张图 ≈ 2,300 脸 / ≈150 身份），带机器可校验的来源标记。
2. 在该评测集上跑出**可复现**的聚类质量数字（BCubed / pairwise F1、单脸率、误合并率、拆簇率），并接入只降不升的门禁。
3. 给出**标注噪声下限**（双标注一致率 / Cohen's kappa），使准确率数字有可信区间。
4. 为将来的阈值策略（每库自适应校准、密度微簇）提供**唯一合法的验证场地**。

### 2.2 非目标（明确不做）

- **不度量检测召回率**：检测器整个漏掉的脸不会进入 `faces` 表，App 内无从标注。要覆盖检测必须另做 bbox 级标注集（独立子集、独立标签轴、独立工作项）。本评测集**只覆盖检测器已检出的脸**，这一限制必须写进 `labels.meta.json` 的 `coverage` 字段。
- **不度量人脸质量 / 美丑 / 可用性**。
- **不做 AB 开关、不做回退兼容层**：评测集是离线资产，不进产品运行路径。
- **不引入新依赖**（零供应链）。

## 3. 隔离与安全

| 风险 | 措施 |
|---|---|
| 污染真实 profile | 全部工作用 **debug 构建**（profile 目录自动为 `com.julyx10.lap.debug`，`t_config.rs:476`）；真实 `%LOCALAPPDATA%\com.julyx10.lap` 不读写 |
| 误改真实图库文件 | App 有「从磁盘删除」类操作 → **绝不把真实图库注册为库**。改为**只读抽样 + 复制副本**到 `D:\lap-eval\library\` |
| 副本与原库漂移 | 抽样用固定 `--seed`；复制后记录每个文件的 SHA-256 与字节数，写进 `sample_manifest.tsv` |
| 磁盘占用 | 4,000 张 ≈ 5 GB；C: 空闲 358 GB、D: 空闲 187 GB |

抽样算法复用 `face-dump` 的实现：全库排序 → `StdRng::seed_from_u64(seed)` shuffle → truncate → 再排序（`src-tauri/src/t_face/dump.rs` 的 `plan_images`），因此**同 seed 同结果**，且抽样跨年份、跨目录均匀。

## 4. 数据流

```
① 只读抽样+复制副本  →  ② debug profile 建索引+聚类（机器提议）
                                          ↓
                            ③ 人工校正（App 内人物界面，零前端改动）
                                          ↓
                            ④ 批量编号 + 完整性检查
                                          ↓
                            ⑤ 导出 dataset/manifest/crops/labels/meta
                                          ↓
                            ⑥ 评测 + 门禁
```

### 4.1 ① 抽样与副本

`lap eval-set sample --source <真实图库> --out D:\lap-eval\library --count 4000 --seed 1`

- 只读遍历源库，复制选中图片到副本目录，**保留原相对路径**（人还能认出拍摄集，便于判断「同一人是否跨拍摄集」——这是代理标签最大的坑，必须让人看到）。
- 副本里放一个 `SOURCE.txt`，记录源路径、抽样参数与源文件 SHA-256 列表位置。
- 输出 `sample_manifest.tsv`：`relpath → copied_path → sha256 → bytes`。

### 4.2 ② 建索引与聚类（机器提议）

在 debug profile 里把 `D:\lap-eval\library` 注册为库 → 扫描 → 高精度档建人脸索引 → 聚类。

- 模型（检测器 / 嵌入器 / 档位）、ORT 版本、线程数**必须**记进 meta。
- 聚类产出的人物 = **机器提议**，名字为 `Person N`（`name_source=1`）。
- 提议**只是待审清单**，不是标签。

### 4.3 ③ 人工校正（App 内人物界面，零前端改动）

人工动作全部用现成能力：

| 人工判断 | 用到的现成功能 | 落点 |
|---|---|---|
| 这簇是同一个人 → 确认 | 改名为 `p###` | `Person::rename`（`src-tauri/src/t_sqlite/person.rs:554`） |
| 这簇混了两个人 → 拆开 | 人物拆分 | `split_person`（`person.rs:721`） |
| 两簇其实是同一人 → 合并 | 人物合并 | `Person::merge`（`person.rs:574`） |
| 这张脸不可用（糊 / 遮挡 / 极端侧脸） | 归入 `__ignore__` 人物 | `assign_faces_to_person` / 未分组人脸面板 |
| 这张脸属于某人 | 归入某人 | 同上 |

**「确认」的语义**：人物名被改成 `p###` 即视为人工确认，且该编号**就是**人工标签。编号由人分配，与目录名**完全无关**——这是它区别于代理标签的根本点。

**「不可用」是必需的**：没有它，模糊脸 / 大侧脸会被迫塞进某个人，制造假 genuine 对、污染 impostor 统计，把「不可用」误读成「识不出」。

### 4.4 ④ 批量编号与完整性检查

- `lap eval-set number --db <隔离 profile 的 default.db>`：把所有 `Person N` 批量改成 `p001, p002, …`（按 id 稳定排序），省掉几百次手工改名。
- ⚠️ 批量编号会让「未被人工审阅」的簇也带上 `p###` 名字，因此**完整性检查不能靠名字**（见下）。
- **导出前机器检查（唯一可信的人工确认判据）**：
  1. 与**上一次导出快照**比对人物成员集合；集合变了（典型原因：标注后重聚类）就要求复审；
  2. 每张脸都必须有 `person_id`；存在未归属脸 → 报错并列出 face_id；
  3. `__ignore__` 之外的每个人物都必须有 `p###` 名字；残留 `Person N` → 报错并列出；
  4. `p###` 不得重复；编号与「不可用」不得混用。

### 4.5 ⑤ 导出

`lap eval-set export --db <隔离 profile 路径> --out D:\lap-eval\evalset` 产出：

- `dataset.bin` — LAPEMBD2（`embeddings / groups / identities / file_ids / quality / confidence`）；`file_ids` 用 DB 里的 `file_id`，同一张图的多张脸共享 file_id → 触发同图约束；
- `manifest.tsv` — `face_index → 原图相对路径 / bbox / crop 路径 / 所属人物 / 提议簇`；
- `crops/<face_index>.png` — 112×112 对齐裁剪（从副本重跑对齐，保证与人看到的完全一致）；
- `labels.tsv` — `face_index → person_id → status(ok|ignore) → annotator`；
- `labels.meta.json` — 见 §5.3；
- `dataset.sha256` / `labels.sha256`。

### 4.6 ⑥ 评测与门禁

- `lap eval-set score --dataset dataset.bin --labels labels.tsv --threshold <t> --out report.json`（`--threshold` 与生产 `cluster_epsilon` **同语义：是距离阈值，不是相似度**；默认取 `t_common::DEFAULT_EPSILON_ACC = 0.45`（accurate 档）/ `DEFAULT_EPSILON_FAST = 0.60`（fast 档））
  - 读 LAPEMBD2 + labels → 按 labels 过滤（`ignore` 剔除；未标注直接报错）→ `person_id` 稠密重编号 → truth 向量；
  - 调 `t_cluster::evaluate_embedding_dataset`（**已是 CPU 精确路径 + 固定 seed**，门禁数字必须可复现且不依赖加速卡）；
  - 输出：BCubed F1 / pairwise F1 / 单脸率 / 误合并率 / 拆簇率 / 簇数 / 人脸数。
- `lap eval-set agree --a labels_a.tsv --b labels_b.tsv` → 双标注一致率 + Cohen's kappa（标签噪声下限）。
- 门禁 `.verify/run_p0_gate.ps1`：固定 dataset + labels + 模型 + seed + 阈值档 → 出 JSON → 对 `scripts/p0_baseline.json` **只降不升**（与现有 unwrap / cast 棘轮同风格）。

## 5. 数据格式

### 5.1 labels.tsv

```
# face_index<TAB>person_id<TAB>status<TAB>annotator
0	p001	ok	me
1	p001	ok	me
2	-	ignore	me
```

- `face_index` = `manifest.tsv` 的行号，也是 `dataset.bin` 里的 face 下标（导出时自检三者一致）。
- `person_id` = `p###`；`ignore` 行固定写 `-`。
- `status` 只有 `ok` / `ignore` 两种。
- `annotator` = 标注人代号（双标注时是 `a` / `b`）。

### 5.2 manifest.tsv

```
face_index	image_relpath	bbox_x	bbox_y	bbox_w	bbox_h	crop_path	person_id	proposal_cluster
```

- `proposal_cluster` 记录**机器提议**是哪一簇 —— 只用于分析（人工把机器拆开 / 合并的规律），**评测时绝不使用**。

### 5.3 labels.meta.json

```json
{
  "schema": 1,
  "source": "human",
  "created_utc": "2026-12-25T00:00:00Z",
  "annotator": "me",
  "dataset_sha256": "...",
  "labels_sha256": "...",
  "face_count": 1700,
  "identity_count": 104,
  "ignored_face_count": 37,
  "coverage": {
    "detector_found_faces_only": true,
    "detection_recall_measured": false,
    "note": "本评测集只覆盖检测器已检出的脸；检测召回不在覆盖范围内。"
  },
  "models": {
    "detector": "det_10g",
    "embedder": "arcface_r50",
    "profile": "accurate",
    "alignment": "arcface5",
    "tta": "flip"
  },
  "sampling": { "source_root": "<真实图库路径>", "count": 4000, "seed": 1 },
  "gate": { "threshold": 0.45, "threshold_kind": "distance", "rng_seed": "0x1A9F_E8A1", "auto_calibrate": false }
}
```

- `source: "human"` 是**评测脚本的准入条件**：不是 `human` 就拒绝产出「准确率」级输出，只能输出「相对量」并明确标注。

### 5.4 不可变与版本

- `dataset.bin` / `crops/` 不进 git（gitignored），靠 SHA-256 校验；
- `labels.tsv` / `labels.meta.json` / 基线 JSON **进 git**（小、且是最有价值的资产）；
- 评测集版本 = `labels.meta.json` 的 SHA-256。

## 6. 评测指标与门禁

| 指标 | 来源 | 门禁方向 |
|---|---|---|
| BCubed F1 | `evaluate_clusters` | 只降不升 |
| pairwise F1 | 同上 | 只降不升 |
| 单脸率 | 同上 | 只降不升 |
| 误合并率 | 同上 | 只降不升 |
| 拆簇率 | 同上 | 只降不升 |
| Cohen's kappa | `eval-set agree` | 只升不降（标签质量变差就停） |

- 评测**永远走 CPU 精确路径**（`evaluate_embedding_dataset` 内部已固定 `auto_calibrate=false` + 固定 RNG seed）。
- 阈值是**距离阈值**（生产语义：`distance < merge_epsilon` 即判同人，见 `t_cluster.rs:413`），不是相似度。先用生产默认单档跑出基线（accurate 档 0.45），再补默认 ±0.05 两档做稳定性观察；**多档不得用于选阈值**（那是调参，须等 P0-1 稳定后单独讨论，并写进设计文档）。
- 门禁失败时**不得**改基线数字来「通过」；基线变更必须附原因与新的人工标注轮次。

## 7. 标注者一致性

- 首选：**第二标注者独立标 20% 子集** → pairwise 一致率 + Cohen's kappa。
- 次选（无第二人）：**间隔重标**（同一人隔 1–2 周重标 20%）→ test-retest reliability，作为噪声下限的弱化版。
- kappa 与准确率一起报：可信区间在 meta 里注明。

## 8. 风险与对策

| 风险 | 对策 |
|---|---|
| 把机器提议当成答案（自证式评测） | 人工动作是「合并 / 拆分 / 确认」，标签值由人分配；`proposal_cluster` 只进 manifest、不进评测 |
| 重聚类覆盖了人工标注 | 导出前比对人物成员集合，变化则要求复审；`labels.tsv` 一旦导出即冻结 |
| `name_source` 不可信 | 不用它做判据（`t_cluster.rs:2143` 会把旧名继承给新簇、与 `rename()` 的值撞车），改用 §4.4 的集合比对 + 名字完整性检查 |
| 忽略类缺失 | 导出前检查 `ignore` 覆盖；没有 ignore 行的评测集会显著低估 impostor 难度 → 报告里注明 ignore 比例 |
| 标注量不够（身份数 < 100） | 抽样计数可调；第一版目标 4,000 张（≈2,300 脸 / ≈150 身份），若实测身份数不足则加抽到 6,000 张 |
| 检测召回被误读成端到端准确率 | `meta.coverage` 显式声明 + 报告标题区分「聚类质量」与「识别率」 |

## 9. 实现清单

| # | 文件 | 内容 |
|---|---|---|
| 1 | `src-tauri/src/t_eval_set.rs`（新模块） | `sample / number / export / score / agree` 的纯函数与文件格式 |
| 2 | `src-tauri/src/lib.rs` | CLI 子命令接线 + 用法文本 |
| 3 | `.verify/run_p0_gate.ps1` | 门禁脚本 |
| 4 | `scripts/p0_baseline.json` | 门禁基线（进 git） |
| 5 | `docs/P0_1_ANNOTATION_GUIDE.md` | 人工标注操作手册（给标注人看） |
| 6 | `.verify/evalset/`（gitignored） | dataset.bin / crops / manifest / labels 工作区 |

前端：**零改动**。

## 10. 验收标准

1. `lap eval-set export` 在「有残留 `Person N`」或「有未归属脸」时**必须报错并列出明细**（单测覆盖）。
2. `labels.meta.json` 的 `source != "human"` 时，`eval-set score` **拒绝输出准确率级字段**（单测覆盖）。
3. `labels.tsv` 的 face_index 与 `dataset.bin` 下标**逐行一致**（导出自检 + 单测）。
4. 同一 dataset + labels + threshold 重跑两次，报告**逐字节一致**（可复现性）。
5. `eval-set agree` 对构造的已知一致 / 已知冲突样例给出预期 kappa 方向（单测覆盖）。
6. 门禁脚本在基线之上时通过、基线之下时失败（脚本自测）。
7. 真实 profile `ep-status` 仍为 `decided:false`，真实图库文件数与抽样前后**完全一致**（隔离自检）。

## 11. 未决项

- 「不可用」的判定标准要写进标注手册（给标注人看的样例图），第一版由人工经验定，第二轮根据 kappa 反馈修订。
- 阈值策略（每库自适应校准）是否在 P0-1 上验证，属于**下一个设计文档**，不在本设计范围。
- 检测召回评测集（bbox 级标注）属于**独立工作项**。
