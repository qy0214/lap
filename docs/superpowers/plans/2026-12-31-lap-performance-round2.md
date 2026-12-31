# LAP v0.0.13 残余卡顿第二轮根因修复实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:执行实施方案 to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 消除 v0.0.13 之后仍然存在的“越用越慢、点一下就卡”的残余根因：WAL 无界增长、查询逐行相关子查询、缓存被写入风暴整体清空、缩略图逐条写库与后台任务争抢资源、前台重复且不可取消的重型查询；让启动、切相册/文件夹、滚动与后台扫描同时进行时仍保持可交互。

**Architecture:** 以“有界 SQLite 写入 + 共享可见性读模型”为核心：WAL 交给常驻维护线程做周期 PASSIVE/空闲 TRUNCATE 与硬上限背压；所有文件查询共享一次物化的 `visible_folders` / `visible_companions` CTE，去掉逐文件相册/排除/companion 相关子查询，并修复分组切片与延迟分页；缓存改为版本键失效 + 有界淘汰，取消无关写路径的 `bump_catalog_revision`；缩略图元数据改 UPSERT 批量落库，后台扫描/缩略图/嵌入按前台活跃与 WAL 压力节流；前台查询命令统一可取消，前端做同指纹单飞、旧请求取消与事件刷新防抖；最后补齐等价性、EXPLAIN、并发/取消、WAL 行为测试与只读真实验证。

**Tech Stack:** Rust / Tauri 2 / rusqlite(SQLite WAL) / Vue 3 + Pinia / Node test runner / Vitest

**Spec:** 根因证据来自 `docs/performance-engineering.md`（v0.0.13 记录）、第二轮源码只读审查、真实实例只读日志与只读 `EXPLAIN QUERY PLAN`。真实图库只作只读验证材料；计划、提交与文档中不写真实图库的准确率/性能基准数字，结论以合成测试、门禁与日志证据为准。上一轮计划见 `docs/superpowers/plans/2026-12-30-lap-performance-root-fix.md`。

---

## 根因摘要（按对体感的影响排序）

1. **WAL 无界增长使所有读写随运行时间线性恶化。** `configure_write_connection` 设置 `wal_autocheckpoint=0`；`checkpoint_if_idle(false)` 在前台查询活跃（含结束后 1.5s 活动窗口）或 WAL < 32MB 时直接跳过，且只在启动等待与 dirty folder 同步循环中被调用。只做 `PASSIVE`，遇长读快照 busy 后不重试也不升级 `TRUNCATE`；`journal_size_limit` 在 WAL 未重置时无法收缩文件。扫描/缩略图持续写入，运行中实例的 `-wal` 已增长到 GB 级并超过主库，读查询需要遍历不断增长的 WAL 帧，同一全库查询从数秒恶化到十几秒，分组/计数/定位查询恶化到几十秒。
2. **查询仍带逐文件相关子查询，`EXPLAIN` 已证实。** `build_scoped_search_parts` 的 Full 作用域包含 `live_photo_companion_exclusion_condition()`（`NOT IN (SELECT ... FROM afiles primary_file WHERE ... album_scan_predicate)`，对每个 `primary_file` 再跑相册/`json_each` 子查询）、`album_query_predicate`（每行 `EXISTS afolders JOIN albums` + `json_each(albums.excluded_folders)`）、`search_exclusion_condition`（每行查 `afolders`）。`query_files` 计划为 `SCAN a USING INDEX idx_afiles_taken_date` + `CORRELATED SCALAR SUBQUERY`；count 查询为 `SCAN a` 全表带重复逐行谓词；分组文件夹查询 `MATERIALIZE visible_folders` 后仍带同样的逐行子查询。真实库只读统计显示常见快速路径（无排除搜索文件夹、live photo 为 0、专辑 `excluded_folders='[]'`、`small_image_filter=0`）覆盖绝大多数场景，但 SQL 仍无条件执行这些子查询。
3. **分组切片无条件 `GROUP BY a.id` 且每次重建 CTE。** `grouped_files_slice_query` 与 `grouped_file_ids_query` 对每个组切片都重建 `visible_folders` 并按行分组；`defer_page_join` 不支持 `WITH` CTE；`get_grouped_file_position` 额外调用 `query_groups` 与 `get_group_file_ids`，在活跃扫描下随 WAL 增长而恶化。
4. **缓存失效过于粗暴，且缺少计数缓存。** `bump_catalog_revision()` 直接 `GROUP_QUERY_CACHE.clear()`，扫描每个 batch 与大量元数据写路径都会 bump，导致刚算好的组结果立刻失效重建；`get_query_count_and_sum`、可见计数没有版本键缓存可复用。
5. **缩略图元数据逐条 autocommit 写库。** `t_sqlite/thumb.rs::insert()` 每次从池取连接并 `INSERT OR REPLACE INTO athumbs`，保存后 `get_or_create_thumb_locked` 又 `fetch_for_library` 回读；后台扫描同时生成缩略图时形成大量小事务与 WAL 帧，并与前台读竞争。
6. **后台任务不感知前台活跃与 WAL 压力。** 扫描导入、缩略图 worker、嵌入/元数据任务持续抢占写锁与 CPU，前台滚动/切视图时没有 `BackgroundPacer`；Interactive 缩略图请求又必须不被节流。
7. **前台查询无取消且事件刷新风暴。** `get_query_files` / `get_query_count_and_sum` / `get_query_file_ids` / `get_grouped_file_position` 无 `request_id` 取消；同一查询参数在短时间内被重复调用 30+ 次，旧重型查询长期占住读快照，直接阻碍 WAL 重置；`library-total-refreshed`、`refresh-content`、`thumbnail_ready` 会直接触发 `updateContent(true)`，且升级前先清空界面造成闪烁与重复请求。

---

## Global Constraints

- 版本号保持 **0.0.13**：不得修改 `Cargo.toml`、`Cargo.lock`、`package.json`、`tauri.conf.json` 中的版本字段。
- 不触碰用户运行中的旧实例（当前 PID 8824）与桌面文件；允许构建 `src-tauri\target\release\Lap.exe`。
- 真实图库 `%LOCALAPPDATA%\com.julyx10.lap`、`D:\hegre-archives\...`、缩略图缓存：默认严格只读；任何写入、迁移、清理、关闭旧实例、备份前必须先取得用户明确同意。禁止手工删除 `-wal`/`-shm`。
- 保留当前工作区全部未提交改动（v0.0.13 基线 + 上一轮性能修复）；不得覆盖、回退或重排。开始实现前先与用户确认基线提交策略（建议先提交基线，或使用 `Git工作树` 技能建独立 worktree）。
- Rust 构建/测试前先 dot-source `C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1`；测试串行：环境变量 `RUST_TEST_THREADS=1`，命令追加 `--test-threads=1`。
- 前端门禁：`powershell -NoProfile -ExecutionPolicy Bypass -File .verify\run_frontend_gates.ps1`；发布构建：`powershell -NoProfile -ExecutionPolicy Bypass -File .verify\run_release_build.ps1`（约 8–11 分钟，仅在 Task 6 全量验证执行一次）。
- 遵循 TDD：每个任务先写失败测试，再实现，再跑该任务测试子集；每个任务独立 commit（Conventional Commits，遵循项目提交规范）。
- 所有 SQL 改写必须以“旧实现 vs 新实现结果集完全相同”的等价性测试与 `EXPLAIN QUERY PLAN` 断言证明；禁止用跳过功能、关闭扫描或删除历史数据换速度。
- 不记录真实图库的准确率/性能基准数字到文档或提交信息。

