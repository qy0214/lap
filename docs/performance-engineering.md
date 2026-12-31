# 性能工程记录（合并归档版）

> 本文合并归档了四份早期性能文档（`PERFORMANCE.md`、`PERF_IMPROVEMENT_PLAN.md`、`GPU_ACCELERATION_PLAN.md`、`PERFORMANCE_SCAN_FIX.md`，均已全部实施完毕），只保留仍然有效的**长期事实**；逐项方案、实施细节与实测日志可从 git 历史取回（精简前最后版本见提交历史）。

## 1. Fork 定位（长期有效）

- 上游 `julyx10/lap`（只读，不向上游推送）；本分支 Windows x64-only，产出 MSI + 免安装便携 zip。
- 两条更新通道：**性能实验版**（手动下载 + 打开发布页）与**上游正式版**（自动更新）。
- 所有性能改造**硬件无关**：并发数、batch 尺寸、执行器（CPU/GPU）选择均由运行时探测决定；无 GPU / 少核 / 低内存机器自动降级到原行为，识别结果与原实现等价（embedding 余弦相似度 ≥ 0.99，聚类人数偏差 ≤ 2%）。

## 2. 已落地的性能工程（全部完成，2026-12）

| 主题 | 结果 | 备注 |
|---|---|---|
| 入库速度「三刀」 | 12.6 → 28.5 张/秒（2.26×） | ① CLIP 嵌入降核（`LAP_AI_THREADS`）② 存在性检查点查询 + readback 消除 ③ XMP 导入移出热路径（`t_xmp_queue.rs`） |
| 缩略图存储 | 每张一文件的碎片缓存 → 分片库 thumbstore（`f77ee4b9`） | 旧缓存降级为 legacy 只读层 |
| GPU 路径 | DirectML 在 ort 2.0.0-rc.10 上不可用（不产生设备/会创建即崩溃），最终走 CUDA EP | GPU 探测失败自动回落 CPU 多 worker |
| 卡顿修复 | 40 万行 `afiles` 上的实测归因与改动 | 详情见 git 历史的 `PERFORMANCE_SCAN_FIX.md` |
| 启动/滚动假死治理 | 跳过正常启动的全量 `quick_check`、收紧 WAL/连接池、缩略图协议直出 | 见 §5；真实图库只读验证，未记录准确率/性能基准数字 |

## 3. 环境变量（仍然有效）

| 变量 | 默认 | 作用 |
|---|---|---|
| `LAP_FACE_GPU` | Windows 上启用 | `0`/`false` 禁用 GPU 路径 |
| `LAP_FACE_GPU_DEVICE` | 自动 | 固定 GPU 设备 id |
| `LAP_FACE_GPU_WORKERS` | `2` | GPU 模式并发会话数（1..=8） |
| `LAP_FACE_EMBED_BATCH` | 启用 | `0` 关闭 TTA 视图批量推理（每脸一次 (N,3,112,112) 调用；模型无动态 batch 轴时自动回落逐张） |
| `LAP_AI_THREADS` | `cores/4` | 后台 CLIP 嵌入线程数（1..=32） |
| `LAP_BENCH_MODELS` | unset | `lap bench` 的模型目录（`--models` 未给时） |

## 4. 当前基准与验证入口

- 吞吐/分段计时：`lap bench --dir <dir> [--n 300] [--accel auto|cpu|gpu]`（`.verify/run_sim_bench*.ps1`）
- 门禁脚本：`.verify/run_final_gates.ps1` / `run_frontend_gates.ps1` / `run_p0_gate.ps1`
- 当前数字口径与门禁基线见 `PROJECT_STATUS.md` 与 `AUDIT_REPORT.md`（精简版）。

## 5. 启动/滚动卡顿与假死治理（2026-12-30）

### 5.1 日志证据（真实图库只读观察，不作性能基准）

