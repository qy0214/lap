# LAP 性能优化计划（GitHub 同类项目实践对照版）

> 版本基线：0.0.13（不迭代版本）  
> 调研日期：2027-01-01  
> 代码基线：`C:/Users/Admin/Desktop/lap-dev`，`82da80cd` + 扫描断点续扫修复工作区改动  
> 调研范围：github.com 上 Immich、PhotoPrism、libvips、sharp、Tauri、Vue 3、SQLite/WAL 相关 issue / PR / 性能文档

---

## 0. 先校准现状：哪些已被同类方案覆盖，避免重复改造

本计划刻意先列出 LAP 当前已经具备、与同类项目最佳实践对齐的能力，后续改造只针对**真实缺口**。

| 能力 | 同类项目做法 | LAP 现状与代码位置 | 结论 |
| --- | --- | --- | --- |
| JPEG shrink-on-load | libvips `vips_thumbnail()` + libjpeg-turbo 1/8·1/4·1/2 预缩；PhotoPrism #5988 计划项 | `src-tauri/src/t_image.rs:727` `decode_scaled_jpeg_image()` → `src-tauri/src/t_jpeg.rs:30` `decode_rgb8_scaled()`，已走 libjpeg-turbo 缩放解码 | **已覆盖 JPEG**；缺口在非 JPEG 与 2x headroom（见 OPT-G2） |
| WAL 后台维护与背压 | SQLite 官方 WAL 文档：独立线程 checkpoint 避免前台 fsync；memweft 协作退避 | `src-tauri/src/t_sqlite/maintenance.rs` `plan_checkpoint()`，软 32MB PASSIVE / 硬 256MB 空闲 TRUNCATE；`t_sqlite.rs:3095` `busy_timeout=5s`、`cache_size=-32768`、`mmap_size=256MB`、只读 `PRAGMA journal_mode` 探测、空闲 `PRAGMA optimize` | **框架已覆盖**；缺热 SQL `prepare_cached` 与前台短 busy（OPT-G3） |
| 版本键查询缓存 | Immich 查询重写 + 索引优化 | `t_sqlite/query_cache.rs` `RevisionCache<T>`，6 类缓存 + `query_params_cache_key` | 已覆盖 |
| 前台查询取消 | Tauri 性能清单：丢弃 Promise 不等于停止后端工作 | `t_cmds.rs` `QueryCancelRegistration` Drop guard + `*_cancellable` + 前端 `ContentQueryCoordinator` | 已覆盖 |
| 缩略图尺寸档位与不可变缓存 | PhotoPrism 按显示尺寸分档 + `Cache-Control` | `t_protocol.rs:87` `THUMB_SIZE_TIERS` + `normalize_thumb_size()` + `Cache-Control: max-age=31536000, immutable` + `prefetch=1` 后台节流 + `catch_unwind` | 已覆盖 |
| 大列表虚拟化 / 浅响应 | Vue 3 官方 Performance：virtualize + `shallowRef` | `GridView.vue` + `layout.worker.ts`（8 份几何缓存、卸载 terminate）+ `virtualSlots.js` 稀疏槽位 + `fileList/groupedRows` `shallowRef` + `contentQueryKeys.js` 显式指纹 | 已覆盖主体；缺 ResizeObserver 合并（OPT-G6） |
| 扫描断点续扫 | PhotoPrism interrupted face migration / 断点续扫 | `t_scan_resume.rs` 文件级侧车 + `AlbumScanCheckpoint` + `get_scan_resume_state` + `AlbumList.vue` 续扫入口 | 已覆盖 |
| 平均色占位 | Immich thumbhash / 低分辨率占位 | `AThumb.avg_color` + Migration 46 + `get_thumbnail_avg_colors()` + `Thumbnail.vue` `placeholderBackground` | 已覆盖 |

---

## 1. 感官性卡顿 / 假死根因与高优先级风险点

按「用户能感知到的症状 → 直接成因 → 代码锚点」归纳，避免泛泛而谈：

