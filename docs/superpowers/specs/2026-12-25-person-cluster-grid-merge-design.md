# 人物簇网格与多选合并：设计（v1）

- 日期：2026-12-25
- 状态：设计已批准，待实现
- 范围代号：**A**（人物浏览网格）。**B**（3D 球形）与 **C**（情景聚类）独立排期，本文只保证 A→B 的接口边界
- 关联文档：`docs/superpowers/specs/2026-12-25-p0-1-human-annotation-eval-design.md`（P0-1 v2）、`PROJECT_STATUS.md`、`FACE_ACCURACY.md`

## 0. 一句话

把「左边选人、右边才出照片」改成「**主区默认就是所有聚类的人脸簇网格，点一格进入该人物的全部照片**」，并在网格上支持**多选批量合并**，合并可**整批撤销**。

## 1. 背景

现状：`Person.vue` 是 `sidebar-panel`（左侧窄栏），人物竖排；选中只写 `libConfig.person = {id, name}`（`Person.vue:756-765`），主区 `Content.vue` 按 `libConfig.person.id` 过滤照片。于是：

- 主区在 `person.id === null` 时是**大片空白**（`Content.vue:9773-9776`）——「必须先选中左侧人物才显示其照片」；
- 想看「到底聚出了哪些人」，只能在一列窄栏里逐个名字扫；
- 聚类把一个人拆成几个时，纠正手段只有「一次合一个源→一个目标」（`t_cmds.rs:6700`），批量纠正要重复点很多次。

## 2. 已确认的产品决定

| # | 决定 | 选择 |
|---|---|---|
| 1 | 簇网格承载哪些操作 | **浏览 + 多选合并**；拆分与确认标记留在左栏，A 与 P0-1 解耦 |
| 2 | 簇网格位置 | **主区默认就是簇网格**；左栏竖排保留，点名字直达照片层 |
| 3 | 格子内容 | **单张人脸大图 + 名字 + 照片数**（复用 `persons.thumbnail`；数字＝去重后的可见**照片**数，与左栏列表同一个字段） |
| 4 | 多选与下钻共存 | **格子右上角复选框**：点框＝选中，点格子主体＝下钻 |
| 5 | 合并时保留谁 | **弹框选保留者**，默认照片数最多的那个，可重命名 |
| 6 | 撤销 | **整批可撤**（一次多选合并记为一个批次） |

## 3. 非目标

- **B（3D 球形）**：独立排期，本文只保证接口边界（§6.4）。
- **C（情景聚类）**：独立排期。
- **拖拽合并**：不做，用复选框。
- **确认标记、拆分、干预率、准确率**：属 P0-1，见 §11。
- 不删左栏人物竖排。
- 不新增任何依赖（零供应链）。

## 4. 层级模型

主区在 People 下有两层：

| 层 | 内容 | 进入方式 |
|---|---|---|
| **L1 簇网格**（默认） | 所有聚类的人脸簇，每格＝1 张人脸大图 + 名字 + 照片数 | 切到 People 栏、切回网格、照片层点「← 返回网格」 |
| **L2 人物照片层** | 该人物的全部照片（**现有 `Content.vue` 文件网格，行为不变**） | 点网格格子主体、左栏点人物名字 |

### 4.1 状态归属

新增 composable `src-vite/src/composables/usePersonBrowse.ts`，模块级单例状态：

| 状态 | 类型 | 说明 |
|---|---|---|
| `level` | `'grid' \| 'photos'` | 当前层，默认 `'grid'` |
| `search` | `string` | 网格与左栏共享的搜索词，默认 `''` |

**不放 `libConfig` 的理由**：`libConfig` 是持久化配置，搜索词不该落盘；层级是纯会话状态。

### 4.2 状态迁移规则

| 触发 | 结果 |
|---|---|
| `config.main.sidebarIndex` 切到 `SIDEBAR.PERSON` | `level = 'grid'` |
| `config.main.sidebarIndex` 切离 `SIDEBAR.PERSON` | `level = 'grid'`（下次进 People 先看网格） |
| 左栏点人物名字（`Person.vue` `selectPerson`） | `level = 'photos'` + `libConfig.person.id = id` |
| 网格点格子主体 | `level = 'photos'` + `libConfig.person.id = id` |
| 照片层点「← 返回网格」 | `level = 'grid'` |
| `level === 'photos'` 但 `libConfig.person.id === null` | 回退 `'grid'`（防御） |
| 切换图库（`libConfig._libraryId` 变化） | `level = 'grid'`、`search = ''` |

## 5. 组件与文件清单