- 启动日志 `database-started` → `database-ready` 曾耗时 39.4 s（2026-12-29 16:13）与 24.4 s（14:25）。
- 图库 `default.db` 约 1666.5 MB，同级 `-wal` 约 814.3 MB；SQLite 连接池峰值出现 33 个 idle 连接。
- 启动后与滚动期间日志出现大量 `ResizeObserver loop` 警告；结构变更时数百个逐项 ResizeObserver 同时回调。

### 5.2 已实施改动

| 优先级 | 改动 | 目的 |
|---|---|---|
| P0-1 | 正常启动跳过全量 `PRAGMA quick_check(1)`；仅当 `<db>.needs-check` 脏标记存在（异常退出/被杀）时检查。启动写标记，干净退出与切换库时 checkpoint 并移除 | 消除每次启动对多 GB 库的全表扫描；异常退出仍有完整性保护 |
| P0-2 | 连接池 hard cap `POOL_MAX_IDLE = 8`（超限关闭连接）；连接 PRAGMA 增加 `journal_size_limit=64MB`、`cache_size=-32MB`、`mmap_size=256MB`、`temp_store=MEMORY`；缩略图分片 `journal_size_limit=16MB`、`wal_autocheckpoint=1000`；启动/切库/退出执行 `wal_checkpoint(TRUNCATE)`，退出清空并 checkpoint 全部分片 | 避免 idle 连接固定 WAL 读标记、WAL 只增不减、页缓存随连接数膨胀；分片 WAL 不再长期残留数百 MB |
| P0-3 | 启动维护不再自动 VACUUM/freelist 检查；改为设置页手动“优化数据库/释放空间”（`optimize_catalog`，返回 `freedBytes`） | 全量 VACUUM 在独占锁内重写数 GB 文件，是启动假死主因；保留为显式操作 |
| P1-后端 | 缩略图批量查询去掉逐行 `get_file_info` N+1（批量查 `afiles(id, album_id, file_path)`）；查询/列表类纯 SQLite async 命令包进 `spawn_blocking`，缩略图单张命令同样移出 async 工作线程 | 避免阻塞 Tauri 异步运行时/主线程，降低滚动和切相册时的 IPC 排队 |
| P1-前端 | 主网格 `getFileListThumb` 直接赋 `thumb://` / `http://thumb.localhost` 协议 URL，不再经 `get_file_thumbs` 取 base64 JSON；保留 `forceRegenerate` 的 `repair=true` 语义与 `rawThumbnailStale` 失效重取；`Thumbnail.vue` 仅在旋转 geometry 项挂 ResizeObserver，状态徽标宽度改由根字号计算 | 去掉每屏几十 MB base64 序列化/反序列化与内存缓存；消除大量 ResizeObserver 循环警告 |

### 5.3 最佳实践依据

- SQLite 官方 WAL 文档：提交时默认按 1000 页阈值自动 checkpoint，最后一个连接关闭时也会 checkpoint；长读事务会阻止 checkpoint 越过其读标记继续推进。因此关闭多余 idle 连接并显式 TRUNCATE 是控制 WAL 体积的关键（<https://sqlite.org/wal.html>）。
- SQLite `PRAGMA journal_size_limit`：限制 WAL 在 checkpoint/重置后保留的最大字节数；不设置时 WAL 会保持历史高水位（<https://www.sqlite.org/pragma.html#pragma_journal_size_limit>）。
- Tauri 2 IPC 重写说明：大 payload 走 JSON IPC 开销明显，直接从文件系统给 WebView 供图优先用 `convertFileSrc`/自定义协议（<https://v2.tauri.app/blog/tauri-20/>）。本项目的 `thumb://` 协议同理，并按需在浏览器侧完成缓存与并发加载。

## 6. 查询卡顿、扫描假死与并发根因修复（2026-12-31，v0.0.13 同版本）