---

## 执行前准备（需用户确认）

- [x] **Step 0.1: 确认基线提交策略与执行方式。** 当前工作区有 30+ 个未提交改动（v0.0.13 基线 + 第一轮 Task 1–10）。建议在开始前先将现有改动作为一个基线 commit 提交（或由用户选择在独立 worktree 执行），避免第二轮每个任务 commit 混入第一轮改动。等待用户确认后再执行任何代码修改或提交。
- [x] **Step 0.2: 记录当前门禁基线（不修改图库）。** 仅在用户确认后执行：dot-source `.tools\pcargo.ps1`，串行跑 `cargo test` 全量并记录通过数；`git rev-parse HEAD` 与 `git status --short` 留档。不得在此阶段运行发布构建或触碰真实图库。（注：以 Task 1 提交 `f81fbdaa` 与后续串行全量为基线口径）

---

### Task 1: WAL 自动治理与后台写入背压

**Files:**
- Modify: `src-tauri/src/t_sqlite.rs`（PRAGMA、checkpoint 计划/执行、池空闲释放、常量与测试）
- Modify: `src-tauri/src/t_utils.rs`（常驻 WAL 维护线程；已有 checkpoint 调用点复用新接口）
- Modify: `src-tauri/src/lib.rs`（setup 中启动维护线程）
- Modify: `src-tauri/src/t_query_timing.rs`（如有必要补充后台活动判定测试，不改现有 `foreground_query_active` 语义）
- Test: `src-tauri/src/t_sqlite.rs` 内 `#[cfg(test)] mod tests` + `src-tauri/tests/` 下如已有 WAL 集成测试则扩展

**Interfaces:**
```rust
// t_sqlite.rs
pub const WAL_SOFT_CHECKPOINT_BYTES: u64 = 32 * 1024 * 1024;
pub const WAL_TRUNCATE_THRESHOLD_BYTES: u64 = 256 * 1024 * 1024;
pub const WAL_HARD_PAUSE_BYTES: u64 = 512 * 1024 * 1024;
pub const WAL_AUTOCHECKPOINT_PAGES: i64 = 1000;
pub const WAL_MAINTENANCE_TICK: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointMode { Passive, Truncate }

/// WAL < soft -> None; soft <= wal < truncate -> Some(Passive)
/// (unless foreground active -> None for Passive? 见规则);
/// wal >= truncate && !foreground_active -> Some(Truncate);
/// wal >= truncate && foreground_active -> Some(Passive).
pub fn plan_checkpoint(wal_bytes: u64, foreground_active: bool) -> Option<CheckpointMode>;

/// 硬上限迟滞：wal >= hard -> true；已暂停时 wal <= soft -> false；否则保持原值。
pub fn next_background_pause(was_paused: bool, wal_bytes: u64) -> bool;
pub fn background_writes_paused() -> bool; // 读原子量
pub fn set_background_writes_paused(paused: bool); // 供维护线程写入，测试可重置

pub fn wal_size_bytes() -> u64; // 当前 catalog 的 db-wal 大小，缺失返回 0
pub fn checkpoint_with_mode(mode: CheckpointMode) -> Result<CheckpointOutcome, String>;
// PASSIVE / TRUNCATE 复用现有 busy_timeout=250ms 与 busy->CheckpointOutcome::Busy 逻辑

/// 只释放池中空闲连接，不动 GROUP_QUERY_CACHE / SEARCH_INDEX_CACHE。
pub(crate) fn release_idle_connections();
```
- 维护线程签名：`pub fn start_wal_maintenance(app_handle: tauri::AppHandle)`；线程名 `wal-maintenance`；每 `WAL_MAINTENANCE_TICK` 读取 `wal_size_bytes()` 与 `foreground_query_active()`，调用 `plan_checkpoint`；`Passive` 失败/busy 时下个 tick 重试；`Truncate` 前调用 `release_idle_connections()`；更新 `set_background_writes_paused(next_background_pause(...))`；每 30s 或 WAL 越过阈值时 `log::info!("[wal] ...")` 输出大小与模式（仅合成/本机日志，不写入文档基准）。
- 恢复安全网：`configure_write_connection` 中将 `PRAGMA wal_autocheckpoint = 0` 改为 `PRAGMA wal_autocheckpoint = 1000;`，保留 `journal_size_limit = 67108864`、`synchronous = NORMAL`、`foreign_keys = ON`、`busy_timeout = 5s`。检查 `setup_conn` 是否也设置 PRAGMA，确保读写连接一致。
- 旧 `checkpoint_if_idle(force)` 保留给已有调用点与测试，但内部改为调用 `plan_checkpoint`/`checkpoint_with_mode`，不再静默永久跳过；`WAL_CHECKPOINT_THRESHOLD_BYTES` 作为兼容别名等于 `WAL_SOFT_CHECKPOINT_BYTES`。

**Steps:**
- [x] **1.1 先写失败测试（`t_sqlite.rs` 单元测试）。**
  - `plan_checkpoint`：`0`/`soft-1` -> `None`；`soft` 且前台空闲 -> `Passive`；`truncate` 且前台空闲 -> `Truncate`；`truncate` 且前台活跃 -> `Passive`；`hard` 且前台空闲 -> `Truncate`。
  - `next_background_pause`：`(false, hard)` -> `true`；`(true, truncate)` -> `true`（迟滞）；`(true, soft)` -> `false`；`(true, soft+1)` -> `true`；`(false, soft-1)` -> `false`。
  - `configure_write_connection` 后 `PRAGMA wal_autocheckpoint` 返回 `1000`（使用临时库连接）。
  - `release_idle_connections` 不清空 `GROUP_QUERY_CACHE`/`SEARCH_INDEX_CACHE`；`clear_conn_pool` 仍清空（回归旧行为）。
  - 集成测试（临时目录独立 DB，不触碰真实库）：关闭 autocheckpoint 或写入足够数据使 `-wal` 超过测试阈值（测试内可注入小阈值，例如通过 `checkpoint_with_mode(Truncate)`），验证 TRUNCATE 后 `wal_size_bytes()` 收缩到接近 0，且数据完整（`PRAGMA integrity_check` 返回 ok）。
- [x] **1.2 运行失败测试确认红灯。** 在 dot-source `.tools\pcargo.ps1` 后执行：
  `$env:RUST_TEST_THREADS='1'; cargo test --manifest-path src-tauri/Cargo.toml wal_ -- --test-threads=1 --nocapture`（按实际测试名调整过滤）。
