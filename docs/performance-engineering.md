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
