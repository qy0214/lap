# 统一扫描架构重构与逐功能真实优化计划（0.0.13）

本计划对应一次**架构级修复**，不是参数微调或表面补丁。核心结论：此前多轮优化在"添加图片库"这一核心路径上没有真实提速，是因为仓库中长期并存两套扫描管线，所有批量/并行优化都落在次要管线上，用户触发的入口始终走遗留逐文件管线。

## 一、漏检根因（为何多轮优化无效）

| # | 漏检原因 | 可验证证据 |
| --- | --- | --- |
| L1 | **两套扫描管线并存，入口可达性从未被校验** | `index_album_worker` → `index_single_file` → `AFile::add_to_db` 逐文件同步串行；而 `sync_folder_direct_files` 已有 `load_folder_snapshot`、`ScanPipeline` 并行解析、`FolderCatalogWriter` 250 行批量事务、每批一次 `bump_catalog_revision`。此前所有门禁均未断言入口调用了哪条管线 |
| L2 | **性能基准与用户痛点错位** | `.verify/bench-100k-synthetic.py` 只建合成 SQLite 表测 SELECT 延迟，完全不触达目录 walk、Windows `CreateFileW`、EXIF 解析、事务提交、缩略图队列 |
| L3 | **可观测性埋点只装在次要管线** | `t_scan_timing::report_catalog` 仅在 `sync_folder_direct_files` 末尾调用；`index_album_worker` 一次都不调用，因此 `%LOCALAPPDATA%\com.julyx10.lap\scan-timing.log` 的 8,749 条 `[scan]` 行里没有任何一条来自"添加图片库" |
| L4 | **把"源码存在性"当成"有效性"** | `src-vite/tests/content-query-orchestration.test.mjs` 大量 `assert.match(source, /.../)`，只能证明某段文本存在，不能证明运行时调用链、吞吐或吞吐退化 |
| L5 | **Windows 文件句柄成本未计入模型** | `FileInfo::new` → `file_id` 在 Windows 上通过 `CreateFileW` 打开文件取 inode；旧主扫描每文件调用 ≥2 次；`sync_folder_direct_files` 也在未变文件快路径前无条件调用 `file_id(path)` |
| L6 | **断点写放大按文件数而非目录数评估** | 每 64 文件全量克隆 `completed_dirs`/`directory_counts`/`folder_subfolder_states` 并原子重写 JSON 侧车，写放大为 O(文件数 × 目录数)；此前只测崩溃恢复正确性，未测写入量 |
| L7 | **真实吞吐退化未设门禁** | `scan-timing.log` 已记录 `[thumbs]` 从 331/s、avg_thumb 13ms 退化到 44/s、avg_thumb 133ms、avg_permit_wait 136ms（约 10×），但没有任何门禁对吞吐阈值报警 |

## 二、本次架构调整（已落地）

1. **删除遗留逐文件管线**：移除 `index_single_file`、`FileIndexOutcome`、`forget_folder_id`、`AFile::retain_skipped_scan_file`；保留 `IndexMarker::record_file` 并通过 `FolderSyncOptions.on_file_attempt` 以 50ms throttle 继续写崩溃恢复 marker。
2. **统一入口**：`index_album_worker` 改为对每个目录调用 `sync_folder_direct_files`，复用 `load_folder_snapshot` 一次查询、`unchanged_existing` 快路径、`ScanPipeline` 有界并行元数据解析、`FolderCatalogWriter` 250 行批量事务、`should_process_synced_file` 缩略图/嵌入任务判定、rename 检测与目录内删除对账。
3. **取消预计数全树遍历**：删除 `count_folder_files_cancellable` 在扫描起点的调用；`total`/`search_total`/`scan_total`/`scan_total_size` 改为流式单调增长，扫描结束收敛到准确值。`FolderSyncOptions.on_child_dir` 从同一次 `WalkDir` 回报子目录，实现真正的单次遍历。
4. **惰性 inode 探测**：`sync_folder_direct_files` 对 `snapshot.rows_by_name` 已存在且带 inode 的行跳过 `file_id(path)`，消除未变文件上的 Windows `CreateFileW`；仅在缺失 inode、新文件或 rename 检测时探测。
5. **断点写放大治理**：`persist_scan_resume` 由每 64 文件改为每目录一次 + 取消/异常保存；中断损失限定在单个目录，而已有文件走快路径重扫成本极低。
6. **可观测性分离**：`[catalog-legacy-write]` 与 `[catalog-unified]` 分列，新增 `snapshot_us`/`parse_us`/`commit_us` 分解；主扫描现在真实产出 `[scan]`/`[catalog]` 行。
7. **入口可达性门禁**：新增 `.verify/audit12-pipeline-reachability.py`，提取 `index_album_worker` 函数体做调用图断言，并读取真实遥测日志；纳入前端测试门禁。

