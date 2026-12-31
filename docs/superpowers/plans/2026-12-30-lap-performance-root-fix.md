# LAP 卡顿、假死与查询慢彻底修复实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or 执行实施方案 to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 20 万级文件库在“按文件夹分组”视图下秒开、可连续操作；让后台扫描、缩略图生成和元数据解析不再阻塞首屏、浏览和锁竞争，同时保持现有功能与数据一致性。

**Architecture:** 先把慢查询本身改成按 `folder_id` 聚合的可索引查询，并用查询取消与请求编排消除重复/过期查询；再把扫描拆成“目录发现/元数据解析在锁外并行、目录写入短事务批量提交”，把专辑锁从缩略图路径移除；最后治理缩略图事件、队列优先级与 WAL checkpoint。所有优化以等价性测试、查询计划和并发测试证明，不以跳过功能或关闭扫描换取速度。

**Tech Stack:** Rust / Tauri 2 / rusqlite(SQLite) / Vue 3 + Pinia / Node test runner / Vitest

**Spec:** 本计划根因证据来自 `%LOCALAPPDATA%\com.julyx10.lap\logs` 与 `default.db` 的只读排查，以及 `docs/performance-engineering.md` 的 v0.0.13 记录。真实图库只作只读测试材料，本计划中的性能现象只描述数量级，不作为可复现基准。

---

## 根因摘要（按对体感的影响排序）

1. **按文件夹分组查询是全库、逐行相关子查询、不可索引聚合。** `t_sqlite_query.rs::query_groups()` 对 `GROUP_BY_FOLDER_PATH` 使用 `COALESCE(b.path,'unknown-folder')` 作为分组表达式，外层套 `SELECT DISTINCT`，并带上 `album_query_predicate`、live photo 排除等逐行相关子查询/`json_each`；`get_grouped_query_rows()` 无论 `offset/limit` 多小都先调用 `query_groups()`。在 20 万级文件上这是秒到数十秒级卡顿的主因，且用户持久化配置正是 `groupBy=1`。
2. **单组取文件仍用路径表达式过滤，不走 `folder_id` 索引。** `get_query_files_in_group()` 用 `COALESCE(b.path,...) = ?` 取当前文件夹内容，首屏即使只显示一个文件夹也可能退化为全表过滤。
3. **启动和刷新会重复发起重型查询。** 前端 `Content.vue` 的查询 watcher 是 `immediate: true`，`libraryStore.init()` 异步填充持久化状态；文件夹视图又会在 `firstBatch` 和 `sync` 最终结果各触发一次 `refreshFolderList()`。启动空档需要 Task 1 的调用序列日志确认具体次数，但最终行为必须是：已恢复 album/folder 时只发精确文件夹查询，且同一查询指纹只执行一次。
4. **后台 mtime 同步在启动后立即跑，并且按文件逐条连接/自动提交，扫描期与前台抢 CPU、I/O、SQLite 写锁。** `sync_dirty_folders_by_mtime()` 给每个 dirty folder 持有 `album_sync_lock`；缩略图 worker 的 `process_folder_sync()` 也必须获取同一把 album 锁，导致扫描期间缩略图任务大量等待（`avg_lock`/`avg_permit_wait` 远高于 `avg_thumb`），扫描结束后才恢复。
5. **扫描路径有重复全量读取和昂贵元数据解析。** 每个 folder 首尾各 `get_files_by_folder_id()` 一次全列 50+ 字段 JOIN，`full_live_photo_reindex` 再读一次；新增文件逐个 `open_conn()` + 单条 `INSERT` 自动提交；`new_with_raw_info_and_status()` 每个新文件都做 header 读取、sidecar、motion photo、EXIF、geocode 等同步解析。
6. **缩略图队列回填 N+1、逐张事件、与后台嵌入/扫描任务竞争。** `refill_backlog()` 对每行 `AFile::get_file_info()`；`process_job()` 每生成一张就 `emit("thumbnail_ready")` 并立即 enqueue embed；队列 FIFO 无法让用户当前可见请求插队。
7. **长写事务/checkpoint 与 WAL 增长会制造额外停顿。** 需要把 checkpoint 从热路径移出，在空闲时被动执行，并让扫描写入使用单一写连接批量提交。

## Global Constraints

- 真实图库 `%LOCALAPPDATA%\com.julyx10.lap`、`D:\hegre-archives\...`、缩略图缓存只作只读测试材料；实现和测试不得写入、移动、重命名、删除其中任何文件；不记录真实图库的基准数字。
- 必须支持用户已持久化的 `search.groupBy=1`（按文件夹分组）与 `showSubfolderFiles=false`，不能用“改默认值/关闭分组”规避问题。
- 不改变相册排除规则、live photo 配对排除、搜索排除、未知文件夹、排序/分组的可见结果；用等价性测试对照旧 SQL。
- 不引入启动同步全库扫描、不跳过缩略图/嵌入/元数据一致性、不把未完成功能降级为“以后再说”。
- Rust 测试串行执行：工作目录 `src-tauri`，先 `. .\.tools\pcargo.ps1`，运行 `$env:RUST_TEST_THREADS='1'; cargo test --lib <filter> -- --test-threads=1`。
- 前端门禁最终运行 `powershell -NoProfile -ExecutionPolicy Bypass -File .verify\run_frontend_gates.ps1`；发布构建运行 `.verify\run_release_build.ps1`。
- 现有 v0.0.13 改动是未提交基线，实施时保留并在独立分支/工作树中分批提交（建议 `perf/root-fix`）。

## Review Focus

