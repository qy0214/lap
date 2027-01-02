# 深度扫描/缩略图问题修复与 Picaluma 对照（2027-01-02）

## 真实环境证据（已安装 0.0.13 包，i7-12700H，14 核 20 线程）

- 扫描速度：`[catalog-unified]` 约 101 files/s（12:58 起 8.3 分钟处理 50,934 个文件，近期约 97–100/s），旧逐文件管线实测 12/s。
- 视频入库：`lap.log` 1,008+ 条唯一 `.mp4/.avi/.m4v/.ts` 报 `sync_folder: failed to add file to DB ... (No runtime handle)`；后续持续增长到 1,457 条。
- 缩略图：新入库 50,896 行里仅 664 个有缩略图；`thumb_backfill_queue` 从 10.4 万涨到 17.3 万；`[thumb-queue] full, moving overflow to backfill queue` 溢出计数到 99,000；`thumbs_done_so_far` 卡在 276，`[thumbs]` 无输出。
- CPU：Lap 进程约占 9 个逻辑核（约 45% 的 20 线程），整机 53–55%；`ProcessorAffinity=0xFFFFF`（全部 20 逻辑核），代码未设置 CPU 亲和性；磁盘 %Disk Time 7–17%、队列 0–1。不是“大小核被错误调度到小核”，而是并发上限和任务路径问题。

## 根因

1. 统一扫描的解析线程是 `std::thread::scope` 普通线程，无 Tokio 运行时上下文；`t_video.rs` 的同步包装调用 `Handle::try_current()` 直接返回 `No runtime handle`，所有新视频被跳过。
2. 统一扫描给新文件入队的是 `ScanRefresh`（`refresh_file_and_thumbnail`），重复执行 `AFile::refresh_metadata` 再强制生成 512 缩略图；`ScanRefresh` 并发上限仅 4，且不调用 `record_task_done`，导致进度计数冻结。
3. `ThumbBackfill::take_batch` 按 `created_at ASC` 取任务，约 6.5 万条旧 `ScanRefresh` 积压排在新文件之前。
4. 解析线程硬编码 `cores.clamp(1, 4)`，缩略图 FolderSync 桶上限 6，未吃满 20 线程。
5. JPEG 解码 `turbo_target = thumbnail_size * 2`，叠加 libjpeg-turbo 缩放因子步进，512px 缩略图在 4000×3000 源图上实际解码 2000×1500（约为目标 512×384 的 15 倍像素）。
6. 视频失败的目录在旧扫描中已写入 `album_scan_checkpoints`；升级后若不清理会跳过这些目录。

## Picaluma 对照与借鉴

参考项目：Picaluma，<https://github.com/mokyiichek/picaluma>，commit `562133dda76c3881d6ea59728b683cbf7c8d3f08`，双许可 MIT / Apache-2.0（`LICENSE-MIT` / `LICENSE-APACHE`）。本地对照目录 `C:\Users\Admin\Documents\Trae-CN\temp_20261212_01\picaluma_src` 为同一仓库副本。LAP 仅借鉴设计思路，未复制其源码；对应实现位置已在 `t_image.rs`、`t_thumb_queue.rs`、`t_sqlite.rs` 注释中注明出处、commit 与许可证。

- 两阶段扫描：listing 只读目录元数据，indexing 只读每个文件前 256 KB（EXIF/尺寸在文件头）。
- 缩略图：JPEG 用 DCT 1/2..1/8 直接缩到缩略图边缘；交互请求 LIFO 优先；背景 warmer 仅在滚动队列空闲时以 2 个低优先级线程补缺。
- 缩略图缓存为磁盘 JPEG 文件；缩略图线程各自持有只读 DB 连接，不与扫描主连接排队。

本轮落地其中不改变依赖与数据格式的部分：直接到边缘的 DCT 缩放、轻量缩略图任务、新文件优先、提高并发上限；两阶段 listing 与文件型缩略图缓存不并入本版本。

## 本轮修复

- `t_video.rs`：新增共享阻塞运行时 `video_sync_runtime`（4 worker）与 `run_video_future`，无 Tokio 上下文/单线程运行时下也能安全执行 `get_video_thumbnail` / `get_video_metadata`。
- `t_thumb_queue.rs`：新增 `ScanThumbnail`（只生成缩略图，不重复 refresh_metadata）；FolderSync 并发 6→8；旧回补行 kind 0 也按轻量缩略图处理；统一走 `process_thumbnail_job` 并计数。
- `t_utils.rs`：统一扫描改为入队 `ScanThumbnail`（FolderSync 优先级）。
- `t_sqlite.rs`：回补队列取任务改为 `created_at DESC`（新文件优先）。
- `t_sqlite/scan_pipeline.rs`：交互解析线程 `clamp(1, 8)`。
- `t_image.rs`：JPEG 缩放解码目标从 `thumbnail_size * 2` 改为 `thumbnail_size`，DCT 直接贴近目标尺寸。
- `t_migration.rs`：Migration 48 清理旧 `album_scan_checkpoints`，让升级后的首次扫描重新枚举曾失败视频的目录。
- `t_scan_resume.rs`：续扫侧车版本 1→2，丢弃旧版本续扫状态。

## 验证门禁

- Rust：`clippy --all-targets -- -D warnings` 0；`cargo test -- --test-threads=1` 全通过。
- 前端：`typecheck:vue` 0；`test:all` 614 passed / 0 failed；`vite build` 通过。
- 审计/性能：audit9/10/11/12、explain-snapshot 通过。
- 受保护文件 `Cargo.toml`/`Cargo.lock`/`package.json`/`src-tauri/tauri.conf.json` 零 diff；版本保持 0.0.13；README UTF-16LE BOM。