- [x] **1.3 实现常量、`plan_checkpoint`、`next_background_pause`、`wal_size_bytes`、`checkpoint_with_mode`、`release_idle_connections`，改造 `checkpoint_if_idle` 与 PRAGMA。**
- [x] **1.4 在 `t_utils.rs`/`lib.rs` 启动常驻维护线程，并让现有启动等待/文件夹同步调用点使用新接口。** 确保线程异常不 panic 整个进程（循环内记录错误后继续），应用退出时无 busy loop（可用 `app_handle` 或退出原子；若现有生命周期没有退出信号，使用弱引用/`try_state` 探测，避免测试环境启动线程）。
- [x] **1.5 重跑 Task 1 测试并确认绿灯；运行 `cargo test --manifest-path src-tauri/Cargo.toml t_sqlite -- --test-threads=1` 回归。**
- [x] **1.6 提交。** 建议信息：`fix(sqlite): bound WAL growth with maintenance checkpoints and write backpressure`。

---

### Task 2: 查询可见性作用域重写（共享物化 CTE + 分组切片快路径）

**Files:**
- Modify: `src-tauri/src/t_sqlite_query.rs`（`build_visibility_sql`、`build_scoped_search_parts`、`get_query_count_and_sum`、`get_grouped_file_position`、`get_query_file_ids`）
- Modify: `src-tauri/src/t_sqlite/group_queries.rs`（`visible_folder_cte`、`build_group_query_parts`、`build_grouped_file_ids_query`、`build_grouped_files_slice_query`、`grouped_file_ids_on`、`grouped_files_slice_on`）
- Modify: `src-tauri/src/t_sqlite_paging.rs`（`defer_page_join` 支持 WITH CTE 前缀）
- Modify: `src-tauri/src/t_sqlite/file.rs`（`query_files_on`、`get_library_visible_counts_on`、`get_query_files`、`get_query_file_ids`）
- Test: 上述模块内 `#[cfg(test)] mod tests` + 新增 `src-tauri/tests/query_visibility_equivalence.rs`（临时目录独立数据库）

**Interfaces:**
```rust
// t_sqlite_query.rs
pub(crate) struct VisibilitySql {
    pub cte: String,              // 以 "WITH " 开头的完整 CTE 前缀
    pub params: Vec<Box<dyn ToSql>>,
}

/// 生成共享可见性 CTE：visible_folders（每个文件夹一行，含 album 属性与
/// search exclusion 结果）与 visible_companions（distinct live_photo_video_id，
/// 仅包含通过相册/排除规则的 primary file）。调用方必须把 params 按出现顺序
/// 与自身条件参数拼接；本函数不拼接最终 WHERE。
pub(crate) fn build_visibility_sql(
    params: &QueryParams,
    search_index: bool,
) -> Result<VisibilitySql, String>;

/// 生成用于当前查询的文件级条件（不含相册/排除/companion 相关子查询）：
/// 返回 (joins, conditions, sql_params)。joins 形如 ["JOIN visible_folders vf ON a.folder_id = vf.folder_id"]，
/// conditions 使用 `NOT EXISTS (SELECT 1 FROM visible_companions vc WHERE vc.video_id = a.id)`
/// 与 scoped media predicate（针对 vf），参数不重复 CTE 参数。
pub(crate) fn build_visibility_scoped_parts(
    params: &QueryParams,
    search_index: bool,
    scope: SearchScope,
    file_alias: &str,
    folder_scope_alias: &str,
) -> Result<(Vec<String>, Vec<String>, Vec<Box<dyn ToSql>>), String>;
```

```rust
// t_sqlite/group_queries.rs
/// 组切片不再重建 visible_folders，也不再无条件 GROUP BY a.id。
/// folder_ids = Some(ids) 时直接约束 a.folder_id IN (...)；None（unknown-folder）
/// 使用 vf.path IS NULL 约束。只有 person 扇出需要 GROUP BY a.id。
fn build_grouped_files_slice_query(
    params: &QueryParams,
    search_index: bool,
    folder_ref: &FolderGroupRef,
) -> Result<(String, Vec<Box<dyn ToSql>>), String>;
fn build_grouped_file_ids_query(
    params: &QueryParams,
    search_index: bool,
    folder_ref: &FolderGroupRef,
) -> Result<(String, Vec<Box<dyn ToSql>>), String>;

/// 兼容现有调用：内部先 resolve_folder_group 再走上述构建器。
pub(crate) fn grouped_files_slice_on(
    conn: &Connection,
    params: &QueryParams,
    offset: i64,
    limit: i64,
    group_id: &str,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<(Vec<AFile>, Vec<i64>)>, String>;
pub(crate) fn grouped_file_ids_on(
    conn: &Connection,
    params: &QueryParams,
    group_id: &str,
) -> Result<Vec<i64>, String>;
```

```rust
// t_sqlite_paging.rs
/// 解析 SQL 开头的 WITH [RECURSIVE] ... 前缀（支持 CTE 体内的括号与字符串），
/// 返回 (cte_prefix, body)；无 WITH 时返回 ("", sql)。
pub fn split_with_prefix(sql: &str) -> (&str, &str);
/// 保持签名 `pub fn defer_page_join(sql: &str) -> Option<String>`；
/// 对带 WITH 前缀的 SQL，把 CTE 前缀放在外层，仅改写 body 的 FROM/ORDER BY/LIMIT，
/// 且 CTE 在结果 SQL 中只出现一次。
```

**语义规则（必须由等价性测试锁定）：**
- `visible_folders`：逐行判定与旧 `search_exclusion_condition`、`album_query_predicate` 的文件夹作用域、`NOT album_folder_excluded_predicate` 完全一致；含 `albums.file_types`、`small_image_filter`；保留 Windows `\` 与 `/` 分隔符替换、`char(92)`、路径前缀 `instr` 规则；`excluded_folders` 为 `'[]'`/NULL 时不得执行逐行 `json_each` 浪费（用 `CASE`/`WHERE json_array_length(...) > 0` 语义等价快路径）。
- `visible_companions`：只有当存在 `live_photo_video_id IS NOT NULL` 的文件时才可能非空；集合必须与旧 `live_photo_companion_exclusion_condition()` 的排除集合完全一致（alias 由 `primary_file` 映射到 CTE 内文件别名；相册条件用 CTE 内同一规则判定，不得偷换为仅按文件类型）。
- 文件级 Full 作用域：用 `JOIN visible_folders vf` + `NOT EXISTS visible_companions` + `scoped_album_media_predicate` 取代原 `album_query_predicate`/`live_photo_companion_exclusion_condition`/`search_exclusion_condition`；`FolderOnly` 仍用 `visible_folders`（或等价文件夹 CTE）且不做逐文件相册子查询；`FileOnly` 使用 `JOIN visible_folders` 并保留调用的文件条件（列表/分组函数传入各自的 file 条件）。
- `person_id > 0` 的 `faces` 扇出仍保留去重语义（COUNT 子查询/切片按需 `GROUP BY`/DISTINCT），`grouped_files_slice_query` 在无扇出且无重复 join 时**移除** `GROUP BY a.id`；`grouped_file_ids_query` 同样仅在 `person_id > 0` 时保留去重。
- `get_grouped_file_position` 复用缓存的分组结果（Task 3）与组切片/组 id 查询，避免再次构造旧相关子查询 SQL。

**Steps:**
- [x] **2.1 写等价性测试 harness（先红灯）。** 在 `src-tauri/tests/query_visibility_equivalence.rs` 用 `Connection::open_in_memory()` + 与生产一致的 schema（`PRAGMA foreign_keys=ON`）创建数据，覆盖矩阵：
  - 文件夹：正常、无 album、album `excluded_folders` 命中/未命中/子路径/反斜杠与斜杠混合、`file_types` 各 bit（1/2/4/3/7）、`small_image_filter=0` 与非 0、`is_excluded_from_search=0/1` 精确与子树、搜索路径条件、缺失父文件夹、重复 `folder.path`。
  - 文件：photo/video、宽高 <=0、live photo primary+video companion（同 folder/跨 folder、primary 不可见）、person 多行扇出、favorite/rating/date/tag 等过滤。
  - 或然保留旧实现为 `#[cfg(test)] mod legacy_oracle`（复制旧谓词函数，不改生产代码），对每个 `QueryParams` 组合断言：`get_query_files`（不同 offset/limit、`limit=0`）、`get_query_count_and_sum`、`get_query_file_ids`、`get_library_visible_counts_on`、`get_grouped_query_rows_cancellable` 的组列表/每个组切片文件/组文件 id/位置，新旧结果完全一致（id 顺序、count、sum、组 label/sort）。
  - 单独断言 `small_image_filter` 对 video 与 photo 的不同规则、`excluded_folders` 只能是 JSON 数组字符串、album 缺失时的行为。