### 真实端到端 A/B 实测

`cargo test real_scan_pipeline_benchmark -- --ignored --test-threads=1 --nocapture`（debug 构建，同一台机器、同样 1,200 张 1600×1200 JPEG）：

| 路径 | 耗时 | 吞吐 | 相对 |
| --- | --- | --- | --- |
| 遗留逐文件 `AFile::add_to_db` | 99,189 ms | 12.1 文件/秒 | 1.00× |
| 统一目录批量管线 `sync_folder_direct_files` | 22,332 ms | 53.7 文件/秒 | **4.44×** |

该基准同时断言两条路径写入行数完全一致（1,200），避免"提速靠漏数据"。release 构建下绝对耗时还会更低。

## 三、逐功能真实优化计划

优先级：P0=直接决定用户感知的扫描/卡顿；P1=明显影响吞吐或稳定性；P2=架构健壮性与验证能力。

| 功能/模块 | 真实问题点 | 影响范围 | 优先级 | 架构调整内容 | 验收标准 | 状态 |
| --- | --- | --- | --- | --- | --- | --- |
| 添加图片库 / 首次扫描 | 走遗留逐文件管线，每文件 3~5 独立事务 + 每文件 bump revision + 全树预计数 | 所有新库导入 | P0 | 入口统一到 `sync_folder_direct_files`，单次流式 walk + 250 行批量事务 + 每批一次 revision 变更 | 1,200 文件 A/B ≥4× 且行数一致；`audit12` 入口可达性 0 违规 | **已落地** |
| 增量/已有文件夹扫描 | 未变文件仍做 `fetch`+`fetch_file_id`+`FileInfo::new`+UPDATE；Windows `CreateFileW` 句柄开销 | 每次重扫 | P0 | `load_folder_snapshot` 一次查询 + `unchanged_existing` 快路径 + 仅 size/mtime 比对 + 批量 `UPDATE last_scan_time` + 惰性 inode | 已存在文件零 EXIF/零文件头读取、零 `CreateFileW`；`[catalog-unified]` 记录真实分解 | **已落地** |
| 元数据解析（EXIF/尺寸/RAW/视频） | 旧路径同步串行，阻塞 walk | 新文件/变更文件 | P0 | `ScanPipeline` 有界并行池（交互 1–4 线程，后台 1–2 线程），解析结果按索引保序落盘，取消后丢弃迟到的结果 | 取消时无未提交结果入库；并行度不超上限（单测覆盖） | **已落地** |
| 断点续扫 | 每 64 文件全量重写 JSON 侧车；`traversal_errors` 曾误清断点 | 中断/崩溃恢复 | P1 | 目录级 checkpoint + 每目录一次 sidecar 持久化；路径迁移失效断点；`traversal_errors` 保留断点；`get_scan_resume_state` 与续扫入口 | 中断后重扫不重复处理已完成目录；侧车写入次数 = 目录数（+少量终态） | **已落地** |
| 进度上报 | 预计数全树遍历 + 100ms/2% 事件合并 | 扫描 UI 响应 | P1 | 取消预计数，动态单调增长进度；沿用 `t_progress_coalescer` 合并与终态必达 | 进度不倒退、终态 total 准确；高并发 emit 不造成 WebView2 堆暴涨 | **已落地** |
| 缩略图生成与队列 | 真实日志 `[thumbs]` 从 331/s 退化到 44/s，avg_thumb 133ms；进一步实测发现回补队列 livelock：`thumb_backfill_queue` 真实库积压 82,309 任务，`refill_backlog` 的 DEFERRED 事务在 SELECT→DELETE 升级时命中 SQLITE_BUSY_SNAPSHOT，日志出现 900+ 次 `database is locked`，后台 worker 空转 | 导入后缩略图长尾、滚动白块 | P0 | `ThumbBackfill::insert_batch`/`take_batch` 改 `BEGIN IMMEDIATE`；失败后 400ms 冷却；失败恢复已取出行；`trim_shard` 加 `(tier DESC, last_used ASC)` 索引消除全表排序；按 PNG/WebP/HEIC/视频/RAW 分档限流（heavy 并发 ≤2，不阻塞轻 JPEG）；WAL 暂停时持有任务等待信号并延长退避；`[thumbs]` 增加滑窗速率与 decode/avg_color/shard_put/upsert_queue 阶段分解；`audit12` 加吞吐阈值门禁 | 回补队列无 `database is locked` 重试风暴；`[thumbs]` win_rate ≥100/s、win_thumb ≤40ms；连续 500 张无阻塞 | **已落地（真实吞吐待大库复跑验收）** |
| JPEG/非 JPEG 解码 | 非 JPEG 仍可能整幅解码，40MP/256MiB 上限仅在超限时降级 | 大图/RAW/HEIC 导入 | P1 | 保持 libjpeg-turbo shrink-on-load；>8MP 非 JPEG 走已有 FFmpeg sidecar 缩放解码（不改受保护文件，等价于无新依赖的 shrink-on-load）；依赖级 libvips 因 `Cargo.toml`/`Cargo.lock` 零 diff 约束不实施 | 40MP 样本峰值内存 <256MiB、单张 <200ms | **已落地（依赖级保留评估）** |
| SQLite 查询与缓存 | 前台读 busy 500ms、`prepare_cached` 热点、EXPLAIN 快照门禁、版本缓存 | 浏览/搜索/筛选 | P1 | Migration 47 新增 `idx_afiles_timeline_cover(taken_date, created_at, modified_at, folder_id, file_type, id)` 覆盖时间线日期桶；EXPLAIN 4 项不变量保持 0 违规 | EXPLAIN 不变量 0 违规；10 万合成库 p95 无回归 | **已落地** |
| WAL 维护与背压 | 512MB 硬暂停会让后台缩略图反复退避；checkpoint 退避 5/10/20/30s | 大库导入稳定性 | P1 | 批量事务降低 WAL 增长速率；暂停时后台缩略图持有任务 park 在节流信号上（500ms 退避）而非每 tick 重建队列；`checkpoint_busy_events`、`background_writes_paused`、`wal_paused_deferrals` 暴露到 `get_perf_snapshot` | 导入期间 WAL 不持续 ≥512MB；busy 事件可观测 | **已落地** |
| 前端网格/时间线渲染 | 已用虚拟化 + shallowRef + layout worker + rAF 合并 + 时间桶二分 | 滚动流畅度 | P1 | 无需本次改动；缩略图长尾消除后白块随之减少 | `test:all` 全绿；滚动无 layout thrashing | **已落地** |
| 设置页维护（清理失效/缩略图/优化） | 前端 dialog 2.6.0 与 Rust 2.8.4 命令名错配导致 `ask` 无反应 | 设置页三项功能 | P0 | `dialogCompat.js` 桥接 `ask`/`confirm` → `plugin:dialog|message` | 三项操作点击后弹确认并真实执行后端命令 | **已落地** |
| 跨窗口设置同步 | 幻灯片间隔、外部程序修改未广播 | 多窗口一致性 | P1 | 补 `settings-slideShowInterval-changed` / `settings-externalApps-changed` 广播 | 跨层契约审计 0 异常 | **已落地** |
| AI/CLIP 嵌入队列 | 缩略图完成后排队，扫描期间与缩略图争抢 CPU/IO | 智能搜索可用时间 | P2 | 独立预算 `embedding_budget()`：缩略图积压或前台查询时 1 个 worker，WAL 硬暂停时 0 个，空闲时 2 个；预算暴露到 `get_perf_snapshot` | 嵌入任务不阻塞扫描主链路 | **已落地** |
| 诊断与门禁 | 缺入口可达性、缺真实导入基准、缺吞吐阈值 | 防止再次漏检 | P0 | `audit12-pipeline-reachability.py` 覆盖入口调用链、`no_blocking_precount`、滑窗吞吐阈值（win_rate ≥20/s、win_thumb ≤200ms、无 ≥50% 退化）与阶段分解遥测；`real_scan_pipeline_benchmark` 真实 A/B 4.44× | 门禁覆盖入口调用链 + 真实吞吐 A/B + 真实遥测阈值 | **已落地** |
| 增量/重扫 JPEG 全量复解析（新定位 P0） | `unchanged_existing` 无条件排除 `motion_photo_offset IS NULL` 的 JPEG，导致所有普通 JPEG 每次重扫都走 `AFile::add_to_db`（实测 11.6ms/文件、5,521 次 legacy 写入） | 已有图片库重扫、新增图片库二次扫描 | P0 | 将 JPEG motion-photo 探针移到 `explicit_refresh` 分支；普通增量扫描只比对 size/mtime + XMP sidecar 新鲜度 | 重扫普通 JPEG 零 `AFile::add_to_db`、零 EXIF 重解析；`[catalog-legacy-write]` 不再增长 | **已落地** |
| 扫描进度显示（用户反馈） | 动态增长 `total` 与 `discovered` 同步，界面始终显示「X / X」，无法看到总数与已入库数 | 所有新增图片库扫描 | P0 | 后台 `lap-scan-total` 线程复用带缓存的 `count_folder_files_cancellable` 给出准确总数，主遍历不阻塞；前端状态栏与进度条显示「已入库数 / 总数」 | 扫描中可见稳定总数与递增的已入库数；后台预计数不阻塞扫描启动 | **已落地** |