| 症状 | 直接成因 | 代码锚点 | 优先级 |
| --- | --- | --- | --- |
| 扫描/同步大量图片时界面逐渐变卡、内存持续上涨、关闭窗口也回不来 | 高频 `emit` 携带不同 payload，WebView2 把每条 `eval` 脚本常驻 JS heap；同时无窗口隐藏抑制 | `t_utils.rs:4652` `folder-scan-progress`、`t_utils.rs:4776` `folder-scan-progress`、`t_utils.rs:4652` 相邻 `report_progress` 闭包（无节流）；`t_utils.rs:5870` `index_progress` 已有 `maybe_emit` | **P0** |
| 首次打开非 JPEG 大图（HEIC/WebP/PNG/RAW）或滚动触发大图缩略图生成时假死、内存尖峰 | 非 JPEG 走 `ImageReader::decode()` 全量解码到内存再缩放；JPEG 预缩直接到目标尺寸而非 2x headroom，块缩放锯齿与重复解码并存 | `t_image.rs` `decode_scaled_jpeg_image()` 仅 `is_jpeg_path` 命中；`t_image.rs:652` `resize_rgb_image_to_jpeg()`；`t_jpeg.rs:30` | **P0** |
| 大图库切页/筛选偶发 1–5 秒无响应 | SQLite 热 SQL 每次重新 `prepare`；前台连接 `busy_timeout=5s` 在 checkpoint 或扫描写事务冲突时静默等待 | `t_sqlite.rs:3095`；`prepare_cached` 仅在 `t_sqlite.rs:2715/2720/2739/2748/2814` 等 5 处；`t_sqlite/thumb.rs:1341` 等热查询用 `prepare` | **P0** |
| 首次扫描 10 万张图耗时过长、滚动时缩略图排队 | 仅 2 个缩略图 worker（Interactive/Background 各 1），后台 bucket_cap 过小（FolderSync 6 / ScanRefresh 4 / FacePrewarm 2），无按 CPU/内存预算自适应并发 | `t_thumb_queue.rs:361-387` `WorkerRole` / `spawn`，`t_thumb_queue.rs:44` `bucket_cap()`，`MAX_QUEUE=4096` | P1 |
| 窗口最小化/切后台仍持续占用 CPU 与 IPC 序列化 | 无窗口可见性门控，进度事件与刷新照常序列化 | `t_utils.rs` 10 处 emit、`t_cmds.rs` 7 处 emit、`t_face.rs` 9 处 emit | P1 |
| 窗口 resize / 侧栏展开时网格闪跳、掉帧 | `ResizeObserver` 回调内同步 `updateLayout()` + `await nextTick()` + `scrollToItem()`；`Content.vue`/`Image.vue`/`DedupPane.vue`/`Breadcrumb.vue`/`ImageNavigator.vue` 各持独立 observer | `GridView.vue:810` `refreshViewport`；`Content.vue:5059`；`Image.vue:1067`；`DedupPane.vue:1900` | P1 |
| 启动到可交互慢、风扇猛转 | 启动期模型/AI 初始化、目录探测与首屏查询未完全错峰 | `t_startup.rs:31` `mark()`、`t_startup.rs:64` `ensure_ai()`、`t_startup.rs:107` `finish_startup()` | P1 |
| 长期使用缩略图缓存膨胀、内存滞留 | 缩略图磁盘缓存无容量上限/LRU；解码器操作缓存可能持有已关闭图像的内存 | `t_thumb_store.rs`（SQLite thumbstore）、`t_sqlite/thumb.rs` | P2 |
| 单目录数万张图的扫描内存峰值高 | 目录枚举一次性收集子项、排序、分片不足 | `t_utils.rs` `index_album_worker` + `warn_large_source_directory()` | P2 |

---

## 2. 优化项详表（优先级 / 收益 / 范围 / 指标 / 依赖 / 回退）

### P0-1 `OPT-G1`：进度事件合并与 WebView2 脚本堆积治理

* **同类实践依据**
  * `tauri-apps/tauri#16446`：Windows WebView2 上以 5000/s 发射 200,000 条不同 payload 的事件，`emit_js` 内联脚本使 JS heap 从 25MB 涨到 177MB（GC 后仍 169MB），WebView private memory 350MB；改为每 webview 队列 + 无数据 notify script + `plugin:__TAURI_CHANNEL__|fetch` 批量拉取后，GC 后 JS heap 169MB → **1MB**，峰值 private memory 378MB → **244MB**，200,000 事件全量有序送达。
  * `tauri-apps/tauri#16786`：Windows WebView2 上 JSON ≤ 64KiB 走 `eval` 比 `fetch` 中位快 2.12ms，fetch 固定成本 2.2–2.6ms；说明减少调用次数优于盲目改传输方式。
* **影响范围**：扫描、单文件夹同步、索引、人脸/去重/相似度后台作业的所有进度反馈与跨窗口通知。
* **当前缺口**：`src-tauri/src/t_utils.rs:4652` 与 `:4776` 的 `folder-scan-progress` 每次回调直接 `emit`，无时间/数量节流；`report_progress` 闭包同样逐次 `emit`。`index_progress` 的 `ProgressTracker::maybe_emit()` 有 `flush_interval`，但终态与阶段切换仍可能密集触发。
* **具体措施**
  1. 新增 `src-tauri/src/t_progress_coalescer.rs`：按 `(event_name, scope_key)` 维护 `last_emit_at` + `last_payload_digest`，默认 100ms 或进度增量 ≥ 2% 才发，**终态 `running:false` / `phase` 变化强制发**；同一 scope 内可替换进度只保留最新值。
  2. 替换 `t_utils.rs` `report_progress`、`folder-scan-progress` 两处与 `ProgressTracker::maybe_emit()` 为统一 coalescer；`t_face.rs`/`t_dedup.rs`/`t_ai.rs` 的批量进度接入同一门控。
  3. 进度 payload 裁剪到 `{libraryId, albumId, path, current, total, running}`，禁止携带文件路径数组等大字段；如未来升级 Tauri 至包含 #16446 的版本，队列层自动兜底。
  4. 隐藏/最小化窗口时 coalescer 降频到 1s 并跳过非终态事件（与 OPT-G5 联动）。
* **预期收益**：10 万文件扫描的进度事件数量下降 90%+；WebView2 JS heap 峰值从随文件数线性增长变为常数级；扫描期间主线程 Long Tasks 明显减少。
* **验证指标**：10 万合成文件扫描期间 `emit` 总次数、WebView2 进程 private bytes 峰值（60s 采样）、前端 `PerformanceObserver` Long Tasks > 50ms 次数、进度 UI 终态一致性（无丢终态）。
* **依赖关系**：无；为 OPT-G5/G10 的前置。
* **回退方案**：`LAP_PROGRESS_THROTTLE_MS=0` 环境变量关闭合并，恢复逐次 emit；coalescer 独立于核心扫描状态，回滚仅涉及 emit 调用点。

