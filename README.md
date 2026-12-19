> ⚠️ **性能试验版 / Performance experiment**：本仓库是 julyx10/lap 的 Windows 性能试验分支，版本按 `0.0.x` 迭代，当前为 **LAP Performance Experiment v0.0.6**。改动可能不稳定，仅供试验测试。

## 🪟 只提供 Windows 版本

本分支只做 Windows x64，且只出两种形态，其它平台不构建、不适配（需要 macOS / Linux 请用上游 [julyx10/lap](https://github.com/julyx10/lap)）：

- **安装包**：`LAP Performance Experiment_0.0.6_x64_en-US.msi` — 含 AI 模型与 FFmpeg，自带 VC++ 运行时前置检查；默认按“所有用户”（per-machine）安装，需要管理员权限（会触发 UAC），无管理员权限请使用绿色包；
- **免安装绿色包**：`LAP-Performance-Experiment-0.0.6-win-x64-portable.zip` — 解压即用，无需管理员权限；库数据仍保存在 `%LOCALAPPDATA%\com.julyx10.lap`，与安装版共用同一图库。

要求：Windows 10/11 x64 + WebView2 运行时（Win11 自带；老 Win10 装一次 Evergreen 运行时）。

> **更新方式：两个通道，自己选**。「设置 → 关于 → 更新通道」里可以切换：
>
> - **性能实验版（默认）**：检查本项目的 Releases，发现新版本时按钮会打开发布页，手动下载 MSI 或绿色包（本试验版没有签名更新通道，所以不做自动安装）；
> - **上游正式版**：走 julyx10/lap 的官方签名更新源，可直接在应用内下载安装官方版本。
>
> 默认选实验版，因此不会再莫名其妙提示"上游有新版本"；需要回到官方版时切到上游通道即可。

## 🧭 版本迭代说明（v0.0.1–v0.0.6）

| 版本 | 定位 | 功能实现 | 性能优化（实测） |
| --- | --- | --- | --- |
| **v0.0.1** | 性能实验版起点 | 双更新通道（实验版手动下载 / 上游正式版）；设置页可观测加速路径与 worker 数；内置 `Lap.exe bench` 基准；DirectML 可选探测与失败后永久回落 CPU | 人脸索引改为自适应 worker 池（80% 核数，2–16 worker，每 worker 1 个 intra-op 线程），有界队列 + 内存护栏；缩略图并发随核数自适应。300 张真实样本：17.6 → 4.6 ms/张（debug 3.88x）、14.9 → 4.3 ms/张（release 3.50x），bbox IoU 与 embedding 余弦均为 1.0 |
| **v0.0.2** | 人脸流水线收口 | 人脸任务生产者独立线程，结果边生产边写入；补充队列关闭语义单元测试；完善更新通道切换体验 | 去掉结果通道的无界堆积；20 核机器 300 张样本：20.0 → 4.9 ms/张（4.06x），217 张人脸一致，bbox IoU / embedding 余弦均为 1.0 |
| **v0.0.3** | GPU 加速框架 | 执行器抽象与子进程隔离探测 `ep-probe`（不真实加速或崩溃的 provider 自动拒绝并回落 CPU）；可选 CUDA 加速包（不随安装包捆绑，官方源断点续传、逐文件 SHA-256 校验）；load-dynamic 动态加载 ONNX Runtime | DirectML 在本机无真实加速被自动拒绝，默认仍走 CPU worker 池；需要时可按需启用 CUDA。人脸索引保持 20.0 → 4.9 ms/张（4.06x） |
| **v0.0.4** | 大库性能、存储与稳定性 | 缩略图像素迁入 32 分片 SQLite 存储并支持旧碎片自动迁移；缓存位置/目录库位置迁移 UI（进度、取消、恢复默认）；失效记录清理、清缓存不碰目录库；运行日志 `lap.log` / 崩溃日志与诊断；同步上游（IPTC 位置字段与 Edit Location、dedup 忽略 JPEG 元数据、视图焦点与滚动记忆、多语言对齐等）；CSP/路径安全加固与原图 Quick View 修复 | 缩略图像素迁出目录库并启动迁移/VACUUM；CLIP 嵌入与 XMP 导入移出写入热路径、入库 12.6 → 28.5 张/秒（2.26x）；406k 行深翻页 `OFFSET 300000` 3274 → 15.4 ms；FTS5 trigram 搜索索引与排序复合索引；图像搜索请求批处理、聚类改用 HNSW kNN；10k 旧碎片迁移实测约 1.03 ms/文件 |
| **v0.0.5** | CUDA 真机可用修复 | 人脸索引正式接入 CUDA 执行器（子进程探测、严格 provider 校验、运行失败本进程回落 CPU）；CUDA 加速包补齐 cuFFT 依赖并校验必需 DLL，旧不完整包会识别为未安装并可重新下载；设置页显示上次运行 CUDA 设备与线程数 | 同一检测输入下 CUDA 探测 10.38 ms vs CPU 76.48 ms（debug 实测，约 7.4x）；避免 CUDA provider 缺失时静默回退 CPU |
| **v0.0.6** | 下载稳定性与聚类后处理 | CUDA 加速包下载器增加连接/读写超时与断点续传重试，修复下载 `onnxruntime-gpu` 时 TCP 连接挂起、进度一直停在 0% 的问题；人物聚类后处理改为优先使用已存缩略图并多线程生成人物头像，人物与人脸分配合并为单事务写库 | 避免单个组件下载卡死；不再逐人解码原图（此前 412 人缩略图阶段数分钟未完成），人物/人脸写库由 N 次事务降为 1 次 |

> 各版本的安装包与免安装绿色包见 [Releases](https://github.com/qy0214/lap/releases)；v0.0.1–v0.0.5 的逐条更新说明可在对应 Release 页面查看。

## ✨ 这个试验版做了什么

在上游基础上做性能、稳定性与可观测性优化，参数全部运行时自适应、硬件无关；识别结果与原实现等价。以下是 v0.0.1–v0.0.6 累计落地的主要变化（逐版本摘要见上方表格）：

**AI 与人脸索引**
- **人脸索引并行（v0.0.1）**：单实例串行改为自适应 worker 池（核数 80%，2~16 个，每 worker 1 个 intra-op 线程），并实测定标。300 张真实样本：**17.6 → 4.6 ms/张（3.88x，debug）/ 14.9 → 4.3 ms/张（3.50x，release）**，人脸数 194=194，bbox IoU 与 embedding 余弦均为 1.0。
- **流水线与内存护栏（v0.0.1/v0.0.2）**：任务队列有界（64 张缩略图在途、背压生产），worker 数按可用内存封顶（每 256MB 一个），低于 1GB 再减半；v0.0.2 将人脸任务生产者放到独立线程，结果边生产边写入，去掉结果通道的无界堆积，并补充队列关闭语义测试。20 核机器 300 张样本：20.0 → 4.9 ms/张（4.06x），217 张人脸一致，bbox IoU / embedding 余弦均为 1.0。
- **GPU 加速可选可退（v0.0.1/v0.0.3）**：Windows 上探测 DirectML，启用前按真实输入计时（Auto 模式需比 CPU 快一倍，forced GPU 至少不更慢），运行期推理失败则本进程永久回落 CPU；v0.0.3 增加执行器抽象与子进程隔离探测 `ep-probe`，自动拒绝会崩溃或无真实加速的 provider；提供可选 CUDA 加速包（不随安装包捆绑，官方源下载、断点续传、逐文件 SHA-256 校验）与 load-dynamic 动态加载 ONNX Runtime。设置 → 人物搜索 可选「自动 / 仅 CPU / GPU」。v0.0.5 将 CUDA 正式接入人脸索引：探测在子进程执行，严格校验 provider 初始化，失败则本进程永久回落 CPU；加速包补齐 cuFFT 依赖并检查必需 DLL，旧版不完整包可重新下载；设置页显示「上次运行：CUDA 设备 N」。
- **AI 索引与聚类（v0.0.4）**：CLIP 嵌入移出导入热路径改后台队列，并把图像搜索 embedding 请求合并为批量 CLIP 推理；XMP 元数据导入移出写入热路径；同步上游 5 点 ArcFace 对齐、SCRFD-10GF 检测器与准确率评测；聚类由 O(N²) 全图构建改为 HNSW kNN，并修复超大库聚类长时间不结束的问题。

**缩略图与目录库存储（v0.0.4）**
- **缩略图分片数据库**：缩略图像素从目录库/每图一文件迁移到 32 分片 SQLite（thumbstore），启动时自动迁移旧内联 BLOB 与旧碎片文件并 VACUUM 收缩目录库；缓存键改为内容指纹（size+mtime），删除图片同步清理；分片库使用连接池 + busy_timeout；旧碎片 10k 干净夹具实测约 1.03 ms/文件、0 failed。
- **缓存与数据库位置管理**：设置中支持缩略图缓存位置与目录库位置迁移（进度、中途取消并回滚、目标不可用提示、恢复默认、旧根清理、新根 shard 可读）；支持清理失效目录记录、清空缩略图缓存不碰目录库；启动维护取独占写锁，忙时跳过并记录日志。

**扫描、搜索与数据库性能（v0.0.4）**
- **导入/扫描吞吐**：CLIP 嵌入与 XMP 导入移出写入热路径；目录写入改为点查存在性、去掉全量回读；父目录每次扫描只解析一次；CLIP 后台线程默认 cores/4；修复启动重复扫描与缩略图 key 碰撞（迁移 v32）。实测入库 **12.6 → 28.5 张/秒（2.26x）**。
- **深翻页与搜索**：分页改用延迟连接与排序复合索引，406k 行库 `OFFSET 300000` **3274 → 15.4 ms**，名字排序 401 → 37 ms；新增 FTS5 trigram 搜索索引（≥3 字符走 `MATCH`）并缓存 FTS 探测结果；目录库各查询模块拆分、修复 WAL 下 VACUUM 后主库不收缩。

**功能、体验与上游同步**
- **双更新通道（v0.0.1/v0.0.2）**：设置 → 关于 可切换「性能实验版（手动打开发布页下载）」与「上游正式版（官方签名更新源）」，默认实验版；切通道重置更新状态，实验版下 Releases 页面仍可访问。
- **同步上游新功能（v0.0.4）**：IPTC Core 位置字段与 Edit Location 重做、dedup 忽略 JPEG 元数据模式、每视图焦点与滚动位置记忆、删除最后一个相册返回 Welcome、删除前 catalog 目标校验、视频全屏动画修复、GPS 全零坐标忽略、16 种语言文案对齐等。
- **安全与稳定性**：上线 CSP 并收窄插件授权/资源作用域；删除、重命名、移动的目标路径校验；SQL 参数化测试；`panic=unwind` 防止线程 panic 结束进程；替换 `little_exif` 为内置 JPEG/WebP EXIF 写入；加固 EXIF 回退、FFI 畸形输入回归（JPEG/HEIF/LibRaw）；修复双击缩略图 Quick View 无法加载原图（CSP `img-src` 允许 loopback 媒体）。

**可观测、基准与构建**
- **可观测**：设置页显示上次生效的加速路径与 worker 数；人物面板索引进度显示「张/秒」；v0.0.4 新增 `lap.log`（2 MiB 轮转）与 `crash.log` 运行/崩溃日志及诊断输出。
- **内置基准**：`Lap.exe bench --dir <照片目录> --n 300 --out report.json`，输出串行/并行对比、阶段耗时（解码/检测/嵌入）、峰值内存、生效 EP、模型输入形状，以及 bbox IoU / embedding 余弦的等价性判定；`--workers N` 可扫并发数。
- **Windows 构建修复**：libde265 单配置 CRT 错配、无 vswhere 时自动回落 Ninja；v0.0.4 修复 `beforeBuildCommand`/`beforeDevCommand` 在仓库根与 `src-tauri` 入口的 cwd 解析（Q18/Q23）；MSI 默认 per-machine 需管理员权限，无管理员权限可用免安装绿色包。

详细说明、环境变量与基准复现方法见 [PERFORMANCE.md](https://github.com/qy0214/lap/blob/main/PERFORMANCE.md)（英文）；改造方案与实施状态见 [PERF_IMPROVEMENT_PLAN.md](https://github.com/qy0214/lap/blob/main/PERF_IMPROVEMENT_PLAN.md)（中文）。

<div align="center">
  <img src="docs/public/icon.png" alt="Lap Logo" width="120" style="border-radius: 20px">
  <h1>Lap - Private Local Photo Manager</h1>
  <h3>Open-source desktop photo manager for macOS, Windows, and Linux.</h3>
  <p>
    <a href="https://trendshift.io/repositories/24497?utm_source=repository-badge&amp;utm_medium=badge&amp;utm_campaign=badge-repository-24497" target="_blank" rel="noopener noreferrer"><img src="https://trendshift.io/api/badge/repositories/24497" alt="julyx10%2Flap | Trendshift" width="250" height="55"/></a>
  </p>
  <p>
    <a href="https://github.com/julyx10/lap/releases"><img src="https://img.shields.io/github/v/release/julyx10/lap" alt="GitHub release"></a>
    <a href="https://github.com/julyx10/lap/releases"><img src="https://img.shields.io/github/downloads/julyx10/lap/total" alt="GitHub all releases"></a>
    <a href="https://github.com/julyx10/lap/stargazers"><img src="https://img.shields.io/github/stars/julyx10/lap" alt="GitHub stars"></a>
  </p>
</div>

English | [Česky](i18n/README.cs.md) | [Deutsch](i18n/README.de.md) | [Español](i18n/README.es.md) | [Français](i18n/README.fr.md) | [Italiano](i18n/README.it.md) | [Magyar](i18n/README.hu.md) | [Nederlands](i18n/README.nl.md) | [Polski](i18n/README.pl.md) | [Português](i18n/README.pt.md) | [Türkçe](i18n/README.tr.md) | [Русский](i18n/README.ru.md) | [Українська](i18n/README.uk.md) | [Tiếng Việt](i18n/README.vi.md) | [中文简体](i18n/README.zh-CN.md) | [中文繁體](i18n/README.zh-TW.md) | [日本語](i18n/README.ja.md) | [한국어](i18n/README.ko.md)

Lap is a free, open-source, local-first photo manager for macOS, Windows, and Linux. Browse and organize your existing photo folders, search with on-device AI, and manage large libraries without a cloud account or subscription.

<div align="center">
  <p><strong><a href="https://julyx10.github.io/lap/">OFFICIAL WEBSITE</a> | <a href="https://julyx10.github.io/lap/demos/lap/index.html">DEMO</a></strong></p>
</div>

> [!IMPORTANT]
> Lap’s only official website is currently [julyx10.github.io/lap](https://julyx10.github.io/lap/).
> `lapphotos.com` is not an official website, has no affiliation with the Lap project, and is neither authorized nor endorsed by the project.

## Download Lap

Please download Lap directly from [GitHub Releases](https://github.com/julyx10/lap/releases) whenever possible, rather than from third-party websites.


| Platform | Package | Note |
| :-- | :-- | :-- |
| **macOS (Apple Silicon / Intel)** | `_aarch64.dmg` / `_x64.dmg` | Notarized by Apple |
| **Windows 10/11 (x64 / ARM64)** | `_x64_en-US.msi` / `_arm64_en-US.msi` | Unsigned. If your browser blocks the download, choose **Keep anyway**. If SmartScreen blocks the installer, choose **More info** → **Run anyway**. |
| **Linux (x64 / ARM64)** | `_amd64.deb` / `_arm64.deb` | For Debian-based distros (Ubuntu, Debian, Linux Mint, etc.) |
| **Linux (x64 / ARM64)** | `_amd64.AppImage` / `_aarch64.AppImage` | Make the file executable, then double-click to run |

### macOS with Homebrew

```bash
brew install --cask lap
```

Previously installed via the `julyx10/lap` tap? See the [migration instructions](https://github.com/julyx10/lap/discussions/567).

## Screenshots

<p align="center">
  <img src="docs/public/screenshots/lap_library.png" alt="Lap local photo library manager" width="900">
  <img src="docs/public/screenshots/lap_map_view.png" alt="Lap map view" width="900">
  <img src="docs/public/screenshots/lap_compare.png" alt="Photo comparison with histograms in Lap" width="900">
</p>

## Why Lap

- **Private, on-device AI.** Search by description, find similar photos, and browse by face with processing performed locally.
- **Your folders, under your control.** Open existing folders directly. Your originals stay in place, with no required upload or library import.
- **Metadata that works across apps.** Read embedded EXIF/IPTC/XMP and existing sidecars, with support for saving edited metadata to XMP sidecars while leaving original files untouched.
- **Culling built for photographers.** Instant Space-bar preview, auto-advance after rating, autofocus area overlay, four-pane comparison, and duplicate keep rules.
- **Built for libraries with 100,000+ photos and videos.** A native Rust core powers browsing, search, and scanning.
- **Free and open source.** No subscription, no account, no forced ecosystem. 17 languages, on macOS, Windows, and Linux.

## Features

- **Flexible library browsing** by date, folder, location, camera, lens, tags, ratings, and faces, with sorting and search.
- **Folder-first workflow** with multiple libraries, drag-&-drop import/export, copy-paste import/export, batch rename, filesystem sync, and safe move/copy/delete operations.
- **Local AI search** for text prompts, visual similarity, subjects, face clustering, and optional multilingual search in 50+ languages.
- **Metadata import and XMP writeback**: read embedded EXIF/IPTC/XMP and sidecars (ratings, tags, favorites, culling flags, GPS, dates, and more), edit text fields, and write your organization back to XMP sidecars.
- **Smart Albums** save rule-based views with custom grouping, sorting, folder-name filters, and searchable value pickers.
- **Date-organized import** with day, month, year, or single-folder layouts, original filenames, and duplicate skipping.
- **Collections and hierarchical tags** to organize files in bulk, with a drag-to-reorder tag tree and subtree counts.
- **Duplicate cleanup** with keep rules (preferred folders, format, size, date), reclaimable-space summaries, and bulk removal.
- **Culling and comparison tools** including a four-pane comparison viewer and auto-advance.
- **Built-in editing** for crop, arbitrary-angle straighten, rotate, flip, resize, and basic image adjustments.
- **Photo Collage** to compose selected photos into grid, justified-mosaic, or picture-pile layouts.
- **Apple Live Photos and Google Motion Photos** with motion playback and a unified Smart Album filter.
- **RAW + JPEG/HEIC pairs** displayed as one item and kept together during file operations, with a choice of deletion scope.
- **Configurable RAW thumbnails and previews** using RAW rendering or the camera's embedded preview, with adjustable brightness and RAW+JPEG pair display.
- **Customizable File Info** with selectable fields, lazy-loaded details, and an autofocus area overlay in the viewer.
- **Interactive Map View** to explore geotagged photos and videos in clusters that follow your current filters.
- **Offline album browsing** that keeps albums on disconnected or network storage visible with cached thumbnails.
- **Cloud-only file browsing** for OneDrive Files On-Demand and macOS dataless files: indexed and shown without downloading. Lap never downloads them automatically.
- **Light and dark themes**, optionally following the system appearance.
- **Broad format support** for 60+ image, RAW, and video formats, plus Affinity document previews.

## Metadata and Data Ownership

Lap is folder-first. Most of the information shown in Lap is read from your files, and you can choose to write your organization back to standard XMP sidecars so it travels with the files and stays readable by other photo apps.

Lap imports compatible metadata from Lightroom, digiKam, darktable, and ACDSee. Supported fields vary by application.

### Read existing metadata

- Your original photos and videos always remain ordinary files in their existing folders.
- Embedded EXIF, IPTC, and XMP metadata is read when Lap indexes the file: capture date, camera, lens, GPS, orientation, ratings, favorites, keywords, culling flags, descriptions, title, headline, creator, copyright. Turn on **Settings → Metadata → Import metadata** to import the organization fields into the local database; your local edits are preserved.
- When Lap imports metadata from an XMP sidecar, supported sidecar values take precedence over embedded values, including GPS and capture dates.

### Save supported edits to XMP

- Title, headline, description, creator, and copyright are editable in Lap. Edits are saved to the local database.
- **Save Metadata to XMP** writes tags (including hierarchical keywords), ratings, favorites, culling states, title, headline, description, creator, and copyright to sidecars. It preserves unrelated XMP properties and leaves the original files untouched.
- When you rename, move, copy, delete, or import files **in Lap**, Lap updates its local database and keeps XMP sidecars and supported grouped assets — Apple Live Photo components, AAE sidecars, and enabled RAW + JPEG/HEIC pairs — together with the files. When deleting a RAW pair, you can delete either file or both. The shared XMP sidecar stays with the remaining file if you keep one.
- Saving a built-in image edit writes the resulting image to the selected destination.

### What stays in Lap’s database

The following are Lap library data. They are stored in Lap's local database or library configuration:

- Collections, Smart Albums and their rules, grouping, sorting, and ordering
- AI search data, face data, thumbnails, and other index/cache data
- Tags, ratings, favorites, culling states (picks and rejects), and editable text fields are stored in the local database and can be written to XMP as described above.

Edits stay in Lap’s database until you choose **Save Metadata to XMP** for the supported fields. Collections, Smart Albums, AI search data, and face data remain local to Lap and are not included in XMP sidecars. Back up your database to preserve this organization; copying your original files alone does not preserve it.

### Working with files outside Lap

Lap can rescan folders and detect many filesystem changes. With metadata import enabled, it also checks for changes to XMP sidecars. But changes made outside Lap—such as renaming, moving, replacing, or copying files—can disrupt organization that is stored only in Lap.

Rename and move files in Lap to preserve their data in the local database, including collection membership. To share supported metadata with other apps, use **Save Metadata to XMP** and keep the sidecar with the file. If you also manage files outside Lap, back up Lap's database and configuration together with your photos. You can manage the database location and create a backup in **Settings → Storage**.

Deleting Lap's database or configuration removes this local organization and index data, but does not delete your original media files.

## Uninstall Lap

Lap works directly with your existing photo folders. Uninstalling Lap, or deleting its database and cache files, does **not** delete your original photos.

The standard uninstall steps remove the application. To remove Lap completely, quit Lap first, uninstall the application, then delete its local database, thumbnail cache, and configuration files using the cleanup command for your platform.

### macOS

If you installed Lap with Homebrew:

```bash
brew uninstall --cask lap
```

For a manual installation, quit Lap and move `Lap.app` from the `Applications` folder to the Trash.

To remove all Lap database, cache, and configuration files:

```bash
rm -rf "$HOME/Library/Application Support/com.julyx10.lap" \
       "$HOME/Library/Caches/com.julyx10.lap" \
       "$HOME/Library/WebKit/com.julyx10.lap"
rm -f "$HOME/Library/Preferences/com.julyx10.lap.plist"
```

### Windows

Open **Settings > Apps > Installed apps**, find **Lap**, and select **Uninstall**.

Then open PowerShell and remove all Lap database, cache, and configuration files:

```powershell
Remove-Item -Recurse -Force -ErrorAction SilentlyContinue "$env:LOCALAPPDATA\com.julyx10.lap"
Remove-Item -Recurse -Force -ErrorAction SilentlyContinue "$env:APPDATA\com.julyx10.lap"
```

### Linux

For DEB installations, uninstall the package:

```bash
sudo apt remove lap
```

For a locally installed Arch package, use `sudo pacman -R lap`.

For AppImage installations, quit Lap and delete the downloaded `.AppImage` file.

Then remove all Lap database, cache, and configuration files:

```bash
rm -rf "$HOME/.local/share/com.julyx10.lap" \
       "$HOME/.cache/com.julyx10.lap" \
       "$HOME/.config/com.julyx10.lap"
```

If you selected a custom database storage directory in Lap settings, delete that directory separately after confirming that it contains only Lap database files.

## Build from Source

Requirements: Node.js 20+, pnpm, Rust stable.

```bash
# macOS system deps
xcode-select --install
brew install nasm pkg-config autoconf automake libtool cmake

# Linux system deps
# sudo apt install libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev \
#   patchelf nasm clang pkg-config autoconf automake libtool cmake

# Clone and build
git clone --recursive https://github.com/julyx10/lap.git
cd lap
git submodule update --init --recursive
cargo install tauri-cli --version "^2.0.0" --locked
./scripts/download_models.sh            # Windows: .\scripts\download_models.ps1
./scripts/download_ffmpeg_sidecar.sh    # Windows: .\scripts\download_ffmpeg_sidecar.ps1
cd src-vite && pnpm install && cd ..
cargo tauri dev
```

Distribution packages can link against the system libheif (1.17 or newer) instead of the bundled libheif and libde265. Set `LAP_SYSTEM_LIBHEIF=1` for the build. The submodules `third_party/libheif` and `third_party/libde265` are then not needed. HEVC decoding depends on the codec plugins of the system libheif.

### Arch Linux (x86_64)

An experimental source-built Arch recipe is in [`contrib/aur`](contrib/aur/README.md). It has not been published to the AUR, so `yay -S lap` is not available yet. To build and install it locally on Arch Linux:

```bash
cd contrib/aur
makepkg -s
sudo pacman -U lap-<version>-x86_64.pkg.tar.zst
```

The recipe pins an upstream source commit and checksums the bundled AI models and FFmpeg tools. The Arch build disables in-app self-updates so pacman remains responsible for upgrades; other platform builds keep their existing updater. See the recipe guide for build details and outstanding release checks.

## Supported Formats

Lap supports 60+ image, RAW, and video formats.

| Type | Formats |
| :--- | :--- |
| Images | JPG/JPEG/JFIF, PNG, GIF, BMP, TIFF, WebP, HEIC/HEIF/HIF, AVIF, JXL, PSD, EXR, HDR/RGBE, TGA, JPEG 2000 (JP2/J2K/J2C/JPC/JPF/JPX), DDS, DPX, QOI |
| RAW photos | CR2, CR3, CRW, NEF, NRW, ARW, SRF, SR2, RAF, RW2, ORF, PEF, DNG, SRW, RWL, MRW, 3FR, MOS, IIQ, DCR, KDC, ERF, MEF, RAW, MDC |
| Affinity documents | AF, AFPHOTO, AFDESIGN, AFPUB (embedded preview) |
| Videos | MP4, MOV, M4V, MKV, AVI, FLV, TS/MTS/M2TS, WMV, WebM, 3GP, MPG/MPEG, VOB, MOD/TOD, HEVC, ASF. H.264 playback is supported on all platforms, with automatic compatibility processing when native playback is unavailable. HEVC/H.265 and VP9 are natively supported on macOS. |

### Linux Video Playback

If videos don't play, install the GStreamer plugins:

```bash
sudo apt install gstreamer1.0-libav gstreamer1.0-plugins-good
```

## Architecture

- Core: Tauri + Rust
- Frontend: Vue + Vite + Tailwind CSS
- Data: SQLite

### Key Libraries

| Library | Purpose |
| :-- | :-- |
| [LibRaw](https://github.com/LibRaw/LibRaw) | RAW image decoding and thumbnail extraction |
| [libheif](https://github.com/strukturag/libheif) | HEIC/HEIF/HIF image decoding and preview generation |
| [libjpeg-turbo](https://libjpeg-turbo.org/) | Fast JPEG decoding and thumbnail generation |
| [FFmpeg](https://ffmpeg.org/) | Video processing and thumbnail generation |
| [exiftool-rs](https://github.com/Le-Syl21/exiftool-rs) | Rust port of ExifTool |
| [Video.js](https://videojs.com/) | Cross-platform video playback UI |
| [ONNX Runtime](https://onnxruntime.ai/) | Local AI model inference engine |
| [CLIP](https://github.com/openai/CLIP) | Image-text similarity search |
| [InsightFace](https://github.com/deepinsight/insightface) | Face detection and recognition |
| [Leaflet](https://leafletjs.com/) | Interactive map for geotagged photos |
| [daisyUI](https://daisyui.com/) | UI component library |

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

## Privacy

Read the [Privacy Policy](PRIVACY.md) for details on data handling and optional online services.
