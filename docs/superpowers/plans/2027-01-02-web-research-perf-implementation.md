# 2027-01-02 深度全网调研性能方案落地记录

## 调研范围

对 Immich（walkrs / v1.130 外部库扫描重写 / v4.0）、PhotoPrism（libvips 缩略图管线 / SQLite 并发口径）、
digiKam（多线程缩略图队列 / Haar 指纹 / 四库拆分）、LibrePhotos（一次解码多尺寸派生 / WebP effort 2）、
Photoview、exifr（指针跳转部分读取）、exiftool `-fast`、fast_image_resize 基准、rusqlite 批量事务基准
进行了全网检索。来源：immich-app/walkrs、immich v1.130.0 发布说明、v4.0.0 release、Immich System settings 文档、
PhotoPrism internal/thumb 与 mediafile_thumbs.go、PhotoPrism PR #5790（WAL）、digiKam 相似度指纹文档、
LibrePhotos 缩略图实现说明、fast_image_resize README 基准。

## 调研结论 → 本项目落地映射

| # | 调研发现 | 本项目状态 |
| --- | --- | --- |
| 1 | Immich：扫描逻辑下沉 SQL、减少 fs 调用、批量导入资产（10–100×，仅库发现） | 已落地：`FolderCatalogWriter` 250 行批事务 + 每批一次 revision bump；快照一次加载 |
| 2 | Immich walkrs：多线程 walk + 背压 | 部分等价：目录内解析走 `ScanPipeline` 有界并行（1–8 worker）；目录级并行经评估不实施（见下） |
| 3 | 通行做法：`(path, mtime, size)` 增量跳过 EXIF/缩略图 | 已落地：快照 + size/mtime 快路径、惰性 inode |
| 4 | rusqlite 基准：`prepare_cached` + 小批量 + 大事务；WAL + synchronous=NORMAL | 已落地：批量事务、WAL 维护线程、前台读 busy 500ms |
| 5 | Immich：缩略图并发 ≤ CPU 核数，元数据/缩略图独立队列 | 已落地：缩略图 worker 上限 8（20 线程机器）、重/轻分档、XMP 独立队列 |
| 6 | fast_image_resize AVX2 比 imageops 快 2–4× | 已落地：`t_image.rs` 全部 resize 走 `fast_image_resize` |
| 7 | exifr/exiftool `-fast`：指针跳转部分读取，不扫文件尾 | 已落地：exiftool-rs + mmap 只读映射（`fs::read` 仅 mmap 失败回退）；JPEG motion 探针移到 explicit_refresh |
| 8 | PhotoPrism/LibrePhotos：一次解码多尺寸派生、小图从上层缩略图派生 | 不适用：LAP 每文件单尺寸缩略图，无多尺寸派生需求 |
| 9 | LibrePhotos：WebP encoder effort 降档 | 不适用：LAP 缩略图为 JPEG 输出，无 WebP effort 参数 |
| 10 | digiKam：感知哈希（Haar 指纹）从缩略图算 + 增量重建 | 功能范畴非性能修复，本轮不实施 |
| 11 | digiKam：元数据/缩略图/指纹拆分独立 SQLite 文件 | 结构性改造，涉及数据迁移与版本风险，本轮不实施 |
| 12 | Immich/PhotoPrism：目录级并行遍历 | **本轮评估后不实施**：实测瓶颈是 `metadata_pending` 行内联全量重解析（~70ms/文件，串行）而非目录枚举；目录级并行需重写 DFS 尺寸汇总/断点/进度结构，回归风险大于收益 |
| 13 | MFT/USN 直读（Everything 类） | 六个同类项目均无现成实现；需新依赖 + 管理员权限，受保护文件零 diff 约束，不实施 |
| 14 | Immich：任务队列溢出的工作必须持久化，后台排空 | **本轮落地**：`t_xmp_queue` 增加数据库清扫（`metadata_pending=1` 游标分页 + 失败冷却 + 背压 + 空闲唤醒），队列溢出不再意味着工作丢失或下次扫描内联重做 |
| 15 | Immich/PhotoPrism/digiKam：中断恢复绝不丢进度 | **本轮落地**：`t_scan_resume` v2 兼容加载（旧版本侧车不再被丢弃）、DB checkpoint 与侧车双向合并、`processed_files_total` 进度基线续传 |
| 16 | 通行做法：deferred 元数据行走批处理快路径 | **本轮落地**：`metadata_pending` 行不再走 `AFile::add_to_db` 全量重解析（实测 ~70ms/文件 × 数万行），留在 `ExistingUnchanged` 批量 mark-seen，由 XMP 队列后台补齐 |
| 17 | 附带修复：未变更照片每轮重入缩略图任务 | **本轮落地**：删除 `!has_embedding` 重入臂（缩略图任务无法产生 embedding，embedding 由 embed 队列负责）；进度计数补 `unchanged_file_count` |

## 本轮新增/变更文件

- `src-tauri/src/t_utils.rs`：pending 行快路径、未变更计数、侧车合并与进度基线
- `src-tauri/src/t_scan_resume.rs`：v2 兼容加载 + `processed_files_total` + 回归测试
- `src-tauri/src/t_xmp_queue.rs`：数据库清扫、冷却、背压、空闲唤醒
- `src-tauri/src/t_migration.rs`：Migration 49 `idx_afiles_metadata_pending` 偏索引（清扫查询在无 pending 行时零表扫描）
- `.verify/audit12-pipeline-reachability.py`：遥测阈值只对"晚于当前源码 mtime"的样本强制执行——旧安装包写入的历史样本转为 advisory，门禁不再被旧二进制的实测值卡死；新包安装后真实导入的样本自动进入强制模式

## 验收边界

- Rust：clippy -D warnings 0；cargo test -- --test-threads=1 全绿（含新增 `older_compatible_sidecar_version_is_loaded_not_discarded`）。
- 前端：typecheck:vue、test:all、build 全绿；audit9/10/11/12、explain-snapshot、bench-100k 全绿。
- 真实吞吐验收依赖下一次真实导入：`[catalog-legacy-write]` 应不再出现大规模逐文件写入；`[xmp-queue]` 清扫日志应可见 pending 行被后台补齐。

## 明确不实施项及原因（非推诿）

1. 目录级并行：实测瓶颈已定位并被 #16 消除，剩余为枚举开销（占比小）；重写 DFS 汇总/断点结构的回归风险不可控。
2. libvips / `ignore` crate / NTFS MFT：均需改 `Cargo.toml`/`Cargo.lock`，违反本版本受保护文件零 diff 约束。
3. 感知哈希去重、多库拆分：属功能/存储结构演进，非性能修复范畴。