### P0-2 `OPT-G2`：非 JPEG 大图解码内存上限与 2x headroom 预缩

* **同类实践依据**
  * libvips Developer Checklist：`6048×4032 JPEG` 用 `vips resize` 需 124MB / 0.23s，用 `vips thumbnail`（shrink-on-load）仅 68MB / 0.08s；扣除进程启动开销后约 **2.5x 低内存、4x 快**。
  * libvips HOWTO Image shrinking：libjpeg-turbo 的 1/8·1/4·1/2 是块均值缩放，会产生锯齿，应预缩到**目标尺寸约 2 倍**后再用高质量算法精缩；`access=sequential` 可避免整图临时缓冲。
  * `photoprism/photoprism#5988`：150MP 渐进 JPEG 在限制下可临时需要 >1GB；方案是先读 header 估算解码内存、限制为检测内存的一半、用外部转换器/小预览做筛查、禁用 libvips 操作cache。
  * `lovell/sharp` `docs/api-utility.md`：`cache(false)`、`concurrency(2)`、`UV_THREADPOOL_SIZE` 控制并行峰值，避免 N 图 × M 线程叠加。
* **影响范围**：缩略图生成全链路（交互滚动、文件夹同步、扫描刷新、AI 嵌入前置）。
* **当前缺口**：`t_image.rs:727` `decode_scaled_jpeg_image()` 仅在 `is_jpeg_path()` 为真时走 `t_jpeg::decode_rgb8_scaled()`；HEIC/WebP/PNG/TIFF/RAW 均走 `image::ImageReader::open().decode()` 全量解码后 `fast_image_resize` 缩放，无像素数/内存上限，也无并发解码预算。`t_jpeg.rs:30` 直接以 `thumbnail_size` 为目标选择 1/8·1/4·1/2，未留 2x headroom。
* **具体措施**
  1. **低风险（本轮首选）**：`decode_scaled_jpeg_image()` 目标改为 `thumbnail_size.saturating_mul(2)`，让 `fir::Resizer` 完成最后 2x 精缩；对 `compute_thumbnail_dimensions()` 的输出加像素上限断言（如单张解码像素 ≤ 40MP）。
  2. **低风险**：在 `t_image.rs` 解码入口读取 `imagesize` 头，按 `width × height × 4` 估算峰值内存；超过 256MB 时禁止进入交互 worker，强制转后台 worker 并串行执行，同时打 `lap_warn!` 日志。
  3. **中风险（可选 feature / 独立进程）**：引入 `libvips` `thumbnail` + `access=sequential` + `vips_concurrency_set(2)` + `vips_cache_set_max(0)`，仅接管非 JPEG 大图与 HEIC/WebP；限制同时进入 libvips 的作业数 ≤ 2，避免并行作业内存峰值叠加。若引入独立解码子进程，主进程崩溃域与内存释放更彻底（对应 PhotoPrism 的"外部转换器"策略）。
* **预期收益**：50MP 非 JPEG 缩略图生成峰值内存预计降 50%–75%，JPEG 缩略图锯齿明显改善；扫描含大图时不再触发系统内存抖动。
* **验证指标**：50MP/150MP 样本（JPEG 渐进、PNG、WebP、HEIC）单张解码峰值 RSS 与耗时；缩略图 SSIM（与旧路径对比）；交互 worker 等待 P95。
* **依赖关系**：阶段 1/2 无依赖；阶段 3 依赖构建链是否允许引入 libvips（Windows 预编译二进制与打包体积需评估），且需保持 `Cargo.toml` 版本约束不变（用户约束：不迭代版本、受保护文件零 diff，故阶段 3 仅作为独立评估项，**不在本版本强制引入**）。
* **回退方案**：`LAP_DECODE_LEGACY=1` 关闭 2x headroom 与内存阈值，恢复当前路径；libvips 路径如实现则编译期 feature 门控，默认关闭。

### P0-3 `OPT-G3`：SQLite 热 SQL 预编译复用、前台短 busy 与索引/计划门禁

* **同类实践依据**
  * `immich-app/immich#26337`：65 万资产、190 万人脸时人员 API 5.5–6s，补索引后 12s → 2s（首次 350ms）；强调 `EXPLAIN (ANALYZE, BUFFERS)` 验证。
  * `memweft` WAL 协调报告：此前回收期间写入 p99 达 78.78ms，加入同库维护执行权协调、繁忙退避与成功冷却后稳定；`PASSIVE` 优先，不完整时不叠加 `TRUNCATE`。
  * SQLite 官方 WAL 文档：`PRAGMA synchronous=NORMAL` 下 checkpoint 是唯一 I/O barrier；在独立线程/进程做 checkpoint 可避免前台查询卡在 `FlushFileBuffers()`；reader gap 不足会导致 WAL 无限增长。
