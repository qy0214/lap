# P0-1 人工纠错与评测：设计（v2）

- 日期：2026-12-25（v2 修订，同日）
- 状态：设计已批准，待实现
- 关联文档：`PROJECT_STATUS.md` §9.4 P0-1、`AUDIT_REPORT.md` §16、`FACE_ACCURACY.md`

## 0. v2 修订说明

v1 把「人工标注」当成一件需要独立工具链的事：抽样复制命令、批量编号命令、手写的 `labels.tsv` 格式、单独的导出格式。复核后这个设计是过重的：

> **产品里的人工纠错流程本身就是标注流程。**「合并 A 和 B」= 人断言「这俩是同一人」；「拆分」= 人断言「这个簇混了两个人」；「确认」= 人断言「这个簇没问题」。这些判断**已经被产品记录**（`person_merge_history` 表），不需要另造一套让人手写的标签文件。

所以 v2 删掉独立标注流水线，评测集改为**从产品状态派生**。用户已确认两项决定：

1. 形态 = **瘦身版**（从产品状态派生，不动人写标签）；
2. 指标 = **人工干预率 + 纠错后 F1，两个都要**。

保留的口径不变量：**准确率数字只能来自人工判断过的数据**。v2 里这个不变量由 `persons.reviewed_at`（逐簇确认）与「聚类前快照」共同保证，不由文件格式保证。

## 1. 背景与口径

本仓库当前**没有任何准确率数字**，而且这是有意的：所有本机真实图库的目录层级只是**代理标签**（一次拍摄可能有多人、同一人可能出现在多个拍摄集、存在多人合影），不是人工标注的真实身份。准确率口径**只能**来自**人工判断**过的评测集（P0-1）。

在 P0-1 就绪之前，下列产品决策都只是**工程取舍**而非被证明的收益：模型分档、`det_10g` 默认、水平翻转 TTA、每库自适应阈值校准、k-reciprocal + AHC + 桥接守卫。

## 2. 两个能力，一条链路

### 2.1 产品侧：人工纠错闭环（新增）

「聚类把一个人拆成几个」是真实存在的产品问题（见 `PROJECT_STATUS.md` §9.1 的簇数观察）。人已经在用现成能力纠错，但缺三块：

| 能力 | 现状 | 要补什么 |
|---|---|---|
| 合并两个人物 | 有，但**一次只合一个源→一个目标**（`t_cmds.rs:6700`） | **多选批量合并** |
| 拖拽 A 到 B 合并 | 没有（`Person.vue` 无 drag 代码） | **拖拽合并** |
| 「确认这个簇没问题」 | 没有显式动作 | **确认动作 + 确认标记** |

这三个动作同时就是**标注动作**，所以人工纠错闭环既是产品功能，也是评测集的来源。

### 2.2 度量侧：从产品状态派生评测集

不再要人维护任何标签文件。评测集由三样东西派生：

1. **聚类快照**（聚类刚跑完时，face_id → cluster_id）；
2. **当前的人脸归属**（`faces.person_id`，即人工纠错后的结果）；
3. **确认标记**（`persons.reviewed_at`，哪些簇被人逐个看过）。

由此直接得到两个指标：

- **人工干预率**：每千张脸需要人工合并/拆分多少次（零额外标注成本）；
- **纠错后 F1**：BCubed / pairwise F1、单脸率、误合并率、拆簇率（需要逐簇确认）。

## 3. 新增的产品状态（两处）

两处都是**产品功能**的载体，不是评测专用的脚手架：

### 3.1 `persons.reviewed_at`（迁移）

`INTEGER`，可空，默认 NULL = 未确认。确认动作把它写成时间戳。

**为什么不能用 `name_source`**：重聚类会把旧人物名继承给新簇并写成 `name_source = 0`（`t_cluster.rs:2143`），与 `rename()` 写的值撞车，无法区分「人确认过」和「名字被继承了」。

**为什么 `reviewed_at` 恰好可靠**：重聚类会 `DELETE FROM persons` 再重建人物（`t_cluster.rs` 的 assign 事务），所以**任何人物级标记都会自动复位**——`reviewed_at` 利用的正是这一点：重聚类之后所有人回到「未确认」，不会把没复核的簇当成复核过的。拆分产生的新人物同样是 NULL。