### 6.1 根因（只读日志 / 查询计划 / 代码审查）
- **按文件夹分组查询不可索引**：`query_groups` / `get_grouped_query_rows` 对 `GROUP_BY_FOLDER_PATH` 使用 `COALESCE(b.path,'unknown-folder')` 分组并套 `SELECT DISTINCT`，携带相册过滤、live photo 排除等逐行相关子查询；在 20 万级文件中，offset/limit 很小也会先做全库聚合并出现秒到数十秒级停顿。
- **单组取文件仍按路径表达式过滤**：`get_query_files_in_group` 用 `COALESCE(b.path,...) = ?`，无法走 `folder_id` 索引。
- **启动查询重复与空档**：`Content.vue` 查询 watcher 为 `immediate: true`，在 `libConfig._initialized` 尚未恢复时先发查询；文件夹视图又在 `firstBatch` 与最终同步结果各刷新一次，同一查询指纹没有去重与取消。
- **后台 mtime 同步抢锁**：启动后立刻启动全库 mtime 同步；dirty folder 扫描在整个文件夹期间持有 `album_sync_lock` 与库读锁；缩略图 worker 的 `process_folder_sync` 也需要同一把 album 锁，扫描期缩略图大量等待（`avg_lock`/`avg_permit_wait` 远大于 `avg_thumb`）。
- **扫描重复读取与逐文件事务**：每文件夹读取完整 50+ 列 JOIN 两次（删除判断与 live photo reindex 再读），新文件逐个 `open_conn()` + 单条自动提交，元数据解析全串行。
- **缩略图队列 N+1 与事件风暴**：`refill_backlog` 逐行 `get_file_info`；每生成一张立即 `emit("thumbnail_ready")` 并立即 enqueue embed；FIFO 队列无法让用户当前可见请求插队。
- **WAL / checkpoint 热路径**：写连接默认 `wal_autocheckpoint`，启动/切库同步 checkpoint 与长写事务叠加，造成额外停顿与 WAL 膨胀。

### 6.2 改造点
| 任务 | 改动 |
|---|---|
| Task 1 | 新增 `t_query_timing.rs`：查询/同步入口记录耗时与摘要（只含 groupBy/sort/filter 布尔与 searchFolder/searchAllSubfolders 是否存在，不输出搜索词或完整路径）；提供前台查询活跃计数供后台节流使用。 |
| Task 2 | 新增 `t_sqlite/group_queries.rs`：可见文件夹作用域 CTE + 按 `folder_id` 聚合，`FileOnly` 文件夹级快速路径与 `Full` 旧 SQL 逐字节等价；单组取文件改走 `resolve_folder_group` + `folder_id` 索引；迁移 45 新增 `idx_afiles_folder_agg` 覆盖索引；保留相册排除、搜索排除、live photo 配对排除、未知文件夹与排序语义。 |
| Task 3 | catalog revision + 17 条分组结果缓存（所有增删改/迁移写入口 bump）；查询命令支持 `request_id` 与 `cancel_query`，取消后返回 `Ok(None)` 且不残留 progress handler；前端 API 透传 request id。 |
| Task 4 | 新增 `queryOrchestrator.js`（`queryFingerprint`、`GroupedQueryCoordinator`、`CoalescedRefresh`、`ContentQueryActivation`）并接入 `Content.vue`：`_initialized` 门闩恢复后只发精确文件夹查询；同指纹并发共享；新指纹取消旧查询；`firstBatch` + 最终同步刷新合并；`FolderMtimeSyncResult.current_folder_changed` 标记真实变更。 |
| Task 5 | `schedule_folder_mtime_sync` 启动延迟 1.5s 并等待首屏查询最多 8s；后台每文件夹处理完后按 `background_sync_should_yield` 让路 300ms；`sync_dirty_folders_by_mtime` / `sync_single_folder` 不再在整个文件夹同步期间持有 album/库锁，改为 `FolderSyncWriteGate` 每次写入短持「库读锁 → album 锁」并校验库/代次/删除状态；缩略图 `process_folder_sync` 移除 album 锁，只保留 `FILE_REFRESH_LIBRARY_LOCK.try_read()` 到缩略图生成与可见性校验结束；删除相册、删除库、切库、清理/优化/备份恢复等破坏性操作使用库写锁。 |
| Task 6 | 新增 `t_sqlite/folder_sync.rs`：轻量 snapshot 单条 SQL（name/inode/size/modified/可见性/待处理标记等）取代重复全列读取；`FolderCatalogWriter` 单事务批量写 New / ExistingUnchanged / Rename / Delete（250 条或 50ms），提交后统一 bump revision、入队 XMP、删除缩略图文件；重复路径冲突安全标记已见；批次失败整批回滚且已提交批次保留。 |
| Task 7 | 新增 `t_sqlite/scan_pipeline.rs`：有界并发元数据解析（交互 1–4 worker、后台 1–2 worker，批 256），结果按输入索引回填；取消后不启动新任务、丢弃晚到结果、不进入写入队列。 |
| Task 8 | `AFile::get_thumb_file_info_batch` 按 500 分批批量查询；缩略图队列改优先级桶 `Interactive > FolderSync > ScanRefresh > FacePrewarm`（同级 FIFO）并按批回填；worker 本地按 32 条/50ms 合并 `thumbnail_ready`；扫描/回填嵌入请求走 `t_embed_queue::enqueue_deferred`（75ms/512 批去重），交互请求仍即时入队。 |
| Task 9 | `configure_write_connection` 统一 PRAGMA（WAL、`synchronous=NORMAL`、`wal_autocheckpoint=0` 等）；`checkpoint_if_idle(force)` 用 PASSIVE，非 force 时要求前台空闲且 WAL 达到 32MB 阈值；启动热路径移除 `truncate_wal_at`，退出/切库仍 best-effort TRUNCATE；每个后台文件夹批次后按需 checkpoint。 |