* **影响范围**：所有前台查询、缩略图查询、扫描批量写、后台维护。
* **当前缺口**：`t_sqlite.rs:3095` 统一 `busy_timeout(5s)`，前台读在锁冲突时最长静默等待 5s；`prepare_cached` 仅少量使用，热路径 `t_sqlite/thumb.rs:1341`、`t_sqlite/thumb.rs:1022` 等仍每次 `prepare`；`visibility_folder_subquery()` 的 `LIMIT -1` 物化与 EXPLAIN 断言已在，但缺全量热查询计划快照门禁。
* **具体措施**
  1. **热 SQL 预编译**：`get_thumb_if_available`、`get_or_create_thumb`、`get_thumbnail_avg_colors`、可见性分页主查询、概览查询改用 `prepare_cached`（按 SQL 字符串缓存于连接级，注意 `rusqlite` 缓存上限与动态 SQL 组合爆炸，仅对固定模板启用）。
  2. **区分读写连接 busy_timeout**：前台读连接 `busy_timeout(500ms)` + 协作取消检查；后台写连接保持 `2s`；WAL checkpoint 连接维持 `250ms` 并加退避冷却（忙时 5s/10s/20s/30s，成功后冷却 30s），避免与扫描写事务互撞。
  3. **时间线覆盖索引（Migration 47，需用户确认迁移边界）**：针对 `get_query_overview` / `get_query_timeline` 的 `GROUP BY` 谓词补 `(folder_id, date_taken, id)` 与隐藏/收藏过滤相关索引，落 EXPLAIN 断言：无 `SCAN primary_file`、无外层 `CORRELATED SCALAR SUBQUERY`、`MATERIALIZE vf`。
  4. **计划快照门禁**：`.verify/explain-snapshot.py` 固化 20 条核心查询的 `EXPLAIN QUERY PLAN`，CI 对比基线，出现回归即失败。
* **预期收益**：滚动/切页 SQL 准备开销下降，锁冲突下前台最坏等待从 5s 降至 0.5s；10 万库概览查询 p95 降低 30%+。
* **验证指标**：10 万合成库核心查询 p50/p95/p99；`SQLITE_BUSY` 计数；WAL 文件大小曲线；EXPLAIN 计划快照 diff 为空。
* **依赖关系**：OPT-G1（降低并发写冲突）可先落地；Migration 47 需独立评估升级与回滚。
* **回退方案**：`busy_timeout` 与 `prepare_cached` 均由常量开关控制；Migration 47 如引入则配套降级脚本与 `PRAGMA optimize` 重跑。

### P1-4 `OPT-G4`：缩略图 worker 并发预算与优先级背压

* **同类实践依据**
  * `aviv926/immich Performance-FAQ.md`：低内存设备把 transcoding / ML / thumbnail 并发降到 1–2；2–3 个并发作业通常即可打满 CPU，过量并发反而被磁盘延迟拖垮；默认 `thumbnailGeneration.concurrency = 5`、`videoConversion.concurrency = 1`。
  * `photoprism/photoprism#210111`：索引 worker 默认限制为物理核心数的一半，避免超线程高负载。
  * `sharp`：`UV_THREADPOOL_SIZE=4`、`concurrency(2)` 控制总线程数 = 并行图数 × 每图线程数。
* **影响范围**：扫描吞吐、首次进入大目录的缩略图生成、滚动交互响应。
* **当前缺口**：`t_thumb_queue.rs:361-387` 仅 2 个 worker（Interactive/Background 各 1），`bucket_cap()` 给 FolderSync 6 / ScanRefresh 4 / FacePrewarm 2，`MAX_QUEUE=4096`；无基于物理核心与内存预算的解码并发上限，也无队列深度的可观测指标。
* **具体措施**
  1. 将 `WorkerRole::Background` 的解码并发从固定 1 提升为 1–2（按物理核心数/可用内存计算上限），**Interactive 始终保持独立且不被饥饿**；后台解码在内存紧张时退回 1。
  2. `bucket_cap()` 按队列等待时长动态收缩：交互请求进入时，后台 bucket_cap 临时减半，交互完成后恢复。
  3. 队列深度、延迟重试次数、丢失/失败计数接入 `t_progress_coalescer` 或诊断通道（OPT-G10）。
* **预期收益**：10 万张首次缩略图生成吞吐提升 40%–80%，同时交互滚动 P95 延迟不劣化。
* **验证指标**：首次生成 10 万张缩略图总耗时、队列深度 P95、滚动交互缩略图可见延迟 P95、进程峰值 RSS。
* **依赖关系**：OPT-G2（内存上限）必须先落地，否则提高解码并发会放大 OOM 风险。
* **回退方案**：`LAP_THUMB_WORKERS=2` 固定回退到 1+1。

### P1-5 `OPT-G5`：IPC 载荷瘦身与窗口可见性门控

* **同类实践依据**
  * `mikeholp87/Tasky/docs/PERFORMANCE.md`：隐藏窗口跳过 JSON 序列化后 CPU 从 1.29% → 0.11%，内存 217MB → 204MB；虚拟化表格使 DOM 节点与数据规模无关；Canvas 原地更新避免 DOM churn。
  * `tauri-apps/tauri#16786`：小 JSON 优先 `eval`（≤64KiB），大载荷走自定义协议/Channel；`convertFileSrc` 直读文件是媒体传输最快路径。
  * Tauri 官方 Process Model / 性能清单：请求-响应用有限命令，通知用小事件，有序流才用 Channel；Channel 不自带背压与取消，需应用层有界。