1. **大库 + 按文件夹分组 + 各种过滤组合**：切换分组/筛选/排序后结果、分组计数、总大小、组内顺序必须与旧实现完全一致，且单文件夹首屏不再触发全库聚合。
2. **恢复已保存文件夹视图时的启动查询**：不得先发空参数 `{}` 全库分组查询再发文件夹查询；同步期间不得重复发起相同查询。
3. **背景扫描与前台浏览/缩略图并发的竞态**：扫描进行中用户滚动、切文件夹、切换图库、删除相册时，缩略图仍能推进，结果不串库，不产生孤儿缩略图/悬空文件行。
4. **扫描中途退出/取消**：已提交批次保留且可被下次扫描补齐；未完成批次不得执行“删除未见文件”的清理，重复运行保持幂等。
5. **写入/缓存增长与失效**：任何新增/修改/删除/迁移后分组缓存必须失效；WAL 不无限增长，空闲 checkpoint 不阻塞正在进行的读查询。

---

## Task 1: 查询与启动调用链可观测性

**Files:**
- Create: `src-tauri/src/t_query_timing.rs`
- Modify: `src-tauri/src/lib.rs`（声明模块）
- Modify: `src-tauri/src/t_cmds.rs`（`get_grouped_query_rows`、`get_query_count_and_sum`、`get_smart_query_time_line`、`get_query_time_line` 等命令入口）
- Modify: `src-tauri/src/t_sqlite/file.rs`、`src-tauri/src/t_sqlite_query.rs`（调用计时辅助）
- Test: `src-tauri/src/t_query_timing.rs`（模块内 `#[cfg(test)]`）

**Interfaces:**
- Consumes: 现有 `QueryParams`、`t_log::info`、`t_scan_timing::add_*`。
- Produces:
  - `pub struct QueryScope { kind: &'static str, started: Instant, detail: String }`
  - `pub fn begin(kind: &'static str, detail: String) -> QueryScope`
  - `impl QueryScope { pub fn finish(self, rows: usize); }`（`Drop` 时兜底记录，正常路径显式 `finish`）
  - `pub fn query_params_summary(params: &QueryParams) -> String`（只输出 `groupBy/sort/filter` 布尔与 `searchFolder/searchAllSubfolders` 是否存在，不输出原始搜索词和完整路径）
  - `pub fn note_foreground_query()` / `pub fn foreground_query_active() -> bool`（供 Task 5 的节流器使用）

- [ ] **Step 1: 写失败测试**：在 `t_query_timing.rs` 的测试模块断言 `query_params_summary` 包含 `groupBy=1`、`hasSearchFolder=true`，且不包含伪造的敏感路径 `D:\private\secret` 与搜索词 `secret-query`。
- [ ] **Step 2: 运行测试确认失败**：`cargo test --lib t_query_timing -- --test-threads=1`，期望因模块/函数不存在失败。
- [ ] **Step 3: 实现计时模块**：用 `AtomicUsize` 维护前台重型查询计数；`QueryScope::finish` 在耗时达到阈值（普通查询 50ms，分组查询始终记录）时调用 `t_log::info("query", ...)` 输出 `kind/detail/duration_ms/rows`；不得格式化完整 `QueryParams`。在命令入口开始 `foreground` 作用域并在 `spawn_blocking` 闭包结束时记录。
- [ ] **Step 4: 在 `get_grouped_query_rows`、count/sum、timeline、`get_current` 相关查询和 `sync_album_folder_mtimes` 入口接入计时**；分组查询日志额外记录 `offset/limit/groupBy/searchFolder/searchAllSubfolders` 是否为空的摘要，用来确认启动到底发了哪些查询。
- [ ] **Step 5: 运行测试与静态检查**：`cargo test --lib t_query_timing -- --test-threads=1` 通过；`cargo clippy --all-targets -- -D warnings` 通过。
- [ ] **Step 6: 提交**：`git add src-tauri/src/t_query_timing.rs src-tauri/src/lib.rs src-tauri/src/t_cmds.rs src-tauri/src/t_sqlite/file.rs src-tauri/src/t_sqlite_query.rs && git commit -m "perf(query): add query timing and startup call tracing"`

## Task 2: 按文件夹分组的聚合查询与单组取文件重写

**Files:**
- Create: `src-tauri/src/t_sqlite/group_queries.rs`
- Modify: `src-tauri/src/t_sqlite.rs`（`mod group_queries;`）
- Modify: `src-tauri/src/t_migration.rs`（新增索引迁移）
- Modify: `src-tauri/src/t_sqlite_query.rs`（`query_groups` 委托新实现）
- Modify: `src-tauri/src/t_sqlite/file.rs`（`get_grouped_query_rows`、`get_query_files_in_group`、`get_grouped_file_position` 接入新实现）
- Test: `src-tauri/src/t_sqlite/group_queries.rs`（模块内测试，使用内存 SQLite 最小 schema，沿用现有 `favorites_filter_tests` 风格）

**Interfaces:**
- Consumes: `QueryParams`、`QueryGroup`、`AFile::build_search_query_parts` 的过滤语义、`group_order_clause`。
- Produces:
  - `pub(crate) fn query_groups_on(conn: &Connection, params: &QueryParams) -> Result<Vec<QueryGroup>, String>`
  - `pub(crate) fn grouped_file_ids_on(conn: &Connection, params: &QueryParams, group_id: &str) -> Result<Vec<i64>, String>`（若仅需页内文件，则提供 `grouped_files_slice_on(conn, params, group_id, offset, limit) -> Result<Vec<AFile>, String>`）
  - `pub(crate) fn resolve_folder_group(conn: &Connection, group_id: &str) -> Result<FolderGroupRef, String>`，`FolderGroupRef` 为 `FolderId(i64)` 或 `Unknown`；供按文件夹分组时用 `a.folder_id = ?` 或 `a.folder_id IS NULL` 取组内文件。