### 6.3 失败模式与保护
- **查询取消 / 切换视图**：取消仅中断当前 SQLite 查询并返回 `null`，旧 Promise 结果不会覆盖新查询；相同指纹的进行中请求共享，不会重复启动。
- **扫描取消 / 中途退出**：已提交批次保留且下次扫描补齐；未完成批次不执行“删除未见文件”清理；取消时返回且不写入晚到解析结果。
- **批次写入失败**：单事务回滚该批所有行，已提交批次不受影响；重复路径通过 `ON CONFLICT(folder_id,name) DO NOTHING` 与回查处理，不产生重复行。
- **锁顺序与删除竞态**：统一按「库读写锁 → album 同步锁」获取；album 删除/库切换等待当前短操作结束；缩略图验证 `album_removal_pending` 与可见性，避免生成孤儿缩略图。
- **缓存一致性**：所有 catalog 写入口提交后递增 revision；库切换/清空连接池时清空分组缓存。
- **WAL 增长**：热路径不再显式 checkpoint；空闲时 PASSIVE checkpoint 不破坏读者快照，WAL 超过阈值或退出/切库时才回收。

### 6.4 验证方法
- **Rust 串行单测**：`group_queries`（旧 SQL 等价、过滤组合、EXPLAIN 查询计划、缓存失效、取消）、`folder_sync`（snapshot 等价、跨 250 条批写、重复路径、重命名、删除、批次失败回滚与重试）、`scan_pipeline`（并发上限、索引对应、失败隔离、取消）、`t_thumb_queue`（优先级/FIFO、批量回填、事件合并、锁隔离）、`t_embed_queue`（延迟批入队去重）、`wal_tests`（PRAGMA、PASSIVE 与读者快照、空闲跳过）、`t_query_timing`（摘要脱敏）。
- **前端单测/门禁**：`queryCancellation.test.mjs`、`content-query-orchestration.test.mjs`、`Thumbnail` 调度测试；完整门禁 `.verify/run_frontend_gates.ps1`（typecheck×3、test:all、组件、locales、build、GUI 浏览器 e2e）。
- **静态与发布**：`cargo clippy --all-targets -- -D warnings`；`.verify/run_release_build.ps1`。
- **真实图库边界**：本机真实图库只作只读材料；任何写入性验证需先获得用户同意并备份 `default.db*`/WAL/needs-check；文档与测试不记录真实图库的准确率或性能基准数字。