* **影响范围**：主窗口与详情/设置等子窗口的全部事件与命令响应。
* **当前缺口**：所有窗口无论可见性都接收全量进度事件；`t_cmds.rs` 7 处、`t_face.rs` 9 处 emit 无 receiver 范围控制；部分批量查询返回完整对象数组而非投影。
* **具体措施**
  1. 在 `AppHandle` 侧维护窗口可见性集合（`WindowEvent::Focused` / `Resized` / `CloseRequested` + 最小化检测），隐藏窗口仅接收终态事件，进度事件全量抑制。
  2. 对多窗口广播事件按 `scope` 过滤（如 `libraryId` / `albumId`），避免无关窗口序列化与反序列化。
  3. 大 payload 命令（>64KiB）优先分块或复用 `thumb://` 协议；新增列表投影仅返回网格所需字段（id/name/size/avgColor/thumbKey），与 `AFile` 序列化裁剪对齐。
* **预期收益**：窗口最小化 CPU 降至约 0.1%–0.3%；大列表单次 IPC 字节数下降 30%–60%。
* **验证指标**：窗口可见/最小化 60s `TotalProcessorTime` 与 private bytes；单次查询 IPC 字节数；事件跨窗口送达正确率。
* **依赖关系**：OPT-G1（coalescer 提供门控钩子）。
* **回退方案**：`LAP_VISIBILITY_GATE=0` 关闭门控。

### P1-6 `OPT-G6`：ResizeObserver 合并与布局重算抖动消除

* **同类实践依据**
  * Vue 3 官方 Performance：>200 行虚拟化，`shallowRef` 降低大不可变结构响应开销，避免组件实例过度抽象。
  * `KIMJINWOO4/vue-skills` Rendering Performance：稳定 `:key`，模板中不调用方法，把 expensive 状态写入放进 `requestAnimationFrame` / `scheduler.yield()` 分片，FLIP 移动动画是 O(n) 布局读取应限制规模。
  * `ludamomomo/vue3_virtualList_wry`：二分定位 + 16ms 节流 + `transform` 定位避免重排。
* **影响范围**：网格主视图、内容区、图片查看器、去重面板、面包屑、缩略图导航。
* **当前缺口**：`GridView.vue:810` `refreshViewport` 在 ResizeObserver 回调里同步 `updateLayout()`、`await nextTick()`、`scrollToItem()`；`Content.vue:5059`、`Image.vue:1067`、`DedupPane.vue:1900` 等多个 observer 各自触发更新，窗口 resize 时布局计算与滚动锚点校正可能互相放大。
* **具体措施**
  1. 所有 `ResizeObserver` 回调仅写入尺寸 ref 并标记 dirty，由单一 `requestAnimationFrame` 调度一次 `updateLayout()`；连续 resize 合并到同一帧。
  2. `scrollToItem` 锚点校正加 100ms 去抖，并保留现有 `getVisibleAnchorFileId()` 判定，避免无变化时滚动。
  3. 网格容器非可视分组启用 `content-visibility: auto` + `contain-intrinsic-size`，减少浏览器初始布局与绘制成本。
  4. `layout.worker.ts` 派发继续沿用 8 份几何缓存与卸载 `terminate()`；补充 worker 报错时的降级主线程计算路径（目前仅释放 key）。
* **预期收益**：窗口 resize / 侧栏切换期间 Long Tasks 数量显著下降，滚动掉帧率降低。
* **验证指标**：连续 20 次窗口 resize 期间的 `updateLayout` 调用次数、Long Tasks > 50ms 次数、DOM 节点数、滚动帧率。
* **依赖关系**：无。
* **回退方案**：`LAP_LAYOUT_RAF=0` 关闭 rAF 合并，恢复同步更新。

### P1-7 `OPT-G7`：启动关键路径拆分与延迟初始化

* **同类实践依据**
  * Tauri 性能清单：分离原生启动、前端加载、首个有效结果；移除重复初始化、延迟可选特性、拆分关键资产；splash screen 不会缩短真正就绪时间。
  * `immich Performance-FAQ.md`：初始备份期间 ML/转码/缩略图并发是 CPU/RAM 主要来源，除缩略图外可延迟到首屏后。
* **影响范围**：应用冷启动、热启动、首屏渲染。
* **当前缺口**：`t_startup.rs` 已有 `mark()` 打点与 `ensure_ai()` 单次初始化共享，但 AI/CLIP、外部程序探测、后台维护与预热任务与首屏查询的时序需进一步错峰。
* **具体措施**
  1. 启动关键路径仅保留：DB 打开与必要迁移、配置读取、首屏可见范围查询；将 `ensure_ai`、模型预热、人脸/相似度后台扫描、外部程序探测、WAL 维护线程启动延迟到 `startupReady` 之后（通过 `t_background_pacer` 调度）。
  2. `t_startup.rs` 的 `mark()` 打点输出冷/热启动各阶段耗时（`db_open` / `migration` / `first_query` / `ui_ready` / `ai_ready`），为 OPT-G10 提供基线。
  3. 前端非首屏视图（设置、人脸、去重、情景聚类）改 `defineAsyncComponent` 按需加载。