- [x] **2.2 写 `EXPLAIN QUERY PLAN` 断言与 paging 单测。**
  - `split_with_prefix`：无 WITH、单个 MATERIALIZED CTE、多个 CTE、CTE 体内含子查询括号与字符串字面量 `')'`、`WITH RECURSIVE`；`defer_page_join` 对 WITH SQL 输出中 CTE 出现次数为 1，外层 SELECT 正确 LIMIT/OFFSET。
  - 查询计划断言（内存库足够，SQLite 版本与生产一致）：Full `query_files`/count/visible counts 计划中不再出现 `SCAN primary_file`、不再有对 `afiles` 每行执行的 `CORRELATED SCALAR SUBQUERY` 带 `json_each`；出现 `MATERIALIZED` 的 `visible_folders`/`visible_companions`；分组切片查询使用 `idx_afiles_folder_id`（或 PK 等值）且无 `TEMP B-TREE FOR GROUP BY`；普通全量 count 使用一次可见性扫描而非逐行相关子查询。
- [x] **2.3 实现 `build_visibility_sql` / `build_visibility_scoped_parts` 并接入 `build_scoped_search_parts` 及其调用方。** 保持 `SearchScope` 语义不变；旧 predicate helper 保留给未迁移的内部调用方与 oracle，迁移完成后检查是否仍需 `#[allow(dead_code)]`。
- [x] **2.4 用共享可见性 SQL 重写 `get_query_count_and_sum`、`get_query_file_ids`、`get_library_visible_counts_on`、`query_files_on` 及其延迟分页路径；修复 `defer_page_join` 的 WITH 前缀支持。** 确保 `query_files_on` 的 `limit=0` 语义（当前日志显示被多次调用）保持旧行为，且不多做一次排序。
- [x] **2.5 重写 `group_queries.rs`：** 复用 `build_visibility_sql`；移除重复的 `visible_folder_cte` 旧实现；组切片/组 id 走 `FolderGroupRef` 参数，文件夹组单 id 直接 `a.folder_id = ?`（动态 SQL 中 `FolderIds(ids)` 多 id 用 `IN`，`NoMatch` 返回空结果）；`UnknownPathGroup` 保留 `path IS NULL OR path='unknown-folder'` 语义；person 扇出才去重。
- [x] **2.6 运行等价性测试、paging 测试与 Task 2 相关回归：**
  `$env:RUST_TEST_THREADS='1'; cargo test --manifest-path src-tauri/Cargo.toml --test query_visibility_equivalence -- --test-threads=1 --nocapture`
  再跑 `cargo test --manifest-path src-tauri/Cargo.toml t_sqlite -- --test-threads=1` 与 `cargo test --manifest-path src-tauri/Cargo.toml group_queries -- --test-threads=1`。
- [x] **2.7 提交。** 建议信息：`perf(query): share materialized visibility CTEs and drop correlated per-file subqueries`。

---

### Task 3: 版本键缓存、COUNT/可见计数缓存与写路径失效范围收敛

**Files:**
- Modify: `src-tauri/src/t_sqlite.rs`（`RevisionCache`、缓存常量、`bump_catalog_revision`、`clear_conn_pool`、测试）
- Modify: `src-tauri/src/t_sqlite_query.rs`（`get_query_count_and_sum`、`get_query_file_ids` 复用缓存或只读连接）
- Modify: `src-tauri/src/t_sqlite/group_queries.rs`（`cached_query_groups` 改用版本键缓存接口）
- Modify: `src-tauri/src/t_sqlite/file.rs`（`get_library_visible_counts_on` 缓存、审计 `bump_catalog_revision` 调用点）
- 其他 `bump_catalog_revision` 调用模块（如 embedding/face/scene/thumbnail 写入模块）按审计结果收敛
- Test: `src-tauri/src/t_sqlite.rs`、`t_sqlite_query.rs`、`t_sqlite/file.rs` 内 `#[cfg(test)]`

**Interfaces:**
```rust
// t_sqlite.rs
pub(crate) const GROUP_QUERY_CACHE_LIMIT: usize = 16;
pub(crate) const COUNT_QUERY_CACHE_LIMIT: usize = 64;
pub(crate) const VISIBLE_COUNT_CACHE_LIMIT: usize = 16;

/// 按 (db_key, revision, key) 校验的 FIFO/LRU 有界缓存；revision 变化即视为
/// 未命中，但不清空已有内存（新插入自然顶替最旧项）。所有访问加 Mutex。
pub(crate) struct RevisionCache<T> { /* entries, limit, hits/misses 仅测试可读 */ }
impl<T> RevisionCache<T> {
    pub(crate) fn new(limit: usize) -> Self;
    pub(crate) fn get(&mut self, db_key: &str, revision: u64, key: &str) -> Option<&T>; // 命中提升 LRU
    pub(crate) fn insert(&mut self, db_key: String, revision: u64, key: String, value: T);
    pub(crate) fn len(&self) -> usize;
    pub(crate) fn clear(&mut self);
}

static GROUP_QUERY_CACHE: Mutex<RevisionCache<Vec<QueryGroup>>> ...
static COUNT_QUERY_CACHE: Mutex<RevisionCache<(i64, i64)>> ...
static VISIBLE_COUNT_CACHE: Mutex<RevisionCache<LibraryVisibleCounts>> ...

pub(crate) fn cached_group_query(db_key: &str, key: &str) -> Option<Vec<QueryGroup>>;
pub(crate) fn store_group_query(db_key: &str, key: String, groups: Vec<QueryGroup>);
pub(crate) fn cached_query_count(db_key: &str, key: &str) -> Option<(i64, i64)>;
pub(crate) fn store_query_count(db_key: &str, key: String, value: (i64, i64));
pub(crate) fn cached_visible_counts(db_key: &str, library_id: Option<&str>) -> Option<LibraryVisibleCounts>;
pub(crate) fn store_visible_counts(db_key: &str, library_id: Option<&str>, value: LibraryVisibleCounts);

pub(crate) fn catalog_db_key() -> String; // current_db_key() 的稳定实现，测试路径/库 id 隔离
pub(crate) fn bump_catalog_revision(); // 仅 fetch_add(1)；不再 clear 任何缓存
```
- `COUNT_QUERY_CACHE` 键 = 规范化参数 JSON（`QueryParams` 参数序列化或逐字段稳定拼接，避免 Debug 顺序不稳定）；`VISIBLE_COUNT_CACHE` 同时受 `today`（On This Day 计数依赖日期）影响，键包含 `chrono::Local::now().format("%Y-%m-%d")`。
- 缓存写入必须发生在事务提交并 bump 之后，或只在只读连接查询后写入；读取缓存前先取当前 `catalog_revision()` 与 `catalog_db_key()`，避免用旧 revision 写入覆盖新结果（在 Mutex 内比较 revision）。
- `clear_conn_pool` 保留清缓存行为（切换/关闭图库时语义不变）；`bump_catalog_revision` 不再清空。