## 7. 第二轮根因修复：WAL 治理、可见性查询、版本缓存、缩略图批写与查询取消（2026-12-31，v0.0.13 同版本）

> 实施计划：`docs/superpowers/plans/2026-12-31-lap-performance-round2.md`（Task 1–6）。版本号保持 0.0.13，不动版本文件；未执行真实图库写入性验证（见 §7.5）。

### 7.1 根因（只读日志 / 查询计划 / 代码审查）
- **WAL 无界增长**：写连接 `wal_autocheckpoint=0`、`checkpoint_if_idle` 在前台活跃或 WAL 较小时直接跳过、只做 PASSIVE 且不重试/不升级 TRUNCATE；扫描与缩略图持续写入导致 `-wal` 长期高位，每个读查询都要遍历不断增长的 WAL。
- **逐文件相关子查询**：`build_scoped_search_parts` 的 Full 作用域仍包含 live photo companion `NOT IN (SELECT …)`、`album_query_predicate`（每行 `EXISTS afolders JOIN albums` + `json_each(excluded_folders)`）与 `search_exclusion_condition`（每行查 `afolders`）；`query_files`/count 计划均带 `CORRELATED SCALAR SUBQUERY`。
- **分组切片重建 CTE 且无条件 `GROUP BY a.id`**：`grouped_files_slice_query` / `grouped_file_ids_query` 每个切片重建可见性作用域，`defer_page_join` 也不支持 WITH 前缀。
- **缓存失效过粗**：`bump_catalog_revision()` 直接 `GROUP_QUERY_CACHE.clear()`，扫描 batch 与大量元数据写把刚算好的结果整体清空；count/sum 与可见计数没有版本缓存。
- **缩略图元数据逐条 autocommit 写库**：`AThumb::insert` 每次取连接单条 `INSERT OR REPLACE`，保存后 `get_or_create_thumb_locked` 又 `fetch_for_library` 回读。
- **后台任务不感知前台活跃与 WAL 压力**：扫描导入、缩略图 worker、嵌入任务持续抢写锁与 CPU；同时 Interactive 缩略图又必须不被节流。
- **前台查询不可取消 + 事件刷新风暴**：四个查询命令无 `request_id`；`library-total-refreshed` / `refresh-content` 等事件直接触发整页 `updateContent(true)`，升级前先清空界面造成闪烁与重复查询。