* **预期收益**：首屏可交互时间缩短 20%–50%（视模型加载占比），启动期 CPU/磁盘峰值下降。
* **验证指标**：冷/热启动到首屏可交互时间、各 `mark()` 阶段耗时、启动 10s 内 CPU/IO 峰值。
* **依赖关系**：OPT-G4（后台队列错峰）。
* **回退方案**：`LAP_EAGER_STARTUP=1` 恢复原同步初始化顺序。

### P2-8 `OPT-G8`：有界缩略图缓存与解码器内存释放

* **同类实践依据**
  * `photoprism/photoprism#457`：52GB 原图在默认设置下生成 42GB 缩略图，缓存体积接近原图；需可配置尺寸档位与缓存上限。
  * `photoprism/photoprism#5988`：libvips 操作缓存会在图像关闭后仍持有解码内存，需禁用；导入后尽快把空闲内存归还 OS。
  * `lovell/sharp`：`sharp.cache({ items: 200, files: 0 })` 或 `cache(false)` 控制操作缓存。
* **影响范围**：长期使用的磁盘占用与进程工作集。
* **当前缺口**：`t_thumb_store.rs` 与 `t_sqlite/thumb.rs` 以 SQLite 保存缩略图键与数据，未见容量上限与 LRU 淘汰；进程内无解码结果小 LRU。
* **具体措施**
  1. 缩略图磁盘缓存按 `thumb_size` 分档统计体积，超过阈值（如 2GB 或可配置）时按 `last_access` 淘汰大档位（≥1024），保留 160/256 档。
  2. 进程内仅对 160/256 档做有界 LRU（如 256 项 / 32MB），避免重复读盘；淘汰时主动释放 `Vec<u8>`。
  3. 若引入 libvips，显式关闭其操作缓存（`cache_set_max(0)`）。
* **预期收益**：长期使用磁盘缓存不再无界增长；滚动高频档位命中率提升。
* **验证指标**：缓存目录体积曲线、LRU 命中率、淘汰后重建耗时、进程工作集稳态。
* **依赖关系**：OPT-G2（内存预算）定义上限口径。
* **回退方案**：`LAP_THUMB_CACHE_LIMIT=0` 关闭淘汰。

### P2-9 `OPT-G9`：大目录扫描分批与 I/O 调度

* **同类实践依据**
  * PhotoPrism 大规模库实测：175 万 PNG 放在单平面目录时索引降至 0.5 张/秒，按年月分层（单目录 <1 万文件）可达 50 张/秒；建议单目录不超过 5 万文件、限制 indexing worker 数。
  * LAP 已有 `warn_large_source_directory()` 与文件级续侧车，可继续强化。
* **影响范围**：超大单文件夹的扫描、取消与续扫。
* **当前缺口**：`index_album_worker` 在预计数与目录枚举中仍可能一次性持有大量路径；`warn_large_source_directory()` 仅告警，无分批策略。
* **具体措施**
  1. `read_dir` 结果按 512/1024 项分批消费，避免一次性 `Vec<DirEntry>` 收集整目录；与 `t_scan_resume.rs` 的 `pending_dirs` / `dir_resume` 对齐，保证每批边界可续扫。
  2. 大目录扫描写入与缩略图生成之间加 yield 点，避免长时间独占磁盘与写锁（复用 `BackgroundPacer::yield_to_foreground()`）。
  3. 将目录规模告警阈值与建议分层提示接入设置页或日志，提示用户按年月组织原图。
* **预期收益**：单目录 5 万/20 万文件扫描内存峰值与取消延迟显著下降。
* **验证指标**：5 万/20 万文件合成目录的扫描峰值 RSS、取消到停止耗时、续扫恢复精度（零漏扫/零重复）。
* **依赖关系**：现有 `t_scan_resume.rs` 断点续扫（已完成）。
* **回退方案**：分批大小常量可配置，回滚为一次性枚举不影响续扫格式。

### P2-10 `OPT-G10`：运行时性能诊断与 10 万合成图库验收门禁

* **同类实践依据**
  * `mikeholp87/Tasky/docs/PERFORMANCE.md`：内置诊断页展示后端采样耗时、payload 大小、前端 ingest 与 tick-to-frame，并用 `cargo test --release measure_ -- --ignored --nocapture` 做可重复基准。
  * `memweft` WAL 报告：把协调等待、退避次数、剩余重试时间纳入状态输出，才能验证 p99 改善。
* **影响范围**：所有优化项的验收与后续回归防护。
* **当前缺口**：已有 Rust 串行测试、clippy `-D warnings`、前端 `test:all`、跨层契约审计、EXPLAIN 局部断言，但缺统一运行时指标与端到端合成库基准。
* **具体措施**
  1. 新增 `LAP_PERF=1` 诊断命令 `get_perf_snapshot()`：返回查询耗时 p50/p95、emit 计数、缩略图队列深度与重试数、WAL 字节数与 checkpoint 模式、缓存命中率、窗口可见性。
  2. 新增 `.verify/bench-100k-synthetic.py`：生成 10 万合成图片索引（不复制真实原图），测量冷启动、首屏查询、切页、滚动预取、扫描/续扫、进度事件数、WebView 内存与 Long Tasks，输出 JSON 报告并与基线对比。
  3. 将 EXPLAIN 快照（OPT-G3）、Long Tasks 阈值、emit 次数上限纳入 `.verify` 门禁链；保持 Rust 测试串行 `--test-threads=1`。