- [ ] **Step 1: 写等价性测试**：在测试中建立 `albums/afolders/afiles`（以及按需的最小 tag/face 表），插入 3 个相册、含 `excluded_folders` 的相册、`is_excluded_from_search=1` 的文件夹、live photo 主/副文件对、不同 `file_type/rating/is_favorite/size/taken_date`、`folder_id=NULL` 与空相册；保留一份旧 SQL 作为测试 oracle。断言对 `group_by=1`、`folder_sort=0/1/2/3` 及常用筛选（favorite/rating/file type/日期范围/searchFolder/searchAllSubfolders）输出与旧实现逐项相等（id/label/count/size/顺序）。
- [ ] **Step 2: 写查询计划测试**：在有索引的测试 schema 上对生成 SQL 执行 `EXPLAIN QUERY PLAN`，断言：不含 `USE TEMP B-TREE FOR DISTINCT`；文件聚合路径引用 `idx_afiles_folder_agg` 或 `idx_afiles_folder_id`；文件夹作用域查询引用 `idx_afolders_path`/`idx_afolders_album_id`；不对每个文件重复执行相册 `json_each` 相关子查询。
- [ ] **Step 3: 运行测试确认失败**：`cargo test --lib group_queries -- --test-threads=1`。
- [ ] **Step 4: 实现文件夹分组快路径**：先构造一次性“可见文件夹作用域”（对 `afolders JOIN albums` 只评估一次相册媒体/排除/搜索排除规则），再对 `afiles` 按 `folder_id` 聚合 `COUNT(*)` 与 `SUM(size + COALESCE(live_photo_video.size,0))`；用预物化/半连接避免 `SELECT DISTINCT`；live photo 副文件排除只对一次子集做反连接；无关联的 `folder_id` 与未知键保持旧语义。分组排序继续复用 `group_order_clause` 的规则。
- [ ] **Step 5: 实现通用分组路径的等价优化**：对非 folder 分组去掉无意义的内层 `SELECT DISTINCT`（仅 `person_id` 可能扇出时按 `a.id` 去重），把相册/搜索排除过滤提升为文件夹级子查询；确保 date/rating/file_type/camera/location/lens/culling 分组输出不变。
- [ ] **Step 6: 取组内文件走 `folder_id`**：按文件夹分组时先 `resolve_folder_group`，SQL 谓词使用 `a.folder_id = ?`（Unknown 用 `a.folder_id IS NULL`），避免 `COALESCE(b.path,...) = ?` 阻止索引；补测试断言组内顺序/分页与旧实现一致。
- [ ] **Step 7: 添加索引迁移**：在 `t_migration.rs` 按现有迁移编号规则添加 `CREATE INDEX IF NOT EXISTS idx_afiles_folder_agg ON afiles(folder_id, file_type, size, live_photo_video_id)`；若 `EXPLAIN` 显示筛选列需要覆盖，再在同一迁移内增加最小必要覆盖列，并在迁移测试中清库重建验证幂等。
- [ ] **Step 8: 替换调用方**：`query_groups`、`get_grouped_query_rows`、`get_group_file_ids`、`get_grouped_file_position`、`get_query_files_in_group` 全部改走 `group_queries`；`t_sqlite_query.rs` 不再保留旧的重型 SQL 分支。
- [ ] **Step 9: 运行测试与 clippy**：`cargo test --lib group_queries -- --test-threads=1`、现有 `t_sqlite` 相关测试、`cargo clippy --all-targets -- -D warnings` 全通过。
- [ ] **Step 10: 提交**：`git add src-tauri/src/t_sqlite/group_queries.rs src-tauri/src/t_sqlite.rs src-tauri/src/t_migration.rs src-tauri/src/t_sqlite_query.rs src-tauri/src/t_sqlite/file.rs && git commit -m "perf(query): rewrite folder grouping with indexed aggregate"`

## Task 3: 分组结果版本化缓存与过期查询取消

**Files:**
- Modify: `src-tauri/src/t_sqlite.rs`（全局 catalog revision 与查询缓存容器）
- Modify: `src-tauri/src/t_sqlite/group_queries.rs`（缓存 key、查询取消进度回调）
- Modify: `src-tauri/src/t_sqlite/file.rs`、`src-tauri/src/t_sqlite/album.rs`、`src-tauri/src/t_sqlite.rs` 中所有 catalog 写入口（bump revision）
- Modify: `src-tauri/src/t_cmds.rs`（命令新增可选 `request_id`、新增 `cancel_query`）
- Modify: `src-vite/src/common/api.js`（透传 request id、提供取消调用）
- Test: `src-tauri/src/t_sqlite/group_queries.rs`、`src-vite/tests/queryCancellation.test.mjs`

**Interfaces:**
- Consumes: Task 2 的 `query_groups_on` / `grouped_files_slice_on`。
- Produces:
  - `pub fn catalog_revision() -> u64`
  - `pub(crate) fn bump_catalog_revision()`
  - `pub(crate) fn cached_query_groups(params: &QueryParams) -> Result<Vec<QueryGroup>, String>`（key 包含 library id、规范化后的 `QueryParams`、`catalog_revision`；最多保留 16 个条目，切换图库/`clear_conn_pool` 时清空）
  - `pub fn get_grouped_query_rows_cancellable(params: &QueryParams, offset: i64, limit: i64, cancel: Option<Arc<AtomicBool>>) -> Result<Option<GroupedQueryResult>, String>`
  - Tauri 命令：`get_grouped_query_rows(params, offset, limit, request_id: Option<String>) -> Result<Option<GroupedQueryResult>, String>`；`cancel_query(request_id: String) -> Result<(), String>`
  - 前端 API：`getGroupedQueryRows(params, offset, limit, requestId)`、`cancelQuery(requestId)`