### 7.2 改造点
| 任务 | 改动 |
|---|---|
| Task 1（`f81fbdaa`） | WAL 自动治理与后台写入背压：新增 `WAL_SOFT_CHECKPOINT_BYTES=32MB`、`WAL_TRUNCATE_THRESHOLD_BYTES=256MB`、`WAL_HARD_PAUSE_BYTES=512MB`、`WAL_AUTOCHECKPOINT_PAGES=1000`、`WAL_MAINTENANCE_TICK=1s`；`plan_checkpoint`（soft→PASSIVE、truncate 且前台空闲→TRUNCATE、truncate 且前台活跃→PASSIVE）、`next_background_pause`（hard 起停、迟滞回落到 soft 以下才恢复）、`wal_size_bytes`、`checkpoint_with_mode`、`release_idle_connections`；`configure_write_connection` 恢复 `wal_autocheckpoint=1000` 兜底；`t_utils::start_wal_maintenance` 常驻线程 `wal-maintenance` 每秒执行计划、TRUNCATE 前释放 idle 连接、写背压原子并节流记录 `[wal]` 日志；退出/切库 `stop_wal_maintenance`；旧 `checkpoint_if_idle(force)` 改为委托 `plan_checkpoint`。 |
| Task 2（`962c60bd`、`0248274c`） | 共享可见性作用域：最终实现为 `t_sqlite_paging::visibility_folder_subquery/visibility_folder_join`——把每个文件夹的 album 属性、`excluded_folders`、`file_types`、`small_image_filter` 与 search exclusion 结果收拢为一个派生表，并在子查询末尾加承重的 `LIMIT -1` 强制规划器只做一次 `MATERIALIZE vf` / `CO-ROUTINE vf`（去掉 LIMIT 会被展平回逐行相关子查询；SQLite 无 `AS MATERIALIZED` 语法）。`AFile::visibility_core_conditions` 输出相册媒体过滤（基于 `vf`）、shared join 上的 live photo companion 排除与 `vf.search_ok = 1`；count/sum、file ids、分页文件列表、`get_library_visible_counts_on` 统一引用同一 join；`defer_page_join` 在谓词含 `vf.` 时外层也带同一 join。`group_queries.rs` 重写为无 `WITH` 的单条查询：文件夹分组 `GROUP BY COALESCE(vf.path,'unknown-folder')`、组排序读 `COALESCE(b.modified_at, b.created_at, 0)`、`file_group_lookup_parts` 共享文件级条件，`build_grouped_file_ids_query` / `build_grouped_files_slice_query` 仅在 `person_id > 0` 扇出时保留 `GROUP BY a.id`。`count_files_and_visible_counts_match_legacy_sql` 以 9 组参数矩阵（all/favorite/unrated/photos/videos/folder_small/subtree_keep/date_range）对比旧标量 SQL oracle 的 count/sum、file ids、`get_query_files(0,0)`、分页与可见计数；`bulk_query_plans_materialise_visibility_once` 断言 count/list 计划含 `MATERIALIZE vf` 或 `CO-ROUTINE vf`、无 `SCAN primary_file`、无外层展平的 `CORRELATED SCALAR SUBQUERY 13`；`folder_group_query_plan_avoids_temp_distinct_and_uses_folder_index` 断言文件夹分组走文件夹索引且无 `TEMP B-TREE FOR DISTINCT`。 |
| Task 3（`0308c250`） | 版本键缓存：`RevisionCache<T>`（键含 `db_key`、`revision`、业务 key；命中提升 LRU；revision 变化即逻辑 miss 但不清表；超 limit 淘汰最旧）；`GROUP_QUERY_CACHE_LIMIT=16`、`COUNT_QUERY_CACHE_LIMIT=64`、`VISIBLE_COUNT_CACHE_LIMIT=16`；`bump_catalog_revision()` 仅 `fetch_add(1)`；`store_*` 写入前在锁内比对 revision，防止旧并发结果覆盖新 revision；`clear_conn_pool` 仍清空缓存并失效搜索索引缓存；可见计数无 library id 时按 `visible|当天日期` 键缓存，带 id 时直查不缓存以避免外部连接串库。**bump 调用点审计结论**：现有调用点均为影响文件查询的写路径，缩略图/嵌入/情景/人脸等写入原本就不 bump，因此本轮未移除任何 bump 调用点（按“保留全部影响查询的 bump”收敛，而非删除）。 |
| Task 4（`293b0c8a`） | 缩略图元数据批量写：`AThumb::store_thumb_pixels` 先把像素写入分片存储，`get_or_create_thumb_locked` 直接返回内存中的 `AThumb`（不再 `fetch_for_library` 回读）并把元数据 `PendingThumbUpsert { library_id, thumb }` 入队；`THUMB_UPSERT_BATCH_SIZE=64`、`THUMB_UPSERT_FLUSH_INTERVAL_MS=200`；`flush_pending_thumb_upserts` 按 `library_id` 分组（默认库走池连接，其它库按 `t_storage::get_library_db_path` 打开对应库，禁止跨库写），每库单事务 `INSERT OR REPLACE INTO athumbs`，外键冲突（文件已删）跳过该行并计数，其它错误整批回滚并把当前及后续分组 `push_front` 回队列；`fetch_for_library`/`fetch_record` 入口先 flush 保证读己之写；缩略图写入不 bump catalog revision。后台节流：新增 `t_background_pacer.rs`（`BackgroundWork::{Scan,FolderSync,ThumbBackground,Embedding}`、`delay_for(work, base, foreground_active, paused)`、`should_pace_background`、`wait_while_background_paused`——硬上限暂停轮询 100ms、≥200ms 等待；前台活跃时 Scan 80ms / FolderSync 60ms / Thumb 40ms / Embedding 200ms 退避；空闲且 WAL 正常为 0），接入 `t_thumb_queue` worker（`Interactive` 永不节流且硬上限暂停下仍落库）、`sync_dirty_folders_by_mtime`、`schedule_synced_file_processing` 与 `t_embed_queue` worker，等待均在事务与锁外。 |
| Task 5（`b2956ca7`） | 前台查询取消 + 前端编排：`t_cmds.rs` 新增 `QueryCancelRegistration`（`Drop` guard 按 `Arc::ptr_eq` 只移除自己的条目，错误/取消/panic 路径都清理）与 `request_id: Option<String>`；`get_query_files` / `get_query_count_and_sum` / `get_query_file_ids` / `get_grouped_file_position` 返回 `Result<Option<T>, String>`，取消与未找到均返回 `None`；`file.rs` 的 `get_query_files_cancellable` 与 `t_sqlite_query.rs` 的 `get_query_count_and_sum_cancellable` / `get_query_file_ids_cancellable` / `get_grouped_file_position_cancellable` 在查询前、逐行迭代/完成后检查 flag，取消返回 `Ok(None)` 不产出部分结果，原签名保留为委托包装。前端：`api.js` 四个查询 API 仅在 `requestId` 存在时传 `requestId`（旧调用参数不变）；`queryOrchestrator.js` 新增 `ContentQueryCoordinator`（files/count/fileIds/position 四通道；同指纹同 offset/limit 单飞；新指纹取消旧指纹全部请求并 generation++；仅当前 generation 返回结果，否则 `null`；`cancelQuery` 失败/同步抛错均吞掉；`cancelAll` 清空 in-flight 且后续同 key 可重新发起）与 `CoalescedUpdater extends CoalescedRefresh`（默认 125ms）。`Content.vue` 接入：`getCurrentQueryCountAndSum`/`getCurrentQueryFiles`/`getCurrentQueryFileIds`/`resolveGroupedFileIndex` 走协调器；`updateContent`、组件卸载与切库时 `cancelAll()`；`album-accessibility-changed` / `library-total-refreshed` / `refresh-content` 的整页刷新改为 `CoalescedUpdater` 按视图 key（库 id、侧栏、pane、相册/文件夹、子文件夹开关、临时视图）合并，过期 key 跳过；`refreshLibraryTotalCount` 也合并为 125ms；`thumbnail_ready` 仍只更新对应缩略图与元数据，不触发整页重查询；同视图 `updateContent` 保留旧行/滚动直到新结果到达（切视图仍立即清空），`getFileList` 收到 `null`（取消/过期/失败）直接返回不清空磁盘列表、不弹错误。 |
| Task 6 | 全量回归、发布构建、文档更新；真实库验证未执行（见 §7.5）。 |