合并不需要额外记账：人把 A 合进 B，本身就断言了 A 的脸属于 B，B 保持已确认是对的。

### 3.2 `cluster_snapshots` 表（迁移）

```sql
CREATE TABLE cluster_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at INTEGER NOT NULL,
    threshold REAL NOT NULL,
    embedding_model TEXT NOT NULL,
    face_count INTEGER NOT NULL,
    assignment TEXT NOT NULL   -- JSON: {"<face_id>": <cluster_id>}
);
```

每次聚类完成后写一份；只保留最近 5 份（写新的就删旧的）。

用途有三个：

1. 算「纠错前 vs 纠错后」；
2. 算干预率与误/漏合并（见 §4.1）——**不需要额外的合并/拆分历史表**；
3. 保留聚类版本的历史（项目此前手工比较 v1/v2 就是这么做的）。

## 4. 派生逻辑（为什么不需要人写标签）

### 4.1 干预率、误合并、漏合并

把「快照里的簇」和「现在的人物」做一次交叉：

| 现象 | 判定 | 含义 |
|---|---|---|
| 一个人物含来自 ≥2 个快照簇的脸 | 误合并事件 +1 | 算法把不同的人合到了一起，人把它拆开了 |
| 一个快照簇如今横跨 ≥2 个人物 | 漏合并事件 +1 | 算法把同一个人拆成了几个，人把它们并回去了 |

**人工干预率 = (误合并事件数 + 漏合并事件数) / 人脸数 × 1000**。

这个指标零标注成本，而且比 F1 更贴近产品：它直接回答「用户要动手改多少次」。

### 4.2 F1 类指标

- 只对 `reviewed_at IS NOT NULL` 的人物所含的脸计分（= 人逐簇确认过的部分）；
- truth = `person_id` 稠密重编号（按人物名排序，保证与行序无关）；
- `person_id IS NULL` 的脸（未分组/低于质量下限）与未确认簇里的脸**不参与计分**，但在报告里分别计数，避免「悄悄少算了」。

### 4.3 「不可用」的怎么处理

v1 设计的 `__ignore__` 人物哨兵取消。不给某张脸标注「不可用」有两个后果，都要如实记账：

1. 没归到任何人的脸不参与计分（计数上报）；
2. 被误归到某个人的模糊脸会形成假 genuine 对——这属于**标签噪声**，用 §6 的双标注一致率（kappa）量化，而不是用哨兵值掩盖。

## 5. 评测集文件（全部由工具生成，人不写）

`lap eval-set export --db <库 db> --out <工作区>` 产出：

| 文件 | 内容 | 进 git？ |
|---|---|---|
| `dataset.bin` | LAPEMBD2（embedding / quality / file_id） | 否（gitignored + SHA-256） |
| `snapshot.json` | 本次使用的聚类快照（face_id → cluster_id + 阈值 + 模型） | 否 |
| `labels.tsv` | `face_index → person_id → status(ok|skip) → source(reviewed)`，**派生** | 是 |
| `manifest.tsv` | `face_index → 原图路径 / bbox / crop 路径 / 人物 / 快照簇` | 否 |
| `labels.meta.json` | `source: "human"` + dataset SHA-256 + 快照 id + 模型 + 阈值 + 覆盖声明 | 是 |
| `interventions.json` | 误合并/漏合并事件明细 + 干预率 | 是 |

`labels.meta.json` 的 `source` 只有在导出满足以下全部条件时才写 `"human"`，否则写 `"partial"`：

1. 快照存在且其 face_id 全部仍在库中（否则库在快照之后被重建过，快照已失效）；
2. 参与计分的人脸全部来自 `reviewed_at` 非空的人物；
3. 每个参与计分的人脸所属人物都已确认。

`score` 遇到 `source != "human"` 时**拒绝输出准确率级字段**——这是口径的机器可校验形式。

## 6. 指标与门禁

| 指标 | 来源 | 门禁方向 |
|---|---|---|
| 人工干预率（每千张脸） | 快照 × 当前人物 | 只降不升 |
| 误合并事件数 / 漏合并事件数 | 同上 | 只降不升 |
| BCubed F1 / pairwise F1 / 单脸率 / 误合并率 / 拆簇率 | `evaluate_clusters` | 只降不升 |
| 双标注 Cohen's kappa | `eval-set agree` | 只升不降 |