- [ ] **Step 1: 写缓存失效测试**：在 `group_queries` 测试中连续查询两次同一参数，断言第二次命中缓存；随后分别执行插入、更新、删除、文件夹迁移/路径更新，断言 revision 变化且查询拿到最新 groups。
- [ ] **Step 2: 写取消测试**：构造带 `cancel=true` 的查询参数（或设置后立即取消），断言返回 `Ok(None)` 且连接不残留进度回调；未取消时结果与 Task 2 一致。
- [ ] **Step 3: 实现 revision 与缓存**：在 `t_sqlite.rs` 定义 `AtomicU64`；在每个写函数成功提交后 `bump_catalog_revision()`（至少覆盖 `AFile::insert/update_with_conn/update_column/delete/update_file_info/update_path`、`AFolder::add_to_db/migrate_path_by_inode/delete_*`、`FolderSubfolderState` 两个更新、`Album` 写操作、导入/扫描批提交入口）；使用 `Mutex<HashMap<u64, Vec<QueryGroup>>>` 做 16 条 LRU/清空式缓存，缓存只存分组元数据，不存页内文件。
- [ ] **Step 4: 实现查询取消**：`t_cmds` 维护 `Mutex<HashMap<String, Arc<AtomicBool>>>`；在创建只读连接后设置 `conn.progress_handler(1000, ...)` 检查取消标志并返回真中断；捕获 `SQLITE_INTERRUPT` 转为 `Ok(None)`，结束后从注册表移除 request id。
- [ ] **Step 5: 更新前端 API**：在 `api.js` 的 `getGroupedQueryRows` 增加可选 `requestId`，新增 `cancelQuery`；不改变现有调用的默认行为（无 requestId 时与旧返回值解包兼容，或同步更新唯一调用点）。
- [ ] **Step 6: 运行测试**：Rust 缓存/取消测试通过；`node --test src-vite/tests/queryCancellation.test.mjs` 验证 API 透传与服务端取消调用（用 fake invoke）。
- [ ] **Step 7: 提交**：`git add` 对应文件并 `git commit -m "perf(query): cache group aggregates and cancel superseded queries"`

## Task 4: 启动与视图刷新查询编排

**Files:**
- Create: `src-vite/src/common/queryOrchestrator.js`
- Modify: `src-vite/src/components/Content.vue`
- Modify: `src-vite/src/stores/libraryStore.js`
- Modify: `src-vite/src/common/api.js`
- Test: `src-vite/tests/content-query-orchestration.test.mjs`（新建，加入 `package.json` 的 `test:all`）

**Interfaces:**
- Consumes: Task 1 的查询日志、Task 3 的 `getGroupedQueryRows`/`cancelQuery`、`libConfig._initialized`。
- Produces:
  - `export function queryFingerprint(params) -> string`（规范化 JSON，忽略 `randomSeed` 用于非随机分组缓存/去重）
  - `export class GroupedQueryCoordinator { constructor({ fetchGroupedRows, cancelQuery }); request(params, offset, limit) -> Promise<Result|null>; cancelAll() }`：相同指纹 in-flight 共享 Promise；新指纹取消旧 requestId；过期结果返回 `null`
  - `export class CoalescedRefresh { constructor(run, { debounceMs = 50 }); schedule(key, reason); flush(); }`：同一 key 在已排队或执行中时合并为一次后续刷新
  - `libraryStore.state._initialized`（已有字段，保持 false→true 语义）

- [ ] **Step 1: 写协调器单测**：用 deferred fake API 断言：同 key 并发只调用一次；新 key 发出前先 cancel 旧 id；旧 Promise 完成后提交被丢弃；`CoalescedRefresh` 连续 schedule 两次只执行最终一次；不同 key 不合并。
- [ ] **Step 2: 写启动/文件夹刷新回归测试**：用 mock `libConfig`（`_initialized=false`、album.id=18、folderId=12121、folderPath=已保存路径、showSubfolderFiles=false）挂载/调用提取出的初始化逻辑，断言初始化完成后只发出 `{ searchFolder: folderPath }` 的分组查询，不发出 `{}` 全库分组查询；文件夹同步 `firstBatch` + 最终 result 同时到达时，刷新最多合并为一次。
- [ ] **Step 3: 运行测试确认失败**：`node --test src-vite/tests/content-query-orchestration.test.mjs`。
- [ ] **Step 4: 实现编排模块并接入 Content**：
  - `Content.vue` 的查询 watcher（当前 `7758-7816`，`immediate: true`）在 `!libConfig._initialized` 时只登记待刷新，不调用查询；watch `libConfig._initialized`，第一次变 true 时执行一次 `updateContent({hydrated:true})`；库切换时 `_initialized` 归 false 再 true，复用该门闩。
  - `initializeGroupedFileList` / `fetchGroupedRowsRange` 改走 `GroupedQueryCoordinator`；新 `currentContentRequestId` 产生时调用 `coordinator.cancelAll()` 或取消旧 requestId。
  - `getFileList` 在 `groupedMode` 下不再先调用 count/sum（当前 `initializeGroupedFileList` 已返回 true 的路径保持）；非分组路径的 count/sum 与 timeline 并发发起的部分用 `Promise.all`，避免串行等待。
  - `refreshFolderList` 改用 `CoalescedRefresh`；只有同步结果实际有变更（`FolderScanOutcome` 新增 `current_folder_changed: bool`，或由 new/updated/deleted/rename 计数汇总）且当前视图仍匹配 syncKey 时才刷新；初始查询还在进行时复用初始结果，已显示且无变更时不重查。
  - 取消/切走视图时清理尚未触发的 refresh timer，避免返回后执行过期刷新。
- [ ] **Step 5: 后端返回变更标记**：给 `syncAlbumFolderMtimes` 的结果结构增加 `current_folder_changed: bool`（Rust 结构 + TS 类型/调用点），有任意新增/更新/删除/重命名时为 true；保留现有 `current_folder_synced` 语义。
- [ ] **Step 6: 运行测试与门禁**：`node --test src-vite/tests/content-query-orchestration.test.mjs`、`pnpm run typecheck`、`pnpm run test:all` 通过。
- [ ] **Step 7: 提交**：`git add src-vite/src/common/queryOrchestrator.js src-vite/src/components/Content.vue src-vite/src/stores/libraryStore.js src-vite/src/common/api.js src-vite/tests/content-query-orchestration.test.mjs src-vite/package.json src-tauri/src/t_cmds.rs && git commit -m "perf(startup): coordinate content queries and folder refreshes"`

## Task 5: 后台扫描延后、前台感知节流与专辑锁隔离