**Steps:**
- [x] **3.1 先写失败测试。**
  - `RevisionCache`：同 revision 命中并提升 LRU；revision +1 后旧项 miss；插入超过 limit 淘汰最旧；`db_key` 不同互不命中；`clear()` 后为空。
  - `bump_catalog_revision` 后 `cached_group_query`/`cached_query_count`/`cached_visible_counts` 均 miss；重复查询同一参数只计算一次（用测试计数器或查询 `hits/misses`），bump 后再计算一次；`clear_conn_pool` 后 miss。
  - 并发/释放安全：获取缓存值克隆后释放锁，不在持有 Mutex 时打开连接或执行 SQL。
- [x] **3.2 实现 `RevisionCache` 与三个缓存及存取函数；迁移 `group_queries.rs::cached_query_groups` 和 `get_query_count_and_sum`、`get_library_visible_counts_on`。** 注意 `get_library_visible_counts_on(conn)` 有传入明确连接（可能只读打开其他库）：带 `conn` 版本需按该库路径/传入 library id 键隔离，无 id 时可用 `current_db_key`；不要在传入外部连接时盲目使用当前默认库缓存。
- [x] **3.3 审计全部 `bump_catalog_revision()` 调用点。** 逐个列出其写入的表与受影响查询：
  - 影响 `query_files`/分组/count/可见计数/搜索/timeline 结果的写入（afiles 任何查询字段、afolders、albums、afile_tags、faces、scene_members、live_photo/raw_jpeg 配对、rename/delete/import/元数据解析）必须保留 bump。
  - 仅写 embedding 向量/向量索引、缩略图状态（非 `athumbs` 之外影响文件查询的字段）、缓存表、日志/进度表的写入不得 bump；对 `athumbs` 相关写路径确认无 bump。
  - 对同一逻辑操作内多次写入只 bump 一次；批量 flush 在提交后 bump 一次（Task 4 会进一步合并缩略图 batch 与 WAL 背压）。
  - 对每个移除的调用点加回归测试：执行该写路径后 `catalog_revision()` 不变；对保留的关键写路径断言 revision 递增。
- [x] **3.4 运行 Task 3 测试与回归：** `cargo test --manifest-path src-tauri/Cargo.toml t_sqlite -- --test-threads=1`、`cargo test --manifest-path src-tauri/Cargo.toml group_queries -- --test-threads=1`、`cargo test --manifest-path src-tauri/Cargo.toml query -- --test-threads=1`（均先 dot-source 与 `RUST_TEST_THREADS=1`）。
- [x] **3.5 提交。** 建议信息：`perf(cache): version-key catalog caches and narrow revision bumps`。

---

### Task 4: 缩略图元数据批量 UPSERT 与后台写入节流

**Files:**
- Modify: `src-tauri/src/t_sqlite/thumb.rs`（`insert_with_conn`、待写队列、批量 flush、读前 flush、单事务批量写）
- Modify: `src-tauri/src/t_sqlite/thumb.rs` / `src-tauri/src/t_thumb.rs`（`get_or_create_thumb_locked` 保存后不再回读；读取 API flush）
- Modify: `src-tauri/src/t_thumb_queue.rs`（批处理 flush、Interactive 绕过节流、后台优先级受 pacer/背压控制）
- Modify: `src-tauri/src/t_utils.rs`（扫描循环、`sync_dirty_folders_by_mtime`、`schedule_synced_file_processing` 接入 pacer/背压）
- 新增: `src-tauri/src/t_background_pacer.rs`（或复用 `t_query_timing.rs`，若新建需在 `lib.rs` 声明模块）
- Test: 上述模块内 `#[cfg(test)]` + `src-tauri/tests/thumb_batch_write.rs`

**Interfaces:**
```rust
// t_sqlite/thumb.rs
/// 现有 AThumb::insert() 的 SQL 抽成可复用单连接写入；保留 INSERT OR REPLACE 语义。
pub(super) fn insert_thumb_with_conn(conn: &Connection, thumb: &AThumb) -> rusqlite::Result<usize>;

pub(crate) struct PendingThumbUpsert {
    pub library_id: String,   // 目标库 id；写入时按该库路径落库，禁止落到当前默认库
    pub thumb: AThumb,
}

/// 入队一条元数据写；达到 BATCH_SIZE 或最老条目超 FLUSH_INTERVAL_MS 时由调用方/worker 触发 flush。
pub(crate) fn queue_thumb_upsert(library_id: &str, thumb: AThumb);
pub(crate) const THUMB_UPSERT_BATCH_SIZE: usize = 64;
pub(crate) const THUMB_UPSERT_FLUSH_INTERVAL_MS: u64 = 200;

/// 将当前队列按 library_id 分组，每库一个事务批量 UPSERT；
/// 某行因外键（文件已被删除）失败时跳过该行并继续其余行，最后记录跳过数；
/// 其他错误返回 Err 并保留未成功条目（或安全回滚后恢复队列，避免丢数据）。
pub(crate) fn flush_pending_thumb_upserts() -> Result<usize, String>;
pub(crate) fn pending_thumb_upsert_count() -> usize;

// AThumb 保存路径
pub fn get_thumb_if_available(...); // 实现开头先 flush_pending_thumb_upserts()（仅当前库路径相关队列）
pub(super) fn get_or_create_thumb_locked(...) -> Result<Option<AThumb>, String>;
// 保存成功后直接把已构造的 AThumb 返回，不再 fetch_for_library 回读。
```