- 评测**永远走精确 CPU 路径**（`evaluate_embedding_dataset` 内部已固定 `auto_calibrate = false` 与 RNG seed `0x1A9F_E8A1`）。
- 阈值是**距离阈值**（生产语义：`distance < merge_epsilon`，见 `t_cluster.rs:413`），默认 `t_common::DEFAULT_EPSILON_ACC = 0.45`。
- 基线变更必须附原因与新的人工确认轮次；**不得**改基线数字来「通过」。

## 7. 隔离与安全

| 风险 | 措施 |
|---|---|---|
| 污染真实 profile | 评测工作用 debug 构建（profile 目录自动为 `com.julyx10.lap.debug`，`t_config.rs:476`） |
| 误改真实图库文件 | 评测用的库是**副本**；真实图库不得注册为 App 的库 |
| 快照与库不同步 | 导出时校验快照的 face_id 仍在库中，不同步就报错要求重新聚类 |
| 迁移影响真实库 | 两处迁移都是**新增**（一张表 + 一个可空列），不改写任何既有行 |

## 8. 风险与对策

| 风险 | 对策 |
|---|---|
| 把机器提议当成答案 | 计分只覆盖 `reviewed_at` 非空的人物；未确认的部分不进 F1 |
| 重聚类覆盖了人工确认 | 重聚类 `DELETE FROM persons` → `reviewed_at` 自动复位；快照也换成新的 |
| 库在快照之后被重建 | 导出校验 face_id 存活，不存活就报错 |
| 模糊脸造成假 genuine 对 | 不掩盖：用双标注 kappa 量化标签噪声 |
| 检测召回被误读成端到端准确率 | `meta.coverage` 显式声明「只覆盖检测器已检出的脸」 |
| 只做人工干预率就当准确率 | 干预率**不是**准确率，是产品指标；两者在报告里分区呈现，不混算 |

## 9. 实现清单

| # | 产出 | 位置 |
|---|---|---|
| 1 | 迁移：`cluster_snapshots` 表 + `persons.reviewed_at` 列 | `src-tauri/src/t_migration.rs` |
| 2 | 聚类完成后写快照 | `src-tauri/src/t_cluster.rs` |
| 3 | `confirm_person(person_id)` 命令 | `src-tauri/src/t_cmds.rs` |
| 4 | `merge_persons_many(source_ids, target_id)` 命令 | `src-tauri/src/t_cmds.rs` |
| 5 | 前端：人物多选 + 批量合并 + 拖拽合并 + 确认按钮 | `src-vite/src/components/Person.vue` |
| 6 | 前端 i18n（19 个 locale） | `src-vite/src/locales/*.json` |
| 7 | `lap eval-set export`（DB + 快照 → 评测集） | `src-tauri/src/t_face/eval_set/` |
| 8 | `lap eval-set score`（F1 + 干预率） | 同上 |
| 9 | `lap eval-set agree`（双标注 kappa） | 同上 |
| 10 | 门禁脚本 + 基线 | `.verify/run_p0_gate.ps1`、`scripts/p0_baseline.json` |
| 11 | 人工纠错操作手册 | `docs/P0_1_ANNOTATION_GUIDE.md` |

## 10. 验收标准

1. 聚类完成后库里有快照，且快照的 face 数与当时的人脸数一致。
2. 重聚类之后所有人物的 `reviewed_at` 回到 NULL（已确认状态不残留）。
3. `merge_persons_many` 一次合并多个源，且**一次撤销**能全部还原。
4. 导出时：快照失效 / 未确认簇混入计分 / `source != "human"` 三种情况都必须报错并说明原因。
5. `score` 对同一输入两次运行输出**逐字节一致**。
6. 门禁脚本在基线之下时失败、在基线之上时通过；缺评测集时是 skip 而不是 fail。
7. 真实 profile 的后端决策仍是 `decided:false`；真实图库文件在评测前后完全一致。

## 11. 未决项

- 双标注由谁做：第二位标注者标 20% 子集（首选），或同一人间隔重标（次选）。
- 每库自适应阈值校准是否在 P0-1 上验证，属于下一个设计文档。
- 检测召回评测集（bbox 级标注）属于独立工作项。