**Files:**
- Modify: `src-tauri/src/t_startup.rs`（不再在 `finish_startup` 里直接启动全量 mtime sync）
- Modify: `src-tauri/src/t_utils.rs`（调度器、节流器、移除缩略图路径对 album lock 的依赖、缩短扫描持锁）
- Modify: `src-tauri/src/t_thumb_queue.rs`（`process_folder_sync` 锁改造）
- Modify: `src-tauri/src/t_cmds.rs`（删除相册/刷新等破坏性操作加写锁；查询命令调用 `note_foreground_query`）
- Test: `src-tauri/src/t_utils.rs` 内测试、`src-tauri/src/t_thumb_queue.rs` 内并发测试

**Interfaces:**
- Consumes: Task 1 的 `foreground_query_active()`、`note_foreground_query()`。
- Produces:
  - `pub fn schedule_folder_mtime_sync(app: tauri::AppHandle)`（启动后等待首屏稳定；前台有查询/操作时让路，空闲时逐文件夹推进）
  - `pub fn background_sync_should_yield(last_activity: Instant, now: Instant, active_queries: usize) -> bool`（纯函数便于测试；前台活跃时 true）
  - `sync_dirty_folders_by_mtime` 每处理完一个 folder 释放全部锁并 `yield`/sleep 至少一个短间隔；`sync_folder_direct_files` 的锁获取改为按批提交短持有（Task 6 提供批提交接口）
  - `process_folder_sync` 不再获取 `album_sync_lock`，改为在 `FILE_REFRESH_LIBRARY_LOCK.read()` 和当前库上下文保护下完成“可见性检查 + 生成缩略图”；相册删除/库切换必须取 `FILE_REFRESH_LIBRARY_LOCK.write()`

- [ ] **Step 1: 写节流纯函数测试**：断言刚发生前台查询或 active_queries>0 时 `background_sync_should_yield` 为 true；空闲超过阈值返回 false；节流不会取消扫描，只延后。
- [ ] **Step 2: 写锁隔离并发测试**：用两个线程和 barrier：线程 A 模拟长文件夹扫描持有批量写锁/无 album lock，线程 B 调用 `process_folder_sync` 的锁检查路径；断言 B 不会被 album 级锁阻塞，且在前台写锁未释放时 B 正确返回 Busy/重试而不是忙等或写脏数据。
- [ ] **Step 3: 改启动调用**：`finish_startup` 改为调用 `schedule_folder_mtime_sync`；调度器先等首屏稳定（例如首屏后短暂延迟），然后循环检查 `background_sync_should_yield`，让路期间 sleep 200–500ms；用户长时间活跃时仍以低频逐 folder 推进，不能永久不扫。
- [ ] **Step 4: 移除缩略图 worker 的 album 锁**：`process_folder_sync` 去掉 `album_sync_lock`，把 `FILE_REFRESH_LIBRARY_LOCK.try_read()` 的 guard 保持到 `get_or_create_thumb` 和数据库校验结束；在 guard 内再次检查 `album_removal_pending`、`AFile::is_album_visible`。审计 `t_cmds.rs` 中删除相册/清理库/切换库操作，确保它们持有 `FILE_REFRESH_LIBRARY_LOCK.write()`。
- [ ] **Step 5: 缩短扫描锁持有范围**：`sync_dirty_folders_by_mtime` 中目录 stat/read_dir 与元数据解析在 album 锁外；通过 Task 6 的 `FolderCatalogWriter` 每批提交时再取 album 写锁并短时间提交，避免后台扫描持有专辑锁跨越整个大文件夹。
- [ ] **Step 6: 运行测试**：`cargo test --lib t_utils -- --test-threads=1`、`cargo test --lib t_thumb_queue -- --test-threads=1`、clippy 通过。
- [ ] **Step 7: 提交**：`git add src-tauri/src/t_startup.rs src-tauri/src/t_utils.rs src-tauri/src/t_thumb_queue.rs src-tauri/src/t_cmds.rs && git commit -m "perf(scan): throttle background sync and isolate thumbnail locks"`

## Task 6: 扫描目录写入批量化与重复查询消除

**Files:**
- Create: `src-tauri/src/t_sqlite/folder_sync.rs`
- Modify: `src-tauri/src/t_sqlite.rs`（声明模块）
- Modify: `src-tauri/src/t_sqlite/file.rs`（抽出 `build_new_file`、`insert_with_conn`、可复用连接的 existing 路径；新增轻量 snapshot 查询）
- Modify: `src-tauri/src/t_utils.rs`（`sync_folder_direct_files` 改用 snapshot + writer；删除 pass 与 `full_live_photo_reindex` 用同一 snapshot）
- Test: `src-tauri/src/t_sqlite/folder_sync.rs` 模块内测试、现有 `t_utils`/`t_sqlite` 扫描测试

**Interfaces:**
- Consumes: `AFile::new_with_raw_info_and_status`、`AFile::update_with_conn`、已有 `FolderScanCounts`/`SyncedFileTask`。
- Produces:
  - `pub(crate) struct FolderFileRow { pub id: i64, pub name: String, pub inode: Option<i64>, pub size: i64, pub modified_at: i64, pub last_scan_time: i64, pub e_orientation: Option<i64>, pub file_type: i64, pub metadata_pending: bool, pub album_visible: bool }`
  - `pub(crate) struct FolderSyncSnapshot { pub rows_by_name: HashMap<String, FolderFileRow>, pub rows_by_inode: HashMap<u64, (i64, String)> }`
  - `pub(crate) fn load_folder_snapshot(conn: &Connection, folder_id: i64) -> Result<FolderSyncSnapshot, String>`（单条轻量 SQL；不再调用 50+ 列 JOIN 的 `get_files_by_folder_id`）
  - `pub(crate) fn build_new_file(folder_id: i64, file_path: &str, file_type: i64, raw_info: Option<RawInfo>) -> Result<AFile, String>`（纯文件解析，不打开 DB）
  - `pub(crate) fn insert_with_conn(&self, conn: &Connection) -> Result<usize, String>` 与 `AFile::add_to_db_on(conn: &Connection, ...) -> Result<(AFile, i32), String>`（复用已打开连接，不自动提交）
  - `pub(crate) struct FolderCatalogWriter { conn: Connection, bucket: Vec<FolderWrite> }`，`FolderWrite` 区分 `New(AFile)` / `ExistingUnchanged { id, path }` / `ExistingUpdated / Rename / Delete`；`push`、`flush_batch`（单事务，最多 250 项或 50ms，事务内使用 prepared statements）、`finish`。