```rust
// t_background_pacer.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundWork { Scan, FolderSync, ThumbBackground, Embedding }

pub struct BackgroundPacer { /* base_interval, last_run */ }
impl BackgroundPacer {
    pub fn new(base_interval: Duration) -> Self;
    /// 返回本次后台工作前应等待的时间；受 WAL 硬上限背压与前台活跃窗口影响。
    pub fn delay_before(&mut self, work: BackgroundWork) -> Duration;
}

/// 暂停期间可被唤醒等待的共享 helper（轮询 100-250ms 即可，勿忙等）：
/// 硬上限 -> 等待；降到 soft 以下自动恢复。Interactive 缩略图不得调用。
pub fn wait_while_background_paused(timeout: Duration) -> bool;
pub fn should_pace_background() -> bool; // foreground_query_active() || background_writes_paused()
```
- **缩略图批写规则：**
  - `get_or_create_thumb_locked` 保存成功后直接返回内存中的 `AThumb`，不再 `fetch_for_library` 回读；保存动作改为 `queue_thumb_upsert`（根据当前库 id，非默认库时用对应 library_id）。Interactive 请求在返回给前端前只需保证“读己之写”：若紧接着有读取，先 flush 对应库队列；若本轮直接返回内存对象，可不等待其它库/其它条目。
  - `flush_pending_thumb_upserts` 按 `library_id` 打开对应 DB 路径（`t_storage::get_library_db_path`），每库单事务，预先 prepare 语句并循环执行；不得用当前默认库连接写其它库。遇到 `PRAGMA foreign_keys` 的约束错误（`SQLITE_CONSTRAINT_FOREIGNKEY`）只跳过当前行并继续，同时写 `log::debug!` 计数；事务提交后 bump catalog revision 不适用（缩略图不影响文件查询，若已有不 bump 则保持）。
  - 触发 flush：队列长度达到 `THUMB_UPSERT_BATCH_SIZE`；`t_thumb_queue` worker 每轮批量任务结束、空闲等待前；任何 `get_thumb*` / `fetch*` 读取路径开始前；`get_or_create_thumb_locked` 需要从 DB 读取旧行前。`t_thumb_queue` 空闲时以不超过 `THUMB_UPSERT_FLUSH_INTERVAL_MS` 的间隔 flush。
  - 交互式缩略图（`ThumbPriority::Interactive`）始终优先处理且不受 `BackgroundWork`/背压暂停；即使 WAL 处于 hard pause，也必须允许 Interactive 的入队与落库（单条或小批），不得让前台缩略图卡住。
- **后台节流规则：**
  - `BackgroundPacer::delay_before(Scan/FolderSync/ThumbBackground/Embedding)`：WAL `background_writes_paused()` 为 true 时返回等待时长（≥200ms）；前台活跃时在基础间隔上追加退避（例如 Scan 每次目录/批次之间 50-200ms，ThumbBackground 每张之间 10-100ms，Embedding 每批之间 100-500ms，具体值集中在常量中，测试用可注入短间隔）；前台空闲且 WAL 正常时为 0。
  - `sync_dirty_folders_by_mtime` 每文件夹循环、`schedule_synced_file_processing` 派发任务循环、扫描导入 batch 提交前、嵌入 worker 每批开始前调用；Interactive 缩略图路径、保存当前前台请求的立即写入、用户手动触发操作不得被暂停。
  - 背压等待必须在锁外/事务外进行；不得在持有 SQLite 写事务或 `CONN_POOL`/缓存 Mutex 时 sleep（避免阻塞前台查询与 checkpoint）。

**Steps:**
- [x] **4.1 先写失败测试（`src-tauri/tests/thumb_batch_write.rs`）。**
  - 入队 100 条（同一库）并 `flush_pending_thumb_upserts`：断言全部写入成功、发生在同一事务内（可统计写事务次数/用 hook 或测试计数器）、`pending_thumb_upsert_count()==0`。
  - 两个使用不同临时 DB 路径的 library_id：flush 后各自库中只有自己的行，默认库不收到跨库行。
  - 文件行在入队后被删除：flush 跳过该 FK 失败行，其余行仍提交成功，后续队列不残留脏条目。
  - 读己之写：保存缩略图元数据后立即调用读取 API 能读到（读取前 flush 生效）；`get_or_create_thumb_locked` 保存后不额外执行 `fetch_for_library`（可用 SQL 计数或测试 spy 验证回读次数为 0）。
  - `BackgroundPacer`：WAL hard pause 时后台工作返回非零等待且 `wait_while_background_paused` 可被设置恢复后结束；前台活跃返回退避；空闲返回 0；Interactive 路径在 hard pause 下仍完成。
  - 缩略图 UPSERT 不改变 `catalog_revision()`；flush 失败（非 FK 错误）不会永久丢失队列条目。
- [x] **4.2 实现 `insert_thumb_with_conn`、待写队列、按库分组事务 flush、FK 单行跳过、安全回滚恢复队列。**
- [x] **4.3 改造 `get_or_create_thumb_locked` 保存后直接返回，读取入口先 flush；接入 `t_thumb_queue` 批量 flush 与优先级调度（Interactive 不受节流）。**
- [x] **4.4 实现 `t_background_pacer.rs` 并在扫描/folder sync/缩略图后台/embedding 循环接入；在写入循环中检查 `background_writes_paused()` 与 `should_pace_background()`，确保所有 sleep 在事务与锁外。**
- [x] **4.5 运行 Task 4 测试与回归：** `cargo test --manifest-path src-tauri/Cargo.toml --test thumb_batch_write -- --test-threads=1`、`cargo test --manifest-path src-tauri/Cargo.toml thumb -- --test-threads=1`、`cargo test --manifest-path src-tauri/Cargo.toml background -- --test-threads=1`；检查没有新增 `unwrap()` 于锁/线程路径。
- [x] **4.6 提交。** 建议信息：`perf(thumbs): batch metadata upserts and pace background writes`。

---

### Task 5: 前台查询后端取消 + 前端查询编排与事件防抖

**Files:**
- Modify: `src-tauri/src/t_cmds.rs`（`get_query_files`、`get_query_count_and_sum`、`get_query_file_ids`、`get_grouped_file_position` 的 `request_id` 取消与 `Option` 返回）
- Modify: `src-tauri/src/t_sqlite/file.rs`（`get_query_files_cancellable` 等可取消变体；`query_files_on` / row loop 取消检查）
- Modify: `src-tauri/src/t_sqlite_query.rs`（`get_query_count_and_sum_cancellable`、`get_query_file_ids_cancellable`、`get_grouped_file_position_cancellable`）
- Modify: `src-tauri/src/t_sqlite/group_queries.rs`（必要时组切片取消检查）
- Modify: `src-vite/src/common/api.js`（四个查询 API 传递 `request_id`）
- Modify: `src-vite/src/common/queryOrchestrator.js`（新增 `ContentQueryCoordinator`、`CoalescedUpdater`）
- Modify: `src-vite/src/components/Content.vue`（接入协调器、事件刷新防抖、保留旧视图直到新数据就绪）
- Test: `src-tauri/src/t_cmds.rs` / `file.rs` 单元测试；`src-vite/tests/content-query-orchestration.test.mjs`

