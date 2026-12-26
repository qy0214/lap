> ⚠️ **性能试验版 / Performance experiment**：本仓库是 julyx10/lap 的 Windows 性能试验分支，版本按 `0.0.x` 迭代，当前为 **LAP Performance Experiment v0.0.11**。改动可能不稳定，仅供试验测试。

## 🪟 只提供 Windows 版本

本分支只做 Windows x64，且只出两种形态，其它平台不构建、不适配（需要 macOS / Linux 请用上游 [julyx10/lap](https://github.com/julyx10/lap)）：

- **安装包**：`LAP Performance Experiment_0.0.11_x64_en-US.msi` — 含 AI 模型与 FFmpeg，自带 VC++ 运行时前置检查；默认按“所有用户”（per-machine）安装，需要管理员权限（会触发 UAC），无管理员权限请使用绿色包；
- **免安装绿色包**：`LAP-Performance-Experiment-0.0.11-win-x64-portable.zip` — 解压即用，无需管理员权限；库数据仍保存在 `%LOCALAPPDATA%\com.julyx10.lap`，与安装版共用同一图库。

要求：Windows 10/11 x64 + WebView2 运行时（Win11 自带；老 Win10 装一次 Evergreen 运行时）。

> **更新方式：两个通道，自己选**。「设置 → 关于 → 更新通道」里可以切换：
>
> - **性能实验版（默认）**：检查本项目的 Releases，发现新版本时按钮会打开发布页，手动下载 MSI 或绿色包（本试验版没有签名更新通道，所以不做自动安装）；
> - **上游正式版**：走 julyx10/lap 的官方签名更新源，可直接在应用内下载安装官方版本。
>
> 默认选实验版，因此不会再莫名其妙提示"上游有新版本"；需要回到官方版时切到上游通道即可。

## 🧭 版本迭代说明（v0.0.1–v0.0.11）

| 版本 | 定位 | 功能实现 | 性能优化（实测） |
| --- | --- | --- | --- |
| **v0.0.1** | 性能实验版起点 | 双更新通道（实验版手动下载 / 上游正式版）；设置页可观测加速路径与 worker 数；内置 `Lap.exe bench` 基准；DirectML 可选探测与失败后永久回落 CPU | 人脸索引改为自适应 worker 池（80% 核数，2–16 worker，每 worker 1 个 intra-op 线程），有界队列 + 内存护栏；缩略图并发随核数自适应。300 张真实样本：17.6 → 4.6 ms/张（debug 3.88x）、14.9 → 4.3 ms/张（release 3.50x），bbox IoU 与 embedding 余弦均为 1.0 |
| **v0.0.2** | 人脸流水线收口 | 人脸任务生产者独立线程，结果边生产边写入；补充队列关闭语义单元测试；完善更新通道切换体验 | 去掉结果通道的无界堆积；20 核机器 300 张样本：20.0 → 4.9 ms/张（4.06x），217 张人脸一致，bbox IoU / embedding 余弦均为 1.0 |
| **v0.0.3** | GPU 加速框架 | 执行器抽象与子进程隔离探测 `ep-probe`（不真实加速或崩溃的 provider 自动拒绝并回落 CPU）；可选 CUDA 加速包（不随安装包捆绑，官方源断点续传、逐文件 SHA-256 校验）；load-dynamic 动态加载 ONNX Runtime | DirectML 在本机无真实加速被自动拒绝，默认仍走 CPU worker 池；需要时可按需启用 CUDA。人脸索引保持 20.0 → 4.9 ms/张（4.06x） |
| **v0.0.4** | 大库性能、存储与稳定性 | 缩略图像素迁入 32 分片 SQLite 存储并支持旧碎片自动迁移；缓存位置/目录库位置迁移 UI（进度、取消、恢复默认）；失效记录清理、清缓存不碰目录库；运行日志 `lap.log` / 崩溃日志与诊断；同步上游（IPTC 位置字段与 Edit Location、dedup 忽略 JPEG 元数据、视图焦点与滚动记忆、多语言对齐等）；CSP/路径安全加固与原图 Quick View 修复 | 缩略图像素迁出目录库并启动迁移/VACUUM；CLIP 嵌入与 XMP 导入移出写入热路径、入库 12.6 → 28.5 张/秒（2.26x）；406k 行深翻页 `OFFSET 300000` 3274 → 15.4 ms；FTS5 trigram 搜索索引与排序复合索引；图像搜索请求批处理、聚类改用 HNSW kNN；10k 旧碎片迁移实测约 1.03 ms/文件 |
| **v0.0.5** | CUDA 真机可用修复 | 人脸索引正式接入 CUDA 执行器（子进程探测、严格 provider 校验、运行失败本进程回落 CPU）；CUDA 加速包补齐 cuFFT 依赖并校验必需 DLL，旧不完整包会识别为未安装并可重新下载；设置页显示上次运行 CUDA 设备与线程数 | 同一检测输入下 CUDA 探测 10.38 ms vs CPU 76.48 ms（debug 实测，约 7.4x）；避免 CUDA provider 缺失时静默回退 CPU |
| **v0.0.6** | 下载稳定性与聚类后处理 | CUDA 加速包下载器增加连接/读写超时与断点续传重试，修复下载 `onnxruntime-gpu` 时 TCP 连接挂起、进度一直停在 0% 的问题；人物聚类后处理改为优先使用已存缩略图并多线程生成人物头像，人物与人脸分配合并为单事务写库 | 避免单个组件下载卡死；不再逐人解码原图（此前 412 人缩略图阶段数分钟未完成），人物/人脸写库由 N 次事务降为 1 次 |
| **v0.0.7** | 大库扫描续扫与解耦 | 整库扫描按目录保存断点（新增 `album_scan_checkpoints`），中断后重扫跳过未变化的已完成目录；单个目录/目录项读取失败只计失败并继续，出现遍历错误时跳过失效记录清理；扫描完成不再等待全部缩略图与嵌入，改为有界后台缩略图队列（按图库+文件去重，前台扫描与启动目录同步共用），缩略图完成后再投递嵌入队列 | 中断扫描不再从相册根目录重走；目录入库完成即可标记扫描完成，避免十几万张缩略图阻塞整次扫描；本次为代码级修复与单测验证，尚未在真实大库重新计时 |
| **v0.0.8** | 缩略图补齐与人脸索引提速 | 缩略图后台队列满时不再丢弃任务：溢出任务持久化到新增 `thumb_backfill_queue`（迁移 v34，按图库+文件去重），空闲 worker 分批回填；人脸索引遇到缺失缩略图时不再只由 2 个 GPU worker 回退解码原图，改为高优先级批量入队缩略图队列并行预生成（优先复用已有缩略图尺寸），生成后直接使用缩略图字节，失败或超时才回退原图 | 修复缩略图分片缺失导致人脸索引跌到个位数张/秒的问题；本次为代码级修复与单测验证，尚未在真实大库重新计时 |
| **v0.0.9** | 备份恢复与导入安全加固 | 备份目标校验禁止覆盖图库数据库或配置文件；备份条目使用唯一名称并在元数据记录映射，修复清理后重名图库在恢复时互相覆盖；恢复改为流式写临时文件并增加单库 4 GiB / 总计 16 GiB 解压上限；修复图库状态保存失败仍被缓存的问题；URL 图片导入限制响应体 64 MiB 并流式校验 | 修复安全审查发现的 5 项问题（备份覆盖、恢复条目冲突与无上限解压、状态保存缓存错误、URL 导入无上限缓冲）；本次为代码级修复与单测验证 |
| **v0.0.10** | 同步上游 v0.4.2 | 合并上游 v0.4.2（`18f6a53e`）：本地诊断日志 `t_log`、标签 AI 自动匹配、拍摄日期/GPS 与 IPTC 位置编辑、XMP 写回与读取、RAW 预览编辑、缩略图 shrink-to-fit 与 HLG tone-map、19 种语言及图库/备份/文件操作安全加固；同时保留本分支 CUDA 加速包、thumbstore、扫描断点续扫、缩略图回填队列、URL 64 MiB 上限与备份目标防覆盖等实现 | 本次为合并同步与全量单测/类型检查验证，未重新做性能基准测试 |
| **v0.0.11** | 人物系统闭环 + 人脸高精度模型 | 人物系统闭环：未分组人脸入口（可浏览单脸并改归属）、人物拆分、合并撤销、重聚类保留用户命名；人物合并对话框与 `persons.name_source` 迁移 35；增量聚类（新脸只做增量匹配并入，不重跑全库）；P0-1 聚类评测 harness（BCubed/pairwise F1 + 单脸率/误合并率/拆簇率，`evaluate_face_dataset` 命令，固定种子可复现）；聚类核心抽为纯函数与评测共用 | 人脸高精度档：在**测试图库的代理标签子集**（124 对齐脸 / 38 个子目录，flip-TTA CPU）上对 4 个模型做**相对对照**后选定 ArcFace R50 + det_10g（该子集上的 balAcc 0.9049 / top-1 0.8145，253 ms/脸 vs MBF 0.8952 / 10 ms）——⚠️ 该对照用的是**代理标签**（目录名），**不是准确率**，选型仍待 P0-1 人工标注集复核；People 菜单新增「高精度建索引」；迁移 37 `faces.embedding_model` 标记向量空间，聚类与增量分配只比较同模型向量 |

> 各版本的安装包与免安装绿色包见 [Releases](https://github.com/qy0214/lap/releases)；v0.0.1–v0.0.11 的逐条更新说明可在对应 Release 页面查看。

详细说明、环境变量与基准复现方法见 [docs/performance-engineering.md](docs/performance-engineering.md)（合并归档原 PERFORMANCE.md / PERF_IMPROVEMENT_PLAN.md / GPU_ACCELERATION_PLAN.md / PERFORMANCE_SCAN_FIX.md）。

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

> **About this repository:** this is an experimental fork of [julyx10/lap](https://github.com/julyx10/lap) (GPL-3.0) carrying performance and face-recognition work. The face recognition model weights are **not bundled** in the releases: on first use of the face features the app offers to download them directly from the official [InsightFace](https://github.com/deepinsight/insightface) GitHub releases after you accept the model license (non-commercial research terms). See [PRIVACY.md](PRIVACY.md) and [docs/compliance-audit-2026-12-26.md](docs/compliance-audit-2026-12-26.md).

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
- **Free and open source.** No subscription, no account, no forced ecosystem. 19 languages, on macOS, Windows, and Linux.

## Features

- **Flexible library browsing** by date, recently added, folder, location, camera, lens, tags, ratings, and faces, with sorting, filters, and search.
- **Folder-first workflow** with multiple libraries, on-demand folder indexing, album relinking, drag-&-drop and copy-paste import/export, batch rename, filesystem sync, and safe move/copy/delete operations.
- **Local AI search** for text prompts, visual similarity, subjects, face clustering, and optional multilingual search in 50+ languages.
- **Metadata editing and XMP sync**: read embedded EXIF/IPTC/XMP and sidecars, edit text fields, capture dates, GPS, and IPTC locations, and sync via **Save/Read Metadata to/from XMP** or opt-in automatic XMP writeback.
- **Smart Albums** save rule-based views with custom grouping, sorting, folder-name filters, and searchable value pickers.
- **Date-organized import** with day, month, year, or single-folder layouts, original filenames, and duplicate skipping.
- **Collections and hierarchical tags** to organize files in bulk, with a drag-to-reorder tag tree and subtree counts.
- **Duplicate cleanup** with keep rules (preferred folders, format, size, date), optional ignore-JPEG-metadata matching, reclaimable-space summaries, and bulk removal.
- **Culling and comparison tools** including a four-pane comparison viewer with histograms and auto-advance.
- **Built-in editing** for crop, arbitrary-angle straighten, rotate, flip, resize, and basic image adjustments.
- **Photo Collage** to compose selected photos into grid, justified-mosaic, or picture-pile layouts.
- **Apple Live Photos and Google Motion Photos** with motion playback and a unified Smart Album filter.
- **RAW + JPEG/HEIC pairs** displayed as one item and kept together during file operations, with a choice of deletion scope.
- **Configurable RAW thumbnails and previews** using RAW rendering or the camera's embedded preview, with adjustable brightness and RAW+JPEG pair display.
- **Customizable File Info** with selectable fields, Camera Settings MakerNotes, lazy-loaded details, and an autofocus area overlay in the viewer.
- **Interactive Map View** to explore geotagged photos and videos in clusters that follow your current filters.
- **Offline album browsing** that keeps albums on disconnected or network storage visible with cached thumbnails.
- **Cloud-only file browsing** for OneDrive Files On-Demand and macOS dataless files: indexed and shown without downloading. Lap never downloads them automatically.
- **Customizable light and dark themes**, optionally following the system appearance.
- **Broad format support** for 60+ image, RAW, and video formats, plus Affinity document previews.

## Metadata and Data Ownership

Lap is folder-first. Most of the information shown in Lap is read from your files, and you can choose to write your organization back to standard XMP sidecars so it travels with the files and stays readable by other photo apps.

Lap imports compatible metadata from Lightroom, digiKam, darktable, and ACDSee. Supported fields vary by application.

### Read existing metadata

- Your original photos and videos always remain ordinary files in their existing folders.
- Embedded EXIF, IPTC, and XMP metadata is read when Lap indexes the file: capture date, camera, lens, GPS, orientation, ratings, favorites, keywords, culling flags, descriptions, title, headline, creator, copyright. Turn on **Settings → Metadata → Import metadata** to import the organization fields into the local database; your local edits are preserved.
- When Lap imports metadata from an XMP sidecar, supported sidecar values take precedence over embedded values, including GPS and capture dates.

### Save supported edits to XMP

- Title, headline, description, creator, copyright, capture date, GPS coordinates, and IPTC location fields are editable in Lap. Edits are saved to the local database.
- **Save Metadata to XMP** (or opt-in automatic XMP writeback in **Settings → Metadata**) writes tags, ratings, favorites, culling states, editable text fields, capture dates, GPS, and IPTC locations to sidecars while preserving unrelated XMP properties and leaving original files untouched. **Read Metadata from XMP** reloads supported fields from sidecars on demand.
- When you rename, move, copy, delete, or import files **in Lap**, Lap updates its local database and keeps XMP sidecars and supported grouped assets — Apple Live Photo components, AAE sidecars, and enabled RAW + JPEG/HEIC pairs — together with the files. When deleting a RAW pair, you can delete either file or both. The shared XMP sidecar stays with the remaining file if you keep one.
- Saving a built-in image edit writes the resulting image to the selected destination.

### What stays in Lap’s database

The following are Lap library data. They are stored in Lap's local database or library configuration:

- Collections, Smart Albums and their rules, grouping, sorting, and ordering
- AI search data, face data, thumbnails, and other index/cache data
- Tags, ratings, favorites, culling states (picks and rejects), and editable metadata fields are stored in the local database and can be written to XMP as described above.

Edits stay in Lap’s database until you choose **Save Metadata to XMP** (or enable automatic XMP writeback) for the supported fields. Collections, Smart Albums, AI search data, and face data remain local to Lap and are not included in XMP sidecars. Back up your database to preserve this organization; copying your original files alone does not preserve it.

### Working with files outside Lap

Lap can rescan folders and detect many filesystem changes. With metadata import enabled, it also checks for changes to XMP sidecars. But changes made outside Lap—such as renaming, moving, replacing, or copying files—can disrupt organization that is stored only in Lap.

Rename and move files in Lap to preserve their data in the local database, including collection membership. If an external folder or drive is moved, you can relink the album in Lap to preserve its catalog data. To share supported metadata with other apps, use **Save Metadata to XMP** (or enable automatic XMP writeback) and keep the sidecar with the file. If you also manage files outside Lap, back up Lap's database and configuration together with your photos. You can manage the database location and create a backup in **Settings → Advanced**.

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