- [ ] **Step 1: 写 snapshot 等价与查询次数测试**：用临时库创建 1 个 folder 含 300 个文件、重命名/删除场景；断言 `load_folder_snapshot` 返回 name/inode/size/modified_at/可见性与旧 `get_files_by_folder_id` 一致；用测试钩子统计 `open_conn` 调用，断言一次 `sync_folder_direct_files` 的文件夹读取次数从“每 folder 两次全列读取 + 每文件连接”降为固定常数。
- [ ] **Step 2: 写批量写入正确性测试**：插入跨 3 个批次（>250）的新文件、重复路径、同 inode 重命名、修改文件、标记未见删除；断言最终行数/字段/缩略图任务与旧路径一致；模拟第二批失败，断言第一批已提交且未被删除清理，重跑后补齐且不重复。
- [ ] **Step 3: 重构 `AFile` 写入辅助**：把 `new_with_raw_info` 中纯解析部分抽成 `build_new_file`；`insert` 调用 `insert_with_conn(open_conn()?)`；将 existing 分支改写为接收 `&Connection` 的 `add_to_db_on`，保留 cloud stub、XMP 延迟、motion photo、日期修正、注释导入等全部语义；现有 `add_to_db` 变成薄包装以保持调用方兼容。
- [ ] **Step 4: 实现 `FolderCatalogWriter`**：批量新文件用 `INSERT ... ON CONFLICT(folder_id,name) DO NOTHING RETURNING id`（旧 SQLite 兼容时用同事务 `last_insert_rowid` + 冲突回查）取 id；unchanged 用预编译 `UPDATE afiles SET last_scan_time=? WHERE id=?`；updated/rename/delete 复用现有字段更新逻辑并限定在同一事务；`flush_batch` 结束时 bump catalog revision（Task 3）。
- [ ] **Step 5: 接入 `sync_folder_direct_files`**：开头只加载一次 snapshot 作为 `db_inodes` 与后续删除候选；不再调用 `get_files_by_folder_id`；遍历目录时新文件先 `build_new_file`（Task 7 可进一步并行化）再 push writer；unchanged 走批量 mark-seen，同时按现有规则保留 comments/XMP 扫描触发条件；删除 pass 基于 snapshot 与 `seen_names/seen_inodes` 在 writer 中批量删除；`full_live_photo_reindex` 改用 snapshot 数据而不是重新全列查询。
- [ ] **Step 6: 保持锁边界**：writer 的 `flush_batch` 在 Task 5 的 album 写锁保护下执行，但仅在提交事务期间持锁；目录遍历、`build_new_file`、文件 stat 在锁外。
- [ ] **Step 7: 运行测试**：`cargo test --lib folder_sync -- --test-threads=1`、现有 `t_utils`/`t_sqlite` 测试、clippy 通过。
- [ ] **Step 8: 提交**：`git add src-tauri/src/t_sqlite/folder_sync.rs src-tauri/src/t_sqlite.rs src-tauri/src/t_sqlite/file.rs src-tauri/src/t_utils.rs && git commit -m "perf(scan): batch folder catalog writes and remove duplicate reads"`

## Task 7: 新文件元数据解析并行化与取消安全

**Files:**
- Create: `src-tauri/src/t_sqlite/scan_pipeline.rs`
- Modify: `src-tauri/src/t_sqlite.rs`（声明模块）
- Modify: `src-tauri/src/t_utils.rs`（`sync_folder_direct_files` 新文件批次走 pipeline）
- Modify: `src-tauri/src/t_sqlite/file.rs`（把 `new_with_raw_info_and_status` 中的元数据读取拆成可注入/可测试的纯解析函数 `build_new_file` 的调用链，保持扫描外行为不变）
- Test: `src-tauri/src/t_sqlite/scan_pipeline.rs` 模块内测试

**Interfaces:**
- Consumes: Task 6 的 `build_new_file`、`FolderCatalogWriter::flush_batch`、`generation` 取消检查、`FolderSyncOptions`。
- Produces:
  - `pub(crate) struct ScanPipeline { workers: usize, batch_size: usize }`
  - `pub(crate) fn run_parse_pipeline<T, F>(jobs: Vec<T>, workers: usize, parse: F, cancel: &dyn Fn() -> bool) -> Vec<Result<AFile, String>>`（或返回带原始索引的结果，保证 writer 映射回路径/任务）
  - `pub(crate) fn parse_worker_count(interactive: bool) -> usize`：交互/手动扫描 `available_parallelism().clamp(1, 4)`；后台同步最多 2。
  - pipeline 结果按批送 `FolderCatalogWriter::flush_batch`；每批前后检查取消，取消后不再启动新解析、不执行删除清理；已提交批次保留。