**Interfaces:**
```rust
// t_cmds.rs
// 与现有 get_grouped_query_rows(..., request_id: Option<String>) -> Result<Option<_>, String> 一致：
// 取消注册/清理必须用 Drop guard，任何错误路径与 panic unwind 都移除 map 条目。
pub async fn get_query_files(
    params: QueryParams, offset: i64, limit: i64, request_id: Option<String>,
) -> Result<Option<Vec<AFile>>, String>;

pub async fn get_query_count_and_sum(
    params: QueryParams, request_id: Option<String>,
) -> Result<Option<(i64, i64)>, String>;

pub async fn get_query_file_ids(
    params: QueryParams, request_id: Option<String>,
) -> Result<Option<Vec<i64>>, String>;

// 取消与“未找到”均返回 None；前端不需要区分。
pub async fn get_grouped_file_position(
    params: QueryParams, file_id: i64, request_id: Option<String>,
) -> Result<Option<i64>, String>;
```
```rust
// file.rs / t_sqlite_query.rs
pub fn get_query_files_cancellable(
    params: &QueryParams, offset: i64, limit: i64,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<Vec<AFile>>, String>;
pub fn get_query_count_and_sum_cancellable(
    params: &QueryParams, cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<(i64, i64)>, String>;
pub fn get_query_file_ids_cancellable(
    params: &QueryParams, cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<Vec<i64>>, String>;
pub fn get_grouped_file_position_cancellable(
    params: &QueryParams, file_id: i64, cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<i64>, String>;
// 原有无取消签名保留，委托给 cancellable(..., None) 并 unwrap 为原返回类型（不破坏现有调用/测试）。
```
- 取消语义：执行 SQL 前检查一次 flag（已取消则直接返回 `Ok(None)`，不打开读快照）；逐行迭代的查询（`query_files`、`get_query_file_ids`、组切片）每行检查，命中即停止并返回 `Ok(None)`；单行聚合查询至少在开始前与完成后检查，若取消则返回 `Ok(None)`（若底层 API 可用 `Connection::get_interrupt_handle` 且不引入新 feature，可在独立 watcher 中 interrupt；否则保持检查语义并确保不返回部分错误结果）。取消不是错误，不写 ERROR 日志；查询计时 `scope.finish` 记录 0 行/取消状态可保留现有格式。
- 前端 API：`getQueryFiles(params, offset, limit, requestId)`、`getQueryCountAndSum(params, requestId)`、`getQueryFileIds(params, requestId)`、`getGroupedFilePosition(params, fileId, requestId)` 仅在 `requestId` 存在时传 `request_id`；保留旧参数省略兼容（例如 `requestId = undefined` 时后端 `Option` 为 None）。

```js
// queryOrchestrator.js
export class ContentQueryCoordinator {
  /**
   * @param {{
   *   fetchFiles: (params, offset, limit, requestId) => Promise<any>,
   *   fetchCount: (params, requestId) => Promise<any>,
   *   fetchFileIds: (params, requestId) => Promise<any>,
   *   cancelQuery?: ((requestId: string) => Promise<any>) | null,
   *   prefix?: string, // 默认 'content'
   * }} options
   */
  constructor(options) {}
  requestFiles(params, offset, limit) {} // 同指纹+同 offset/limit 单飞；新指纹取消旧指纹全部请求；仅当前 generation 返回值，否则 null
  requestCount(params) {}                // 同指纹单飞；新指纹取消旧 count 请求
  requestFileIds(params) {}              // 同指纹单飞
  cancelAll() {}                         // 取消全部 in-flight 并 generation++
}

// 事件刷新合并：按 key 防抖，默认 125ms；支持 flush(key)/cancel(key)。
export class CoalescedUpdater extends CoalescedRefresh {}
```
- `ContentQueryCoordinator` 取消逻辑复用 `GroupedQueryCoordinator` 的 generation/requestId/activeRequests 模式，`cancelQuery` 失败吞掉（best effort），清理 map 防止泄漏；返回 Promise 对过期 generation 解析为 `null`（不抛错），让调用方忽略陈旧结果。现有 `GroupedQueryCoordinator`/`CoalescedRefresh` 行为不变（已有测试保持通过）。

**Steps:**
- [x] **5.1 后端先写失败测试。**
  - 临时库构造大量文件（或使用测试 hook 在迭代中设置 cancel flag）验证：预置取消的 `get_query_files_cancellable`/`get_query_count_and_sum_cancellable`/`get_query_file_ids_cancellable` 返回 `Ok(None)` 且不执行完整查询；迭代中设置 flag 能在下一行停止并返回 `Ok(None)`，无部分结果泄露。
  - `QUERY_CANCELLATIONS` 在成功、错误、取消路径后都不残留 request id（可提供测试辅助函数读取 map 长度）。
  - 无 `request_id` 调用仍返回 `Some(...)` 且结果与旧命令相同。
  - 四个 tauri command 的参数/返回类型匹配前端 invoke 键名（`request_id` 使用 camelCase 映射 `requestId`）。
- [x] **5.2 实现 `t_cmds.rs` 取消注册/清理 guard、四个 command 的 `request_id` 与 `Option` 返回；实现可取消查询变体并接入行循环。**
- [x] **5.3 扩展 `src-vite/tests/content-query-orchestration.test.mjs`（先红灯）：**
  - 同指纹同 offset/limit 的 `requestFiles` 只调用一次 `fetchFiles`；不同 offset/limit 可并行但共享 generation。
  - 新指纹触发旧指纹所有活跃请求 `cancelQuery`，旧 Promise 解析为 `null` 且不应用；取消失败不影响新请求。
  - `requestCount`/`requestFileIds` 单飞与取消；`cancelAll` 清理 in-flight，后续同 key 重新发起。
  - `CoalescedUpdater` 125ms 内多次 schedule 合并为一次 run；不同 key 独立；running 期间再次 schedule 排队一次；取消后不执行。
- [x] **5.4 接入 `api.js` 与 `Content.vue`：**
  - `fetchDataRange`/`getCurrentQueryFiles`/计数刷新/位置查询分别走 `ContentQueryCoordinator`，带 requestId；`null` 结果视为取消/过期，不清空磁盘列表、不弹错误。
  - `updateContent` 在加载新结果期间保留当前行/滚动位置，数据到达后一次性替换并校验 request generation；切换相册/搜索/排序时先 `cancelAll()` 再发起新查询。
  - 事件刷新：`library-total-refreshed`、`refresh-content`、`thumbnail_ready` 的整页 `updateContent(true)` 改为通过 `CoalescedUpdater`（125ms，按视图/当前文件夹 key）调度；`thumbnail_ready` 仍只更新对应缩略图/元数据，不触发整页重查询；`refreshLibraryTotalCount` 避免每事件都触发侧栏全量刷新（合并到同一 updater）。
  - 组件卸载/切库时 `cancelAll()` 并取消/清理 updater timer。
- [x] **5.5 运行 Task 5 测试：** 串行 `cargo test --manifest-path src-tauri/Cargo.toml query -- --test-threads=1`、`node --test src-vite/tests/content-query-orchestration.test.mjs`（或项目实际 node 版本命令，先查看 `package.json` scripts）；随后跑 `powershell -NoProfile -ExecutionPolicy Bypass -File .verify\run_frontend_gates.ps1`（仅一次，确认前端门禁绿）。
- [x] **5.6 提交。** 建议信息：`perf(query): make foreground queries cancellable and coalesce UI refreshes`。

---

### Task 6: 全量回归、发布构建、只读真实验证（经同意）与文档更新