| 文件 | 动作 | 说明 |
|---|---|---|
| `src-vite/src/composables/usePersonBrowse.ts` | 新建 | `level` / `search` 单例状态 + 迁移规则 |
| `src-vite/src/components/PersonGrid.vue` | 新建 | 簇网格渲染、多选、选中态工具条（目标 ≤ 400 行） |
| `src-vite/src/components/PersonMergeDialog.vue` | 新建 | 合并目标选择 + 重命名 |
| `src-vite/src/components/Content.vue` | 改（~50 行） | 主区壳：`level === 'grid'` 时渲染 `PersonGrid`；照片层加「← 返回网格」 |
| `src-vite/src/components/Person.vue` | 改（~25 行） | 搜索框改绑共享 `search`；`selectPerson` 写 `level = 'photos'`；`clickUndoMerge` 适配新的返回值 |
| `src-vite/src/common/api.js` | 改 | 新增 `mergePersonsBatch`；`undoLastPersonMerge` 返回值语义变化 |
| `src-tauri/src/t_sqlite/person.rs` | 改 | `merge_batch` / `undo_last_merge_batch` + 内联 `#[cfg(test)] mod tests` |
| `src-tauri/src/t_cmds.rs` | 改 | 新增 `merge_persons_batch`；`merge_persons` / `undo_last_person_merge` 改为委托 |
| `src-tauri/src/t_migration.rs` | 改 | 迁移 38（`person_merge_history.batch_id`） |
| `src-vite/src/locales/*.json` | 改（19 语） | 网格、合并弹框、撤销提示等新文案 |

`Content.vue` 已有 12,265 行、`Person.vue` 853 行，所以**网格本体放新文件**，两个既有大文件只做小幅接线，不塞新结构。

## 6. 界面规格

### 6.1 簇网格（L1）

- 格子：`aspect-square` 人脸大图（`object-cover`，`loading="lazy"`）+ 下方一行名字与**照片数**（`getPersonsPage` 的 `count`＝去重后的可见**文件**数，与左栏人物列表同一个字段，**不是脸数**）；名字超长截断
- 复选框：格子**右上角**，hover 显形；选中时常显并给格子加 `ring-2 ring-primary`
- 列：`grid-template-columns: repeat(auto-fill, minmax(160px, 1fr))`，随主区宽度自适应，**不新增密度设置项**
- 数据：复用 `getPersonsPage`（`sort` / `offset` / `limit=PERSON_PAGE_SIZE` / `search`），滚动到底增量加载，与左栏同一套接口
- 空态：无人时提示「未找到人物」（`menu.person.grid_empty`），有搜索词但零命中时提示「没有匹配的人物」（`menu.person.grid_empty_search`）；「索引人脸」的入口在左栏的 `menu.person.index_faces` 菜单项

### 6.2 人物照片层（L2）

现有 `Content.vue` 文件网格**完全不变**：仍按 `libConfig.person.id` 过滤，仍是 `getFileList({ personId })`。主区内部用 `v-if` 二选一：

- `level === 'grid'` → 渲染 `PersonGrid`
- `level === 'photos'` → 渲染现有文件网格

另外两点：

1. 照片层标题栏左侧加「← 返回网格」按钮 → `level = 'grid'`
2. `person.id === null` 的空内容分支在 People 栏不再出现（该层由 L1 接管）

### 6.3 多选与合并

- 选中集合是 `PersonGrid` 的**组件内状态**（不进全局 store）
- 选中 ≥ 1 个时，网格顶部浮出工具条：「已选 N · 合并 · 取消选择 · 撤销上次合并」
- 「撤销上次合并」按钮的启用状态取自既有命令 `has_person_merge_undo`
- 撤销入口有两处（左栏菜单项 `menu.person.undo_merge` 与网格工具条），**语义一致**：都撤销最近一次合并批次。因命令返回值从 `bool` 改为 `usize`（还原的人物数），左栏 `clickUndoMerge` 改为 `if (undone > 0)`
- 合并弹框（`PersonMergeDialog`）：
  - 列出选中簇（缩略图 + 名字 + 照片数），单选指定**保留者**，默认落在**照片数最多**的那个
  - 「名称」输入框**留空**，用 placeholder 显示保留者当前名；**留空＝沿用继承规则**，填了＝用户命名（写 `name_source = 0`，重聚类保留）。留空而不是预填，是为了让「没改名」和「显式改名」可区分
  - 「合并」按钮禁用条件：未选保留者 或 选中数 < 2
  - 提交中禁用按钮，防重复提交

### 6.4 渲染层与 3D 球形（B）的接口边界

`PersonGrid` 只消费「簇数组 + 选中集合 + 事件」，**不把渲染逻辑和取数逻辑混在一起**。B 落地时新增一个 SphereRenderer 与一个切换开关，A 不需要改。

本设计**只保证这个边界存在**，不预先写空的球形代码（YAGNI）。