* **预期收益**：每项优化可量化验收、可自动检测回归，避免"感觉变快"式结论。
* **验证指标**：基准报告所有指标相对基线不劣化，且 P0 项达到目标阈值；门禁全绿。
* **依赖关系**：依赖 OPT-G1/G3/G4/G5 的计数器埋点。
* **回退方案**：诊断默认关闭，不影响普通运行；基准脚本为纯新增文件。

---

## 3. 实施顺序与依赖图

```
OPT-G1 (进度事件合并) ──┬──> OPT-G5 (可见性门控) ──┐
                        └──> OPT-G10 (诊断计数)  ◀──┤
OPT-G2 (解码内存/2x) ──> OPT-G4 (worker 并发) ──────┤
OPT-G3 (SQLite 热路径) ─> OPT-G10 (EXPLAIN 快照) ───┤
OPT-G6 (ResizeObserver) ────────────────────────────┤
OPT-G7 (启动错峰) ──> OPT-G4 ───────────────────────┤
OPT-G8 (缓存上限) ──> OPT-G2 ───────────────────────┤
OPT-G9 (大目录分批) ──> 现有 t_scan_resume ─────────┘
```

建议批次：

1. **批次 A（P0，低风险）**：OPT-G1、OPT-G2 阶段 1/2、OPT-G3 阶段 1/2 → 全量门禁 + 10 万合成库基准 → 可独立交付。
2. **批次 B（P1）**：OPT-G4、OPT-G5、OPT-G6、OPT-G7 → 全量门禁 + 窗口可见性/启动/resize 基准。
3. **批次 C（P2 + 评估项）**：OPT-G8、OPT-G9、OPT-G10；同时评估 OPT-G2 阶段 3（libvips）与 OPT-G3 阶段 3（Migration 47）是否纳入后续版本。

---

## 4. 全局约束与风险注意事项

1. **版本固定 0.0.13，不迭代版本**；`Cargo.toml` / `Cargo.lock` / `package.json` / `src-tauri/tauri.conf.json` 保持零 diff。因此涉及新增依赖（libvips）或新迁移（Migration 47）的方案仅列评估，**不在本版本默认执行**。
2. **构建与测试**：Rust 构建/测试先走 `.verify/vsenv.bat`；Rust 测试串行 `--test-threads=1`；严格 `cargo clippy --all-targets -- -D warnings`；前端 `pnpm typecheck:vue` + `pnpm test:all` + `pnpm build`；跨层契约 `.verify/audit9-contracts.py` 与 `.verify/audit9-handlers.py` 必须 0 异常。
3. **真实图库写入性验证**：不得在用户未明确同意且未备份 `default.db*` / WAL / needs-check 前执行；所有基准优先使用合成图库。
4. **并发风险**：提高缩略图 worker 并发前必须先完成 OPT-G2 的内存上限，否则可能放大 150MP 图像的 OOM；WAL checkpoint 退避不得绕过前台读连接，避免 `SQLITE_BUSY` 抖动。
5. **内存与语义权衡**：`PRAGMA synchronous=NORMAL` 下 checkpoint 是唯一 I/O barrier，独立线程 checkpoint 提升响应性的同时降低断电持久性语义；当前实现已采用该权衡，不应在无需求时改成 `FULL`。
6. **Tauri 版本边界**：#16446（事件队列）与 #16786（64KiB eval 阈值）属于上游 Tauri 改动；本版本在不改依赖锁文件的前提下，先用应用层 coalescer 达到同等效果，不强行升级 Tauri。
7. **进度终态一致性**：任何事件合并/抑制都必须保证 `running:false`、`phase` 切换与错误终态必达，否则 UI 会永久显示"扫描中"；该不变量需写成回归测试。
8. **回退一致性**：每个优化项均提供环境变量或常量开关，回退后不改变数据库 schema 与续扫侧车格式。

---

## 5. 参考来源（GitHub / 官方文档）

* `tauri-apps/tauri#16446` — perf(core): deliver events from a per-webview queue instead of one script per event（WebView2 JS heap 169MB → 1MB）
* `tauri-apps/tauri#16786` — perf(core): raise direct execute threshold on Android and Windows（Windows JSON 64KiB / Raw 16KiB）
* `immich-app/immich#26337` — perf: add indexes to improve People API response times（12s → 2s）
* `immich-app/immich#12857` / v1.125.1 — Kysely 查询重写
* `immich-app/immich#26337` 所在仓库 `Performance-FAQ.md` — 作业并发与低内存设备调优
* `immich-app/immich` v1.117.0 — 预览/缩略图/ThumbHash 合并为单作业
* `photoprism/photoprism#5988` — Thumbs: Reduce memory usage when processing large images（150MP JPEG、header 估算、libvips 缓存禁用、shrink-on-load）
* `photoprism/photoprism#457` — 缩略图缓存体积问题（52GB 原图 / 42GB 缩略图）
* `photoprism/photoprism` Release 210111 / 261223 — 索引 worker 限物理核一半、容器感知默认、AI 跳过无需更新图片
* `libvips/libvips` Developer Checklist / HOWTO Image shrinking — `thumbnail` vs `resize`（124MB/0.23s → 68MB/0.08s）、2x headroom、sequential mode
* `lovell/sharp` `docs/api-utility.md` — `cache()` / `concurrency()` / `UV_THREADPOOL_SIZE`
* `chongliujia/memweft` WAL 协调与回收退避报告 — 写入 p99 78.78ms 治理与 PASSIVE/TRUNCATE 退避
* `sqlite.org` WAL 文档 — checkpoint 与 reader gap、synchronous=NORMAL 的 I/O barrier
* `mikeholp87/Tasky/docs/PERFORMANCE.md` — Tauri 桌应用 CPU/内存实测与隐藏窗口跳过序列化
* `vuejs.org/guide/best-practices/performance` — 虚拟化、`shallowRef`、组件实例开销
* `KIMJINWOO4/vue-skills` Rendering Performance — 稳定 key、rAF 分片、FLIP O(n)