### 7.3 失败模式与保护
- **SQL 语义漂移**：等价性矩阵逐字段对比旧标量 SQL oracle（count/sum、file ids、分页列表、可见计数、分组列表与切片），覆盖相册排除（含 Windows 分隔符与子树前缀）、`file_types`、`small_image_filter`、无 album/无 folder、search exclusion、live photo 主文件不可见、person 扇出去重与 date/favorite/rating 过滤；EXPLAIN 断言锁定“一次物化可见性 + 无外层展平相关子查询 + 无临时 DISTINCT”。
- **取消后的数据正确性**：取消不返回部分列表（`Ok(None)`/`null`），UI 忽略旧 generation 结果；`QUERY_CANCELLATIONS` 条目成功/错误/取消路径均由 Drop guard 清理，不误取消其它请求。
- **WAL/背压**：维护线程在事务与锁外执行 checkpoint 与等待；TRUNCATE 前先释放 idle 连接，busy 时下一个 tick 重试或降级 PASSIVE；硬上限只暂停后台写入，Interactive 缩略图与前台保存不受影响；恢复需回落到 soft 以下（迟滞）；`wal_autocheckpoint=1000` 兜底；未触碰真实库文件。
- **缩略图批写**：按 `library_id` 路由到对应库路径；同库单事务；FK 冲突单行跳过、非 FK 错误回滚并恢复队列；读取入口先 flush 保证读己之写；缩略图写不 bump revision。
- **缓存一致性与有界性**：缓存键含 db key + revision + 业务 key/日期；revision 变化逻辑失效不清表；存取均在锁内比较 revision；容量上限真实淘汰最旧；相册/文件夹/标签/删除/导入等影响查询的写路径全部保留 bump。

