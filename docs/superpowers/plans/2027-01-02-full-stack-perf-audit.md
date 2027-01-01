# 全栈深度性能审计与优化落地（0.0.13）

本轮按代码层、架构层、算法层、运行层逐项核查全部核心路径，目标是启动、分页打开、扫描、人脸、聚类五大速度指标。所有结论均基于当前源码、真实遥测日志与本机实测，不把“源码存在”当成“入口可达”，也不把合成基准当成真实大库验收。

## 一、审计范围与证据来源

| 层次 | 覆盖模块 | 证据来源 |
| --- | --- | --- |
| 启动/页面切换 | `lib.rs`、`t_startup.rs`、`t_sqlite.rs::create_db`、`App.vue`、`libraryStore.js`、`Home.vue` | `lap.log` 真实 `[startup]` 阶段：`setup-started 2643ms → database-ready 3348ms → window-shown 3477ms → first-content-ready 4958ms → ai-ready 7651ms` |
| 分页/浏览 | `t_sqlite_query.rs`、`t_sqlite/file.rs`、`t_sqlite_paging.rs`、`RevisionCache`、`Content.vue` | `.verify/bench-100k-synthetic.py`、`explain-snapshot.py`、EXPLAIN 4 项不变量 |
| 图片库扫描 | `t_utils.rs::index_album_worker / sync_folder_direct_files`、`t_scan_resume.rs`、`t_scan_timing.rs` | `scan-timing.log`：`[catalog-unified]`、`[catalog-legacy-write]`、`[thumbs]`；真实 `lap.log` 回补队列告警 |
| 缩略图/解码 | `t_thumb_queue.rs`、`t_thumb_store.rs`、`t_sqlite/thumb.rs`、`t_image.rs` | 真实 `default.db` 副本：111,063 `afiles` / 25,272 `athumbs` / 82,309 积压 `thumb_backfill_queue` |
| 人脸检测/识别 | `t_face.rs`（自适应 worker/GPU/TTA/质量重精炼） | 源码实测注释：`0.8×cores` 单 intra-op 线程，8 workers 2.7× |
| 人脸聚类 | `t_cluster.rs`（HNSW / 精确 KNN / 密度微簇 / 阈值校准） | `EXACT_KNN_MAX_FACES=4096`，以上走 HNSW |
| 情景扫描聚类 | `t_scenario.rs`（190 标签、零样本打分、k-means、共识命名） | 多线程分块打分 + 缓存文本向量 |

## 二、逐层瓶颈识别与落地措施

### 1. 启动与页面切换（代码层 + 运行层）

| 问题 | 证据 | 已落地 |
| --- | --- | --- |
| `lib.rs` setup 中 `create_db` 在未干净退出时同步执行 `quick_check` | 真实启动 `database-started 2643ms → database-ready 3348ms`（705ms） | 保留安全网；WAL 维护、目录 slimming、AI 加载、计算后端探测全部在 `finish_startup` 后后台运行，不阻塞首屏 |
| `libraryStore.init()` 两次独立 IPC 串行等待 | `getAppConfig()` → `getCurrentLibraryState()` | 改 `Promise.all` 并行，减少首屏 IPC 往返 |
| `restore_album_scopes` 每相册 `canonicalize` 在同步 setup | `lib.rs:775` | 保持正确授权顺序，避免首屏图片 403；单次 IO 量随相册数线性，已标记为后续可评估项 |

### 2. 分页打开速度（架构层 + 代码层）

| 问题 | 证据 | 已落地 |
| --- | --- | --- |
| 深 OFFSET 全表扫描与 JOIN 开销 | 10 万合成库 `page` p95 曾达 3,163ms | 生产路径 `defer_page_join` 先取主键页再回填、`FILE_IDS_CACHE` 按 revision 缓存有序 ID、`RevisionCache` 命中提升 LRU |
| 时间线日期桶聚合缺覆盖索引 | 10 万合成库 `overview` p95 曾达 1,233ms | **Migration 47** `idx_afiles_timeline_cover(taken_date, created_at, modified_at, folder_id, file_type, id)`；实测 `page p95 747ms / count_sum p95 744ms / overview p95 777ms`（此前 3,163ms / 1,748ms / 1,233ms），EXPLAIN 4 项不变量 0 违规 |
| 可见性派生表被展平为相关子查询 | `visibility_folder_subquery()` 尾部 `LIMIT -1` 承重 | `explain-snapshot.py` 锁定 `MATERIALIZE vf` / `CO-ROUTINE vf` 不变量 |

### 3. 图片库扫描（架构层 + 运行层，本轮核心修复）