### 6.5 搜索 / 排序

- **搜索**：网格与左栏共享 `usePersonBrowse().search`，两侧输入框双向绑定同一个状态，各带 200ms 去抖；不会出现「两个搜索框结果不一致」
- **排序**：复用既有 `config.settings.personSort`（左栏 `SortMenuButton` 已控制），网格按同一排序渲染，不新增设置项

### 6.6 未分组人脸与噪声簇

- **未分组人脸不进网格**，保留左栏现有入口（`Person.vue` 的 unassigned 视图），避免两套入口
- 只有 1–2 张脸的簇**照常显示**，按张数降序时自然排在后面

## 7. 后端规格

### 7.1 迁移 38

```sql
ALTER TABLE person_merge_history ADD COLUMN batch_id TEXT;
```

可空：历史行保持 NULL（既有真实库必须能直接升级）。用既有 `table_has_column(conn, table, column)` helper（`t_migration.rs:350`）保证幂等。

### 7.2 `merge_batch` 契约

```rust
pub fn merge_batch(
    source_ids: Vec<i64>,
    target_id: i64,
    new_name: Option<&str>,
) -> Result<MergeBatchOutcome, String>

pub struct MergeBatchOutcome {
    pub batch_id: String,
    pub target_id: i64,
    pub merged_persons: usize,
    pub moved_faces: usize,
}
```

**校验（任一不过 → 零写入）**

1. `source_ids` 非空
2. `source_ids` 内无重复
3. `target_id ∉ source_ids`
4. 所有 id 存在，否则 `Person {id} not found`
5. 每个源簇人脸数 > 0（空簇合并语义上等于「删簇」，是另一个操作，拒绝）
6. `new_name` 去空白后为空则视为未提供

**事务内步骤**

1. 读取每个源的人脸 id 列表、原名与 `name_source`
2. 名称决策：`new_name` 优先；否则沿用既有继承规则（目标名是自动名、而某个源名有含义 → 取该源名）
3. 逐源 `UPDATE faces SET person_id = target WHERE person_id = source`
4. 逐源 `DELETE FROM persons WHERE id = source`
5. 每个源写一行 `person_merge_history`（共享同一 `batch_id`）
6. 若给了 `new_name`，更新目标 `name` 且 `name_source = 0`
7. COMMIT
8. 提交后 `update_thumbnail(target_id)`（既有函数）

**`batch_id` 生成**：时间戳纳秒 + 进程内原子自增计数，形如 `b{纳秒}-{序号}`，保证唯一且可读。

### 7.3 名称规则（与现状等价）

| 情况 | 结果 |
|---|---|
| 给了 `new_name` | 目标用 `new_name`，`name_source = 0` |
| 未给，目标名是自动名，某个源名有含义 | 目标取该源名（**与现有 `Person::merge` 一致**） |
| 未给，其他情况 | 目标名不变 |

### 7.4 `undo_last_merge_batch`

1. 取 `person_merge_history` 最新一行（`ORDER BY id DESC LIMIT 1`）
2. 取其 `batch_id`：为 NULL → 只撤这一行（**旧数据兼容**）；否则取所有同 `batch_id` 的行
3. 同一事务内逐行还原：重建源人物（原 id、原名、原 `name_source`）→ 把人脸搬回 → 删除历史行
4. 返回**还原的人物数**

既有 `undo_last_merge` 已用「按原 id 重建人物」的做法，重建时注意 `persons` 的 AUTOINCREMENT 不得与现存 id 冲突。

### 7.5 命令层

| 命令 | 变化 |
|---|---|
| `merge_persons_batch(source_ids, target_id, new_name)` | **新增**，返回 `MergeBatchOutcome` |
| `merge_persons(source_id, target_id)` | **改为委托** `merge_batch(vec![source_id], target_id, None)`；签名不变，行为等价，额外写 `batch_id` |
| `undo_last_person_merge()` | **改为委托** `undo_last_merge_batch()`；返回类型 `bool` → `usize`（还原的人物数），前端适配 |
| `has_person_merge_undo()` | 不变 |

**不留两套合并实现**：侧栏单合并＝批次大小 1，于是左栏的合并与撤销也自动获得批次语义。

## 8. 错误处理

| 场景 | 行为 |
|---|---|
| 源或目标不存在 | 后端返回明确错误串，前端 toast 显示，不吞错 |
| 目标落在源集合内 | 同上 |
| 源簇人脸数为 0 | 同上（空簇不是「可合并对象」） |
| 事务中途失败 | 整批回滚，**不留半成品** |
| 撤销时历史行 `face_ids` 为空 | 跳过该行并清理历史行，返回 0，前端提示「无可撤销」 |
| 合并后 photos 层当前人物是被合并掉的源 | 自动切到保留者（沿用 `Person.vue:594-601` 既有逻辑） |