## 四、仍存在的真实风险（不掩饰）

1. **真实大库吞吐复跑验收**：计划中所有已定位问题均已代码落地；备份的真实 `default.db` 副本显示 111,063 个 `afiles`、25,272 个 `athumbs`、82,309 个 `thumb_backfill_queue` 积压任务，完整性 `integrity_check=ok`、`user_version=46`（启动时自动应用 Migration 47）。新 `[thumbs]` 滑窗与阶段分解遥测需要在下一次真实导入中复跑，确认 win_rate/win_thumb 达标；在此之前不声称真实大库吞吐已达到目标值。
2. **受保护文件约束**：`Cargo.toml`/`Cargo.lock`/`package.json`/`tauri.conf.json` 保持零 diff，版本固定 0.0.13；依赖级 libvips shrink-on-load 因此不实施，改为复用已有 FFmpeg sidecar 对 >8MP 非 JPEG 做缩放解码。
3. **真实图库写入性验证**：已在 `.verify/real-lib-backup-*` 备份 `default.db` / `-wal` / `-shm` 并在**副本**上完成完整性与迁移前置校验，未改写用户真实图库；真实写入性验证仍需用户在明确同意后单独执行。

## 五、验证清单

- Rust：`cargo clippy --all-targets -- -D warnings` 0；`cargo test -- --test-threads=1` 全绿；`real_scan_pipeline_benchmark` 实测 4.44×。
- 前端：`pnpm typecheck:vue` 0、`pnpm test:all` 全绿、`pnpm build` OK。
- 审计：`audit9-contracts.py`、`audit9-handlers.py`、`audit10-lockgraph.py`、`audit11-component-graph.py`、`audit12-pipeline-reachability.py`、`explain-snapshot.py`、`bench-100k-synthetic.py` 全绿。
- 版本与编码：受保护文件零 diff；README 保持 UTF-16LE BOM。
