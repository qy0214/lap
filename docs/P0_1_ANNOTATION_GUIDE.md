# P0-1 人工纠错与评测操作手册

> 这份手册对应 `docs/superpowers/plans/2026-12-25-p0-1-human-annotation-eval.md`。
> **口径**：本机所有真实图库一律只作工程验证参照，不是识别率/精度基准；目录名只是噪声很高的代理标签，绝不能当身份标注。唯一合法的准确率来源是**人工确认**的簇。

## 1. 准备（隔离）

1. 用 debug 构建运行（debug profile 使用独立的 `com.julyx10.lap.debug` 配置目录，不碰真实 profile）：
   ```powershell
   . C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1
   cargo build
   ```
2. **复制**一份待评测的目录库到工作目录（例如 `.verify/evalset-copy/catalog.db`），在应用里只注册这个副本；**真实图库与真实 `%LOCALAPPDATA%\com.julyx10.lap` 保持只读/不动**（动之前先备份并可恢复）。
3. 扫描副本库；建高精度人脸索引（`accurate` 档 / R50 + det_10g）；跑一次聚类。聚类事务提交后会自动写一份 `cluster_snapshots`（只保留最近 5 份），这是「机器原始提议」，人工纠错之前的基线。

## 2. 看与纠错

- 人物栏主区默认就是人脸簇网格：一格一个人，点格子下钻看该人物的全部照片，「← 返回网格」回到簇网格。
- **合并**：在簇网格用格子右上角复选框多选（≥1 个），浮出工具条 →「合并」→ 选保留者（可改名），整批一次撤销；左栏的合并/撤销入口与网格共享撤销状态。没有拖拽合并（产品决定：用复选框，不用拖拽）。
- **拆分**：左栏人物项的上下文菜单提供拆分，把不属于该人物的脸拆成新簇。
- **未分组脸**：聚类后 `person_id` 为空的脸在左栏的未分组入口逐张归入某人。它们不参与 F1 计分，但会在导出报告里按 `unassigned_faces` 计数。

## 3. 确认（关键）

- 左栏每个人物项上有一个确认位：**未确认**是可点的空框，点一下＝「我看过这个簇，里面是同一个人」；**已确认**显示实心确认标记，底层是 `persons.reviewed_at`。
- **只有已确认簇里的脸才会进入 F1 类指标**。只要还有一个已归组但未确认的人物或未分组脸，导出文件的 `labels.meta.json` 就会写 `source: "partial"`，`lap eval-set score` 会拒绝产出准确率数字。
- 合并撤销会还原源人物原来的确认标记（`person_merge_history.source_reviewed_at`）；重聚类会重建人物，确认标记自动复位——不要在导出前重新聚类。

## 4. 导出

```powershell
& src-tauri\target\release\Lap.exe eval-set export --db .verify\evalset-copy\catalog.db --out .verify\evalset
```

产物（均在 `--out` 目录）：
- `dataset.bin`：`LAPEMBD2` 二进制嵌入数据集（group/identity 为按人物名排序的稠密编号，`file_index` 是 `file_id`）。
- `labels.tsv`：`face_index / person_id / status(ok|skip) / source(reviewed|unreviewed)`，由产品状态派生，人不手写。
- `manifest.tsv`：`face_index / face_id / path / bbox / crop / person / snapshot_cluster`，用于回查原图。
- `snapshot.json`：本次使用的机器聚类快照（id、created_at、threshold、embedding_model、face_count、assignment）。只保留最近 5 份快照，导出用最新那份。
- `labels.meta.json`：`source`（`human` / `partial`）、`dataset_sha256`、快照 id、模型、阈值与 `coverage` 声明（`detector_found_faces_only: true`、`detection_recall_measured: false`）。
- `interventions.json`：误合并（一个快照簇横跨 ≥2 个人物）/ 漏合并（一个人物含 ≥2 个快照簇的脸）明细，以及每千张脸干预率；分母是快照覆盖的全部脸，不是已确认的脸。

## 5. 评分

```powershell
& src-tauri\target\release\Lap.exe eval-set score `
  --dataset .verify\evalset\dataset.bin `
  --labels .verify\evalset\labels.tsv `
  --meta .verify\evalset\labels.meta.json `
  --threshold 0.45 `
  --out .verify\evalset\report.json
```

- `meta.source != "human"` 直接报错退出（exit 1），不产准确率。
- 数据集 SHA-256 与 `labels.meta.json` 不一致也直接报错。
- 报告分两个独立 block：`metrics` 是 BCubed / pairwise F1 与误差形态（复用 `evaluate_embedding_dataset`，精确 CPU 路径、固定种子 `0x1A9F_E8A1`，阈值是**距离阈值**）；`intervention` 直接读 `interventions.json`，不在评分里重算。
- 门禁脚本 `.verify/run_p0_gate.ps1` 用 `scripts/p0_baseline.json` 做「只降不升」棘轮；评测集不存在时跳过（CI 无数据集）。基线 `metrics` 初始为空、`intervention_rate_per_1000` 为 `null`，待人工标注集就绪后填入，不得用代理标签的数字填。

## 6. 双标注一致率

第二位标注者独立标注 20% 的子集（同样的 `face_index` 顺序），导出第二份 `labels.tsv` 后：

```powershell
& src-tauri\target\release\Lap.exe eval-set agree --a .verify\evalset\labels.tsv --b .verify\evalset\labels-b.tsv --out .verify\evalset\agree.json
```

kappa 定义在**成对决策**（两张脸是不是同一人）上：只把身份编号 `p001 ↔ p002` 互换不算分歧（kappa 仍 1.0），拆开一对才算分歧。把 kappa 记入 `labels.meta.json`。

## 7. 不要做的事

- 不要在导出前重新聚类（覆盖人工结果、换掉快照）；
- 不要把目录名当身份，也不要从本机测试图库得出识别率结论或据此调阈值；
- 不要跳过确认就期待出现准确率数字；
- 不要修改或推送真实图库文件、不要把真实库注册进 App；
- 不要为了通过门禁改基线数字（基线只降不升 / 干预率只降不升 / kappa 只升不降）。