| 问题 | 证据 | 已落地 |
| --- | --- | --- |
| 添加图片库走遗留逐文件管线 | 1,200 张 JPEG A/B：99,189ms vs 22,332ms | 统一 `index_album_worker → sync_folder_direct_files`，单次流式 walk + 250 行批量事务 + 每批一次 revision bump；`audit12` 校验入口可达性 |
| 普通 JPEG 每次重扫强制全量 `AFile::add_to_db` | 真实日志 `[catalog-legacy-write] files=5,521 catalog_per_file=11,580us`；根因 `unchanged_existing` 无条件排除 `motion_photo_offset IS NULL` 的 JPEG | 将 motion-photo 探针移到 `explicit_refresh` 分支，普通重扫零 EXIF/零 legacy 写入 |
| 回补队列 SQLITE_BUSY_SNAPSHOT livelock | 真实库 `thumb_backfill_queue=82,309`；`lap.log` 900+ 次 `failed to read backfill queue: database is locked` | `ThumbBackfill::insert_batch/take_batch` 改 `BEGIN IMMEDIATE`；400ms 失败冷却；失败恢复已取出行；批量 chunk DELETE（400/批）替代逐行 DELETE |
| 进度显示始终「X / X」 | 用户反馈；动态 `total` 随 `discovered` 同步增长 | 后台 `lap-scan-total` 线程复用带缓存的 `count_folder_files_cancellable` 给准确总数，主遍历不阻塞；状态栏与进度条显示「已入库数 / 总数」 |
| 断点侧车写放大、预计数全树二次 IO、Windows inode 句柄 | 此前每 64 文件重写侧车、每文件 `CreateFileW` | 每目录一次侧车、单次 WalkDir 发现子目录、惰性 inode 探测 |
| 缩略图吞吐长尾 | `[thumbs]` 从 331/s 退化到 44/s、avg_thumb 133ms | `BEGIN IMMEDIATE` 修复 + 重/轻分档限流（heavy ≤2，不阻塞轻 JPEG）+ WAL 暂停持有任务 park + 分片淘汰索引 + 滑窗速率与 decode/avg_color/shard_put/upsert_queue 阶段分解 + `audit12` 吞吐阈值门禁 |

### 4. 人脸检测与识别（算法层 + 运行层）

现状已具备：`face_worker_count()` 按 `0.8×cores` 与可用内存自适应（8 workers 实测 2.7×）、每 worker 单 intra-op 线程、GPU 自动探测与运行时失败回退 CPU、质量信号驱动的小脸高分重精炼、有界 producer 队列（64）。本轮未发现可安全替代的更快路径；保留真实运行画像作为后续验收依据。

### 5. 人脸聚类与情景聚类（算法层）

| 问题 | 证据 | 已落地 |
| --- | --- | --- |
| 聚类与情景打分内积为标量顺序乘加链 | `t_cluster.rs::cosine_similarity`、`t_scenario.rs::dot` 均为 `iter().zip().map().sum()`，512–1152 维 × 190 标签 × N 张图为热点 | 改 4 路展开累加器（独立 `acc0..acc3`），消除顺序依赖链以便 LLVM 生成 SIMD FMA；补齐长度 0/1/3/4/7/512/1152 的等价性单测 |
| 大规模人脸候选对 O(n²) | >4096 张人脸时精确 KNN 不可扩展 | 已有 HNSW 近似候选 + 时间邻近先验 + 密度微簇 + 阈值校准，本轮校验路径可达 |
| 情景 190 标签文本编码重复计算 | `cached_text_vector` | 已有缓存；本轮确认并保留 |

### 6. 资源调度、缓存与 I/O（运行层）

- SQLite：前台读 500ms busy、`prepare_cached`、`WAL` 软/硬阈值与退避、只读 `journal_mode` 探测、自动维护线程 PASSIVE/TRUNCATE checkpoint。
- 缩略图：`t_thumb_store.rs` 32 分片、`(tier DESC, last_used ASC)` 淘汰索引、上限可配；`THUMB_UPSERT_FLUSH_LOCK` 串行 drain + 64 行批量 UPSERT。
- 并发：`t_embed_queue.rs` 独立预算 `embedding_budget()`（缩略图积压或前台查询 1 worker，WAL 硬暂停 0，空闲 2），与缩略图 worker 解耦。
- 诊断：`get_perf_snapshot` 暴露 `thumbHeavyInFlight`、`walPausedDeferrals`、`backgroundWritesPaused`、`embeddingBudget`、`checkpointBusyEvents`、`startupStages`。

## 三、验收门禁

- Rust：`cargo clippy --all-targets -- -D warnings` 0；`cargo test -- --test-threads=1` 全绿（含新增展开点积、Migration 47、回补队列 BUSY_SNAPSHOT 回归测试）。
- 前端：`pnpm typecheck:vue` 0、`pnpm test:all` 全绿、`pnpm build` OK。
- 审计：`audit9-contracts` / `audit9-handlers` / `audit10-lockgraph` / `audit11-component-graph` / `audit12-pipeline-reachability`（含 `no_blocking_precount` + 滑窗吞吐阈值）/ `explain-snapshot` / `bench-100k-synthetic` 全绿。
- 真实库副本校验：`.verify/real-lib-backup-*` 备份 `default.db` / `-wal` / `-shm`，副本 `PRAGMA integrity_check=ok`、`user_version=46`（启动自动应用 Migration 47）；未改写用户真实图库。
- 受保护文件零 diff；README UTF-16LE BOM 42,502 字节；版本固定 0.0.13。

## 四、未做的依赖级改动与真实验收边界

1. libvips shrink-on-load 需改 `Cargo.toml`/`Cargo.lock`，受本版本受保护文件约束；已用已有 FFmpeg sidecar 对 >8MP 非 JPEG 实现缩放解码替代。
2. 真实大库吞吐达标（win_rate ≥100/s、win_thumb ≤40ms）与 `WAL` 不持续 ≥512MB 需在用户真实图库下一次完整导入中按新 `[thumbs]` 阶段分解复跑验收；在此之前不声称已达标。
3. 真实图库写入性验证需用户明确同意后单独执行；本轮仅在备份副本上做只读完整性校验。