---

## 6. 落地结果（2027-01-01，版本仍为 0.0.13）

| 项 | 状态 | 实际实现与代码位置 |
| --- | --- | --- |
| `OPT-G1` | **已落地** | 新增 `src-tauri/src/t_progress_coalescer.rs`（100ms / digest 去重 / 终态与 phase 必达 / 隐藏窗口抑制 / `LAP_PROGRESS_THROTTLE_MS=0` 回退）；`t_utils.rs` `report_progress`、`folder-scan-progress`、`ProgressTracker::emit_now` 全部接入；`audit9-contracts.py` 扩展识别合并 emit |
| `OPT-G2` | **阶段 1/2 已落地**；阶段 3 仅评估 | `t_image.rs` `decode_scaled_jpeg_image` 2x headroom、`MAX_FULL_DECODE_PIXELS=40MP` / `MAX_DECODE_ESTIMATED_BYTES=256MiB` 头估算与 FFmpeg shrink-on-load 降级、`LAP_DECODE_LEGACY` 回退；libvips 因受保护文件零 diff 不引入 |
| `OPT-G3` | **阶段 1/2/4 已落地**；阶段 3 仅评估 | `t_sqlite.rs` `FOREGROUND_READ_BUSY_TIMEOUT=500ms` + `PooledConn::foreground()`（归还自动恢复 5s 写超时）；`t_sqlite/file.rs`、`t_sqlite_query.rs` 核心前台查询接入；`t_sqlite/thumb.rs` 热 SQL `prepare_cached`；`t_sqlite/maintenance.rs` `CheckpointBackoff`（5/10/20/30s + 30s 冷却）接入 `wal_maintenance_tick`；新增 `.verify/explain-snapshot.py` + `.verify/explain-baseline.json`；Migration 47 不新增迁移 |
| `OPT-G4` | **已落地** | `t_thumb_queue.rs` 动态 `bucket_cap(priority, interactive_active)`、低内存折叠到 1+1 worker、`LAP_THUMB_WORKERS` 固定回退、`queue_depth()` / `retry_count()` / `worker_count()` 诊断 |
| `OPT-G5` | **已落地** | 新增 `src-tauri/src/t_window_gate.rs`（`WindowEvent` 可见性/最小化跟踪、启动前不抑制、`LAP_VISIBILITY_GATE=0` 回退），在 `lib.rs` setup 与 `on_window_event` 接入，与 coalescer 联动 |
| `OPT-G6` | **已落地** | `GridView.vue` ResizeObserver 合并到单次 `requestAnimationFrame(applyViewport)`、锚点校正 100ms 去抖、卸载清理 rAF/timer、`layoutWorkerDisabled` 崩溃后主线程降级路径 |
| `OPT-G7` | **已落地（错峰能力已有，补齐诊断）** | `t_startup.rs` 阶段耗时记录 `STAGE_TIMINGS` / `stage_timings()`；`finish_startup` 后台错峰 AI/EP/文件夹同步已就位；前端路由已使用 `() => import()` 懒加载非首屏视图 |
| `OPT-G8` | **已落地** | `t_thumb_store.rs` 沿用 32 分片 LRU 并新增 `LAP_THUMB_CACHE_LIMIT` 与按档位淘汰（`tier >= 1024` 优先淘汰，保留 160/256 热档） |
| `OPT-G9` | **已落地** | `t_utils.rs::index_album_worker` 每 512 文件 yield 点 + 前台活跃时 `BackgroundPacer::yield_to_foreground`；保留流式 `ReadDir` 消费与文件级续扫侧车 |
| `OPT-G10` | **已落地** | 新增 `src-tauri/src/t_perf.rs::get_perf_snapshot`（`lib.rs` 注册、`api.js` 封装）、`.verify/bench-100k-synthetic.py` 与 `.verify/bench-100k-report.json` 基线；前端回归测试固化 G1..G10 接线 |

**受约束保留评估项**：OPT-G2 阶段 3（libvips 依赖与外部解码进程）、OPT-G3 阶段 3（Migration 47 时间线覆盖索引）。两者均需修改受保护文件 `Cargo.toml` / `Cargo.lock` 或新增数据库迁移，按版本 0.0.13 全局约束不在本版本执行。

**回退开关汇总**：`LAP_PROGRESS_THROTTLE_MS=0`、`LAP_VISIBILITY_GATE=0`、`LAP_DECODE_LEGACY=1`、`LAP_THUMB_WORKERS=2`、`LAP_THUMB_CACHE_LIMIT=0`、`LAP_PERF=0`；均不改变数据库 schema 与续扫侧车格式。