## 9. 数据流

```
进入 People
  └─ Content.vue 检测 level === 'grid' → 渲染 PersonGrid
       └─ PersonGrid 挂载 → getPersonsPage(offset=0) → 渲染第一页
            ├─ 滚动到底 → getPersonsPage(offset=已加载数) → 追加
            ├─ search 变化（去抖 300ms）→ 重新拉第一页
            ├─ 点复选框 → 本地选中集合 → 工具条计数
            ├─ 点格子主体 → level='photos' + libConfig.person.id=id
            │                → Content.vue 切文件网格 → getFileList({personId})
            └─ 合并确认 → mergePersonsBatch()
                     → 成功：重拉第一页 + 清空选中 + toast「已合并 N 个，可撤销」
合并后撤销 → undoLastPersonMerge() → 成功：重拉第一页 + toast
```

## 10. 测试与门禁

### 10.1 Rust（`t_sqlite/person.rs` 内联 `#[cfg(test)] mod tests`）

该文件目前**没有**测试模块；注意 `mod tests;` 会解析到 `src/t_sqlite/person/tests.rs`，所以必须用**内联**模块。

1. 批次合并：人脸迁移、源被删、目标计数、目标封面刷新
2. 名称继承规则（目标自动名 + 源有含义名 → 取源名）
3. 显式 `new_name` → `name_source = 0`
4. 批次撤销：人脸归属还原、源 id 与原名还原、历史行删除
5. 非法输入零写入（重复 id / 目标在源内 / 源不存在 / 空簇源）
6. 旧 `batch_id = NULL` 历史行仍可单条撤销
7. 一批含多个源时，一次撤销全部还原

### 10.2 前端（vitest，`pnpm run test:component`）

- `PersonGrid`：多选态、工具条计数、合并弹框默认保留者＝脸数最多、取消不发请求、提交参数正确
- `usePersonBrowse`：§4.2 的层级迁移规则

### 10.3 门禁

```powershell
cd C:\Users\Admin\Desktop\lap-dev
. .\.tools\pcargo.ps1
cargo test --lib -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
python scripts\count_unwraps.py --check
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_cast_ratchet.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_frontend_gates.ps1
```

前端门禁覆盖 `typecheck` / `typecheck:js` / `typecheck:vue` / `test:all` / `test:component` / `test:locales` / `build`。

**19 个 locale 必须同步新增**（`src-vite/src/locales/*.json`），`test:locales` 为硬门禁。

### 10.4 不通过门禁时的红线

- 不新增依赖
- cast 棘轮只降不升（基线 34/36/53）
- unwrap 棘轮 ≤ 166（当前 154）
- 不做 AB 开关、不做回退兼容层

## 11. 与 P0-1 的关系

A 要实现的 `person_merge_history.batch_id` + 批次合并 + 批次撤销，**正是 P0-1 计划 Task 2 的后端部分**。因此：

| P0-1 原计划 | 调整后 |
|---|---|
| Task 1：迁移（含 `batch_id`）、快照、确认标记 | 迁移 38（`batch_id`）在 **A** 里落地；P0-1 迁移只留 `cluster_snapshots` 表与 `persons.reviewed_at` 列 |
| Task 2：批量合并 + 批次撤销 | **A 已实现**；P0-1 侧只做评测集派生所需的记账接线 |
| Task 3：前端多选/拖拽合并/确认 | 多选合并在 **A** 里；拖拽合并与确认标记仍属 P0-1（确认标记留在左栏） |

**口径不变量不变**：A 不产出任何准确率数字，也不引入任何以目录层级为代理标签的度量。A 记录的合并历史只是**人工干预的事实**，其解释由 P0-1 负责。

## 12. 已知取舍与后续排期

**已知取舍**

1. 网格与左栏各自调用 `getPersonsPage`，同一页数据被查两遍（SQLite 本地读，代价低）。暂不合并两边的取数逻辑，避免大改 `Person.vue`。
2. 人脸封面是 DB 里的 base64 JPEG（`persons.thumbnail`），随分页一起返回；人物极多时内存占用随已加载页数线性增长。沿用左栏既有行为，若成为实际瓶颈再补按需缩略图接口。

**后续排期**

| 代号 | 内容 | 排期 |
|---|---|---|
| **A** | 本设计：人物簇网格 + 多选批量合并 | 先行 |
| **B** | 3D 球形浏览（作为 `PersonGrid` 的另一个 renderer） | A 之后 |
| **C** | 人脸之外的聚类模式（情景类） | 独立 |
| **P0-1** | 人工确认标记、拆分、评测集派生与指标 | 继续独立推进 |

## 13. 未决事项

无阻塞项。本设计待实现。