- [ ] **Step 1: 写 pipeline 单测**：用可控的 fake parser（记录并发计数、按索引返回结果/错误、某些任务在取消后返回）断言：并发不超过 `workers`；所有结果按输入索引可对应；单文件解析失败只影响该文件；取消后剩余任务不再被解析且结果不进入写入队列。
- [ ] **Step 2: 写集成测试**：生成一批临时最小 JPEG/占位文件（或用可注入 parser），验证 `parse_worker_count(false) <= 2`、`parse_worker_count(true) <= 4` 且至少 1，写入后的 DB 行与同步路径一致。
- [ ] **Step 3: 实现 bounded 解析 pipeline**：用 `std::sync::mpsc`/`thread::scope` 或 std 线程池建立固定数量 worker（避免为每文件夹反复建线程：在后台同步生命周期复用 `ScanPipeline` 实例）；新文件解析在工作线程执行，主线程/单写线程按结果批次调用 `FolderCatalogWriter`；不使用无界队列（通道容量 = `batch_size * 2`，避免内存膨胀）。
- [ ] **Step 4: 接入 `sync_folder_direct_files`**：新文件先分类/构造 job，批量解析后按原顺序提交；解析失败计入 `failed_file_count` 并继续；取消时调用现有 `sync_generation_valid`/`album_scan_active` 检查，保留已提交批次且跳过删除清理；同步处理 `on_first_batch`/进度回调，确保前端仍收到首次批次通知。
- [ ] **Step 5: 控制后台资源竞争**：后台 mtime sync 使用低并发 worker（<=2）并在每批之间配合 Task 5 的 yield；前台手动刷新使用较高并发但不超过 CPU 上限，避免抢占用户当前滚动/缩略图。
- [ ] **Step 6: 运行测试**：`cargo test --lib scan_pipeline -- --test-threads=1`、Task 6 集成测试、现有扫描测试、clippy。
- [ ] **Step 7: 提交**：`git add src-tauri/src/t_sqlite/scan_pipeline.rs src-tauri/src/t_sqlite.rs src-tauri/src/t_utils.rs ... && git commit -m "perf(scan): parallelize new-file metadata parsing with cancellation safety"`

## Task 8: 缩略图队列批量化、优先级与嵌入节流

**Files:**
- Modify: `src-tauri/src/t_sqlite/file.rs`（新增批量任务信息查询）
- Modify: `src-tauri/src/t_thumb_queue.rs`
- Modify: `src-tauri/src/t_embed_queue.rs`
- Test: `src-tauri/src/t_thumb_queue.rs` 内测试、`src-vite/tests/thumbnail-scheduler.test.mjs`

**Interfaces:**
- Consumes: `ThumbBackfill::take_batch`、`AFile::get_file_info`、Task 5 的锁隔离。
- Produces:
  - `pub(crate) struct ThumbFileInfo { pub file_path: String, pub file_type: i64, pub e_orientation: i64 }`
  - `pub(crate) fn get_thumb_file_info_batch(file_ids: &[i64]) -> Result<HashMap<i64, ThumbFileInfo>, String>`（`SELECT id, name, folder_id/路径字段, file_type, e_orientation FROM ... WHERE id IN (...)`，按 500 分批；不调用完整 `get_file_info` JOIN）
  - `pub enum ThumbPriority { Interactive, FolderSync, ScanRefresh, FacePrewarm }`，`ThumbnailJob` 增加 `priority`；队列按优先级出队，同级 FIFO
  - `ThumbnailReadyBatch { library_id, album_id, file_ids: Vec<i64>, invalidates: Vec<bool> }` 或按 `invalidate` 分组的事件批量，每 worker 每 32 个/50ms 合并 emit 一次；`thumbnail_ready` payload 保持现有字段形状
  - `t_embed_queue::enqueue_deferred(app, library_id, file_ids: Vec<i64>)`：对扫描/回填产生的嵌入请求批量延迟入队，用户主动操作仍走立即入队

- [ ] **Step 1: 写批量信息查询测试**：插入多条 `afiles`（含不同 orientation/file_type）断言 `get_thumb_file_info_batch` 返回值与逐条 `get_file_info` 一致；空数组/不存在 id 返回空而不报错。
- [ ] **Step 2: 写队列测试**：断言 `refill_backlog` 每批只发起一次批量文件信息查询（用测试计数器/查询次数钩子），不因某行缺失中断其余行；断言优先级顺序 `Interactive > FolderSync > ScanRefresh > FacePrewarm` 且同级 FIFO；断言连续生成 N 个任务时 `thumbnail_ready` emit 次数明显少于 N（按批合并）且 file_ids 不丢不重。
- [ ] **Step 3: 实现批量回填**：`refill_backlog` 取出一批 rows 后收集 file_ids，调用 `get_thumb_file_info_batch`，用结果构造 jobs；orientation 覆盖规则保持不变；删除逐行 `get_file_info`。
- [ ] **Step 4: 实现优先级队列与事件合并**：用按优先级分桶的 `VecDeque` 替代单一 FIFO；`process_job` 返回生成结果，worker 本地累计 `pending_events`，达到数量或时间阈值后一次 emit；`invalidate` 不同的结果分组合并或保留每组标记，前端按数组逐项更新。
- [ ] **Step 5: 嵌入请求节流**：扫描/文件夹同步路径不再在每张缩略图生成后立即 `t_embed_queue::enqueue`，改为收集文件 id 后调用 `enqueue_deferred`（去重、批量提交、延迟到缩略图队列空闲或固定短延迟）；用户主动打开/筛选触发的嵌入仍即时。确保退出/切换库时积压可持久化或安全丢弃，不跨库。
- [ ] **Step 6: 运行测试**：`cargo test --lib t_thumb_queue -- --test-threads=1`、`cargo test --lib t_embed_queue -- --test-threads=1`、`node --test src-vite/tests/thumbnail-scheduler.test.mjs`、clippy。
- [ ] **Step 7: 提交**：`git add src-tauri/src/t_sqlite/file.rs src-tauri/src/t_thumb_queue.rs src-tauri/src/t_embed_queue.rs src-vite/tests/thumbnail-scheduler.test.mjs && git commit -m "perf(thumbs): batch queue refill and prioritize interactive thumbnails"`

## Task 9: WAL / checkpoint 与连接治理

**Files:**
- Modify: `src-tauri/src/t_sqlite.rs`（PRAGMA 配置、`StorageMaintenance` / checkpoint 辅助）
- Modify: `src-tauri/src/t_storage.rs` 或连接池实现文件（确认当前连接池/checkpoint 位置后修改）
- Modify: `src-tauri/src/t_utils.rs`、`src-tauri/src/t_startup.rs`（在空闲时调用 checkpoint，不阻塞启动）
- Test: `src-tauri/src/t_sqlite.rs` 内测试