### 7.4 验证方法与证据
- **Rust 串行全量**：`cargo test -- --test-threads=1` → **715 passed / 0 failed / 17 ignored**（忽略项与上轮基线相同，无新增 `#[ignore]` 掩盖失败）；新增测试均在模块内 `#[cfg(test)]`（`visibility_equivalence_tests` 4 项、`query_cancel_tests` 2 项、`thumb_store_integration_tests` 新增 3 项、`t_background_pacer` 3 项、`RevisionCache`/缓存失效 2 项、`plan_checkpoint`/`next_background_pause` 等 WAL 测试）。
- **clippy**：`cargo clippy --all-targets -- -D warnings` → 0 告警。
- **前端门禁**：`.verify/run_frontend_gates.ps1` → `FRONTEND GATES OK`（typecheck×3 = 0、`test:all` 599 passed、`test:component` 18 文件/95 用例、`test:locales` 3 passed、build、GUI 浏览器 e2e）；`content-query-orchestration.test.mjs` 与 `queryCancellation.test.mjs` 合并 25 passed（含协调器单飞/取消/`CoalescedUpdater` 125ms/`api.js` 可选 `requestId` 测试）。
- **发布构建**：`.verify/run_release_build.ps1` 成功，`src-tauri/target/release/Lap.exe` 版本保持 0.0.13；版本文件（`Cargo.toml` / `Cargo.lock` / `package.json` / `src-tauri/tauri.conf.json`）无 diff。
- **文档编码**：`README.md` 保持 UTF-16LE BOM；本文与 `PROJECT_STATUS.md` 为 UTF-8 LF；不写真实图库准确率/性能基准数字。

### 7.5 遗留风险与待办
- **真实图库写入性验证未执行**：标记为“待用户同意后执行”——需用户关闭运行中的旧实例、备份 `%LOCALAPPDATA%\com.julyx10.lap\libraries\default.db*` 后，用新构建 `Lap.exe` 做有限操作并只读检查日志（WAL 不再单调无界增长、维护线程出现 PASSIVE/TRUNCATE 记录、相同查询不重复、无崩溃）。不得据此宣称真实图库已验证修复。
- **Task 3 bump 收敛范围**：审计后未删除任何 `bump_catalog_revision` 调用点（现有调用点均影响查询结果；缩略图/嵌入/情景/人脸写入原本就不 bump），因此没有“移除调用点”对应的回归断言。
- **取消为协作式**：未使用 `sqlite3_interrupt`；已开始执行的重聚合 SQL 在取消后仍会跑完当前语句，但返回值被丢弃为 `None`，不会泄露部分结果；行循环类查询（分页列表、file ids）在下一行即停止。
- **缩略图批写队列为进程内队列**：进程崩溃时未 flush 的元数据条目会丢失（像素已写入分片存储，后续访问可重新生成条目）；非 FK 错误回滚后条目恢复重试。
- **缩略图队列测试保留旧同步路径**：`AThumb::insert()` 标为 `#[cfg(test)]` 供旧测试/夹具使用，生产路径全部走 `store_thumb_pixels` + 队列 + `flush_pending_thumb_upserts`。
- **前端事件合并的测试适配**：`offlineCatalog.test.mjs` 中“album selection refresh is not duplicated by the accessibility event”改为注入 `scheduleContentEventRefresh`（与原 `updateContent` 语义一致：同一事件仍只触发一次刷新），因为事件处理器现在统一经 `CoalescedUpdater` 调度。
