> ⚠️ **性能试验版 / Performance experiment**：本仓库是 julyx10/lap 的 Windows 性能试验分支，版本按 `0.0.x` 迭代，当前为 **LAP Performance Experiment v0.0.11**。改动可能不稳定，仅供试验测试。

## 🪟 只提供 Windows 版本

本分支只做 Windows x64，且只出两种形态，其它平台不构建、不适配（需要 macOS / Linux 请用上游 [julyx10/lap](https://github.com/julyx10/lap)）：

- **安装包**：`LAP Performance Experiment_0.0.11_x64_en-US.msi` — 含 FFmpeg，自带 VC++ 运行时前置检查（AI 模型权重因许可不随包分发，首次使用时经确认从官方渠道下载）；默认按“所有用户”（per-machine）安装，需要管理员权限（会触发 UAC），无管理员权限请使用绿色包；
- **免安装绿色包**：`LAP-Performance-Experiment-0.0.11-win-x64-portable.zip` — 解压即用，无需管理员权限；库数据仍保存在 `%LOCALAPPDATA%\com.julyx10.lap`，与安装版共用同一图库。

要求：Windows 10/11 x64 + WebView2 运行时（Win11 自带；老 Win10 装一次 Evergreen 运行时）。

> **更新方式：两个通道，自己选**。「设置 → 关于 → 更新通道」里可以切换：
>
> - **性能实验版（默认）**：检查本项目的 Releases，发现新版本时按钮会打开发布页，手动下载 MSI 或绿色包（本试验版没有签名更新通道，所以不做自动安装）；
> - **上游正式版**：走 julyx10/lap 的官方签名更新源，可直接在应用内下载安装官方版本。
>
> 默认选实验版，因此不会再莫名其妙提示"上游有新版本"；需要回到官方版时切到上游通道即可。

## 🧭 版本迭代说明（v0.0.1–v0.0.13）

| 阶段 | 版本 | 一句话概括 |
| --- | --- | --- |
| 性能实验起步 | v0.0.1–0.0.3 | 自适应 worker 池 + 有界队列（人脸索引提速 ~4x），GPU 加速框架：provider 探测、CUDA 可选包、DirectML 自动回落 CPU |
| 大库性能与存储 | v0.0.4–0.0.6 | 缩略图分片存储与迁移 UI，入库 2.26x、深翻页 3274→15ms、FTS5/HNSW 索引；CUDA 真机接入；下载断点续传 + 聚类后处理提速 |
| 扫描稳定性 | v0.0.7–0.0.8 | 整库扫描按目录断点续扫；缩略图回填队列 + 人脸索引预生成缩略图，修复大库索引跌速 |
| 安全加固 | v0.0.9 | 备份恢复与 URL 导入安全加固（修复审查发现的 5 项问题） |
| 上游同步 | v0.0.10 | 合并上游 v0.4.2：诊断日志、标签 AI 匹配、XMP 写回、RAW 编辑等 |
| 人物系统 + 高精度人脸 | v0.0.11 | 人物闭环（未分组人脸、拆分/合并/撤销、增量聚类、评测 harness）；高精度档 ArcFace R50；情景聚类（CLIP 内容驱动，66 类摄影题材标签，点击进入照片层） |
| 聚类质量重构 | v0.0.12 | 情景聚类改为 180 标签分层词表零样本分类 + 多标签跨场景 + 超大桶递归拆分（不再有半库巨簇与重复命名）；人脸聚类细化（拆混合簇、游离人脸重分配/留空）；修复大库 CUDA TopK K 超分块静默回退 CPU |
| 场景命名词表 + 增强模型 | v0.0.13 | 情景命名只来自照片自身命中的标签（大桶按次要标签共识细分，不再用几何子簇猜名）；词表扩到 190（body/framing 家族，含肤色/体型/发型等属性）；新增可选 SigLIP 2 base 增强档（GPU + 许可后按需下载模型包，独立 file_embeddings 存储） |

> 各版本安装包见 [Releases](https://github.com/qy0214/lap/releases)；逐版本详细说明在对应 Release 页面。实测数据与基准复现方法见 [docs/performance-engineering.md](docs/performance-engineering.md)。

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