**Interfaces:**
- Consumes: Task 6 单一写入连接/批提交、Task 5 作业空闲信号。
- Produces:
  - `pub fn checkpoint_if_idle(force: bool) -> Result<CheckpointOutcome, String>`：仅在无前台重型查询/无活跃写事务时执行 `PRAGMA wal_checkpoint(PASSIVE)`；超过 WAL 阈值（默认 32MB）或扫描批次结束时调用
  - `pub fn configure_write_connection(conn: &Connection) -> Result<(), String>`：统一设置 `busy_timeout`、`journal_mode=WAL`、`synchronous=NORMAL`、`wal_autocheckpoint=0` 与临时表/缓存 PRAGMA；读连接不设置 `query_only` 于连接池共享连接上，避免影响写连接
  - shutdown/清理库路径调用 `PRAGMA wal_checkpoint(TRUNCATE)` 仅做 best effort

- [ ] **Step 1: 写 WAL 行为测试**：临时库上启用 WAL，用多个连接连续写入多批数据，断言在多次 `checkpoint_if_idle` 后 WAL 文件大小受阈值控制；测试中途保持一个读快照连接，断言被动 checkpoint 不破坏其一致性且不会抛错中断业务。
- [ ] **Step 2: 写配置测试**：断言写连接 PRAGMA 返回 `journal_mode=wal`、`wal_autocheckpoint=0`、`synchronous=1`；启动关键路径不调用 `VACUUM`/`optimize_catalog`/阻塞式 `TRUNCATE` checkpoint。
- [ ] **Step 3: 实现 checkpoint 治理**：统一写连接配置；移除每文件/每次 `open_conn` 触发的显式 checkpoint（如有），在扫描每文件夹批次结束且 `background_sync_should_yield` 为 false 时调用 `checkpoint_if_idle(false)`；应用退出/切库清理时调用 `TRUNCATE` best effort。
- [ ] **Step 4: 接入启动与扫描**：`schedule_folder_mtime_sync` 完成一个文件夹的批提交后检查 WAL 大小阈值并空闲时 checkpoint；不把 checkpoint 放进用户首屏查询或 UI 等待路径。
- [ ] **Step 5: 运行测试**：`cargo test --lib t_sqlite -- --test-threads=1`、`cargo test --lib t_storage -- --test-threads=1`、clippy。
- [ ] **Step 6: 提交**：`git add src-tauri/src/t_sqlite.rs src-tauri/src/t_storage.rs src-tauri/src/t_utils.rs src-tauri/src/t_startup.rs && git commit -m "perf(storage): move WAL checkpoint off hot paths"`

## Task 10: 全链路回归、文档与发布门禁

**Files:**
- Modify: `docs/performance-engineering.md`
- Modify: `PROJECT_STATUS.md`
- Modify: `README.md`（保持 UTF-16LE BOM 编码）
- Modify: `src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`、`src-vite/package.json`、`src-tauri/tauri.conf.json`（若发布下一版本，统一版本号）
- Test: 现有 Rust/前端全量测试

**Interfaces:**
- Consumes: Task 1–9 全部接口。
- Produces: 可发布构建与可核对验收记录。

- [ ] **Step 1: 运行 Rust 全量串行测试**：在 `src-tauri` 执行 `$env:RUST_TEST_THREADS='1'; cargo test --lib -- --test-threads=1`，期望 0 failed；再执行 `cargo clippy --all-targets -- -D warnings`。
- [ ] **Step 2: 运行前端门禁**：`powershell -NoProfile -ExecutionPolicy Bypass -File .verify\run_frontend_gates.ps1`，期望末尾 `FRONTEND GATES OK`（含 typecheck×3、test:all、组件、locales、build、e2e）。
- [ ] **Step 3: 发布构建**：`powershell -NoProfile -ExecutionPolicy Bypass -File .verify\run_release_build.ps1`，确认生成的 `src-tauri/target/release/Lap.exe` 版本正确、启动无回归；不动用户正在运行的旧实例。
- [ ] **Step 4: 真实库只读验证边界**：先确认获得用户同意并备份 `default.db*`/`needs-check`/WAL；不得在计划阶段直接写真实库。验证时只用新构建打开且有备份，检查启动日志中不再出现“启动即全库 folder 分组查询”或长 `query` 轨迹、缩略图队列在扫描期间持续推进、切换/退出后 WAL 大小受控；不把真实库的耗时/准确率写成基准。
- [ ] **Step 5: 更新文档**：在 `docs/performance-engineering.md` 记录根因、改造点、失败模式与验证方法（不写死用户真实库基准数字）；在 `PROJECT_STATUS.md` 增加对应版本记录；按原编码更新 `README.md` 版本说明。
- [ ] **Step 6: 最终提交**：`git add` 全部改动并 `git commit -m "perf: complete LAP performance root-fix validation and docs"`。

---

## 自检清单

- **根因覆盖：** 全库 folder 分组 → Task 2；单组取文件路径表达式 → Task 2；重复刷新/启动空档 → Task 1 + 4；扫描逐文件事务/重复全列读取 → Task 6；元数据同步解析 → Task 7；专辑锁阻塞缩略图 → Task 5；缩略图 N+1/事件/嵌入竞争 → Task 8；WAL checkpoint → Task 9。
- **类型一致性：** Task 3 的 `get_grouped_query_rows` 返回 `Option<GroupedQueryResult>`，Task 4 的 coordinator 必须按 `null` 处理取消结果；Task 6 的 `FolderCatalogWriter::flush_batch` 是 Task 5/7 唯一写锁提交入口；Task 8 的批量事件 payload 保持 `library_id/album_id/file_ids/invalidate` 与现有前端监听一致。
- **Review Focus 对应测试：** 大库过滤等价性在 Task 2；启动查询序列在 Task 4；扫描/缩略图并发与删除竞态在 Task 5；取消/重跑幂等在 Task 6/7；缓存失效与 WAL 在 Task 3/9。