**Files:**
- Modify: `docs/performance-engineering.md`（新增第二轮性能工程记录；只写合成测试/查询计划/日志结论，不写真实库准确率或基准数字）
- Modify: `PROJECT_STATUS.md`（追加 §9.25 第二轮完成状态与后续待办）
- Modify: `README.md`（**UTF-16LE with BOM**；保持原编码与行尾，更新 v0.0.13 说明；不得改成 UTF-8）
- 视需要更新 `docs/superpowers/plans/2026-12-31-lap-performance-round2.md` 勾选状态（实现完成后）

**Steps:**
- [x] **6.1 全量 Rust 回归与 clippy。** 先 `. .\.tools\pcargo.ps1`（按项目实际方式 dot-source），设置 `RUST_TEST_THREADS=1`：
  - `cargo test --manifest-path src-tauri/Cargo.toml -- --test-threads=1`（串行全量，记录 passed/failed/ignored，必须 0 failed）
  - `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`（0 告警）
  - 检查新增测试无 `#[ignore]` 掩盖失败。
- [x] **6.2 前端门禁与发布构建。**
  - `powershell -NoProfile -ExecutionPolicy Bypass -File .verify\run_frontend_gates.ps1` 必须输出 `FRONTEND GATES OK`。
  - `powershell -NoProfile -ExecutionPolicy Bypass -File .verify\run_release_build.ps1`（预留 8–11 分钟，仅此阶段运行一次），确认 `src-tauri\target\release\Lap.exe` 生成且版本仍为 0.0.13。
  - `git diff -- Cargo.toml Cargo.lock package.json src-tauri/tauri.conf.json` 确认版本字段无变更。
- [ ] **6.3 真实图库验证（默认只读；执行前必须取得用户明确同意）。**（状态：未执行——真实库验证待用户同意并备份后单独进行）
  - 前置：请求用户关闭正在运行的旧实例（不得自行结束 PID 8824 或其它进程）；备份 `%LOCALAPPDATA%\com.julyx10.lap\libraries\default.db`、`default.db-wal`、`default.db-shm` 到用户指定位置，确认磁盘空间足够（当前数据量级需要 ≥8GB 余量）；禁止手工删除 `-wal`/`-shm`。
  - 若用户同意并完成备份：用新构建的 `Lap.exe`（可指定隔离的配置/数据目录，优先复用副本验证）进行有限操作（打开图库、切换文件夹/按文件夹分组、滚动、等待一次后台扫描/缩略图）；只读取日志与只读统计验证：WAL 不再单调无界增长、维护线程出现 PASSIVE/TRUNCATE 记录、相同查询不再高频重复、无错误/崩溃；如需 `PRAGMA integrity_check` 必须只读方式或经同意。
  - 若用户未同意/未备份：跳过真实库写入性验证，仅保留合成测试与只读检查结果，并在 `PROJECT_STATUS.md` 标记“真实库验证待用户同意后执行”；不得以未验证状态宣称真实库已修复。
  - 不把真实图库的准确率/耗时基准数字写入文档或提交。
- [x] **6.4 文档更新（编码安全）。** 用 PowerShell/.NET 读取并写回 `README.md`，保留 UTF-16LE BOM；检查 `Get-Content README.md -Encoding Unicode` 可读且无乱码。更新 `docs/performance-engineering.md` 记录各任务设计、测试证据、EXPLAIN 断言与遗留风险；更新 `PROJECT_STATUS.md` 记录结果与真实验证状态。
- [x] **6.5 最终检查与提交。**
  - `git status --short` 确认只包含本轮预期改动；`git diff --stat` 检查无意外大文件/真实库文件被纳入版本控制。
  - 不再运行发布构建（避免重复耗时）；若仅文档改动，跑一次 `node`/格式检查（若仓库有文档 lint 则按实际执行）。
  - 提交建议：`docs(perf): document round-two SQLite and query optimizations`。

---

## Review Focus（对抗审查必查失败模式与对应测试）

1. **SQL 语义漂移（最危险）：** `visible_folders`/`visible_companions` 重写必须保持 album `excluded_folders`（含 Windows 分隔符、精确路径与子树前缀）、`file_types`、`small_image_filter`、缺失 album / 缺失 folder、search exclusion（启用/禁用/子树）、live photo 主文件不可见、person 扇出去重、tag/scene/favorite/rating 过滤的旧行为。对应测试：Task 2.1 等价性矩阵（新旧 SQL 结果逐字段对比）+ Task 2.2 EXPLAIN 断言。任何矩阵缺口都不得合并。
2. **查询取消的数据正确性：** 被取消的请求不得返回部分列表被 UI 当成完整结果，不得把取消当错误弹窗；旧 generation 响应不得覆盖新视图（`ContentQueryCoordinator` 返回 `null` 且 Content 校验 generation）；`QUERY_CANCELLATIONS` 在成功/错误/取消/panic 路径都必须清理，不泄漏、不误取消其它请求。对应测试：Task 5.1 / 5.3。
3. **WAL/背压死锁与饿死：** 维护线程不能在持有写事务或全局 Mutex 时等待；TRUNCATE 遇长读快照允许回退 Retry/Passive 但不得忙等或无限阻塞；硬上限暂停只能暂停后台写入，**不得暂停 Interactive 缩略图或前台保存**；恢复有迟滞且不能被一次抖动反复开关；`checkpoint_if_idle` 保留兼容且不再永久静默跳过；严禁手工删除 `-wal`。对应测试：Task 1.1/1.5 与 Task 4.1（hard pause 下 Interactive 完成、恢复后后台继续），Task 5 取消确保长读快照及时释放。
4. **缩略图批写丢数据/跨库写：** 按 `library_id` 打开对应库路径，禁止用默认连接写其它库；同库一批单事务；FK 冲突只跳过问题行，不丢其它行；非 FK 错误可回滚并保留待写条目；读取前 flush 保证读己之写；`get_or_create_thumb_locked` 不回读产生额外查询；缩略图写不 bump catalog revision。对应测试：Task 4.1。
5. **缓存陈旧、串库与内存无界：** 缓存键必须含 db key、catalog revision（可见计数含日期）；revision 变化立即逻辑失效但不清空整表造成抖动；访问与写入在锁内比较 revision，防止旧并发查询用过期 revision 覆盖新结果；容量上限必须真正淘汰最旧项；`bump_catalog_revision` 移除仅限不影响查询结果的写路径，任何影响文件可见性/排序/过滤/计数的写入仍必须 bump。对应测试：Task 3.1 与 Task 3.3 的写路径回归断言。

---

## 验收标准（全部满足才可宣告完成）

- [x] Task 1–6 全部测试与勾选项完成；Rust 串行全量 0 failed、clippy 0 告警。
- [x] `FRONTEND GATES OK`；发布构建成功且 `Lap.exe` 为 0.0.13；版本文件无 diff。
- [x] 真实库未被未授权写入/移动/删除；若完成真实验证，有备份与用户同意记录；若未完成，文档明确标记待办。
- [x] 文档编码正确（`README.md` 保持 UTF-16LE BOM），无真实图库基准数字泄露。
- [x] 每个任务独立 commit；工作区无未解释改动；未触碰用户运行实例与桌面文件。






