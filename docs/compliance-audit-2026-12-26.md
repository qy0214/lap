# LAP 合规审查报告（2026-12-26）

> 审查对象：`C:\Users\Admin\Desktop\lap-dev`（main 分支，HEAD `0418e949` + 本次整改提交）。
> 方法：不采信任何文档自述，逐项实取证 —— license 文件原文、依赖图、捆绑资产二进制实测、代码内全部出站 URL 枚举、隐私声明逐条对照代码。
> 本文引用均为「文件 : 行号 + 原文摘录」格式，可直接定位核对。

## 0. 总体结论

**评级：良好（B+），两个 P0 缺口已当场整改，一个 P0 风险处于「未触发」状态需长期守住边界。**

- 许可证链条整体健康：项目自身 GPL-3.0，第三方声明文件 `THIRD_PARTY_NOTICES.txt`（34,967 行）覆盖 Cargo 全依赖图 + JS bundle + 捆绑原生库/模型/图标，含逐条 license 全文。
- 隐私声明 `PRIVACY.md` 与代码实测**一致**（含唯一的分析组件 Aptabase，逐条核实）。
- 最大的结构性风险：**GPL-3.0 项目捆绑分发 InsightFace 非商用研究许可的模型权重** —— 当前因「不推送、不发布」约束（`PROJECT_STATUS.md` §1）风险未实际发生，但一旦公开 Release 即触发冲突。

## 1. 项目自身许可证

| 项 | 证据 | 结论 |
|---|---|---|
| 项目许可证 | `LICENSE:1-3`："GNU GENERAL PUBLIC LICENSE Version 3"；`src-vite/package.json:79`：`"license": "GPL-3.0-or-later"` | GPL-3.0，全仓一致 |
| Fork 义务 | 上游 `julyx10/lap`（`PROJECT_STATUS.md:7`："remote origin = https://github.com/qy0214/lap.git（fork）"，"上游：julyx10/lap（只读，不要往上游推任何东西）"） | GPL-3.0 允许 fork；衍生作品必须继续 GPL-3.0 并保留版权与许可声明 —— 已满足（LICENSE 随包附带） |
| 版本号策略 | `PROJECT_STATUS.md:13`："问题没全部解决前不迭代、不推送、不发布" | 用户自定边界，未与任何许可证冲突 |

## 2. Rust 依赖（Cargo）

- 声明文件头部（`THIRD_PARTY_NOTICES.txt:5-12`）明确覆盖范围：*"union of the normal Cargo dependency graphs for macOS, Windows and Linux… retaining macro and generator templates; packages present in the production JavaScript bundles; … and bundled native libraries, models and icons"*。
- 抽查关键直接依赖（`THIRD_PARTY_NOTICES.txt:17-22`）：
  - `exiftool-rs 0.14.0 (Rust; GPL-3.0-or-later)` —— 与项目 GPL-3.0 **兼容**；
  - `kamadak-exif 0.6.1 (Rust; BSD-2-Clause)`（`THIRD_PARTY_NOTICES.txt:146-147`）—— 兼容；
  - `mutate_once 0.1.2 (BSD-2-Clause)`（:715）—— 兼容。
- 未见未声明的直接依赖；文件自身要求 *"Update this list when release dependencies, targets or bundled assets change"*（:11-12），本次整改已同步。

## 3. 捆绑原生库与二进制

### 3.1 FFmpeg —— ⚠️ 已整改的声明缺口

- **实测**：`src-tauri/resources/ffmpeg/ffmpeg-x86_64-pc-windows-msvc.exe -version` 输出：
  > `ffmpeg version 8.1-essentials_build-www.gyan.dev`
  > `configuration: --enable-gpl --enable-version3 … --enable-libx264 --enable-libx265 --enable-libxvid …`
- **结论**：Windows 包用的是 gyan.dev GPL 构建（启用 x264/x265/xvid 等 GPL 编解码库），整体 **GPL-3.0-or-later**。
- **原缺口**：`THIRD_PARTY_NOTICES.txt:404` 原文只标 *"GPL-2.0-or-later (bundled macOS build)"*，未标注 Windows 构建差异。
- **已整改**：该条目已改为同时标注两个平台的构建来源与许可证，并写明 *"corresponding source must be offered with distribution"*。
- **遗留 P1**：GPL-3.0 §6 要求随分发提供对应源码（或书面承诺提供）。打包发布时需在 Release 附 FFmpeg 构建源码指引（gyan.dev 公开提供构建脚本）。

### 3.2 libheif / libde265 —— LGPL-3.0 静态链接，需记录

- 链接方式实测：`src-tauri/build.rs:62`：*"NOTE: We intentionally keep this build minimal and static, mirroring the libjpeg-turbo approach."*（`:39-46` 注明发行包可切 `LAP_SYSTEM_LIBHEIF=1` 走系统库）。
- **结论**：Windows 包**静态链接** LGPL-3.0 的 libheif/libde265。LGPL-3.0 §4(d) 允许以「提供完整对应源码 + 构建脚本，使接收方可重新组合」满足静态链接义务 —— 本仓库全量源码公开（GPL-3.0），**实质满足**；建议在 Release 页保留一行说明（P1）。

### 3.3 LibRaw —— LGPL-2.1 OR CDDL-1.0 双许可（`THIRD_PARTY_NOTICES.txt:430-431`）

- 选 CDDL-1.0 授予即可免除 LGPL 重链接义务；若选 LGPL-2.1 则同 §3.2 处理。建议在声明里显式写明选择的许可分支（P1，非阻断）。

### 3.4 ONNX Runtime —— MIT（`THIRD_PARTY_NOTICES.txt:435`），`resources/ort/onnxruntime.dll` 随包。无问题。

## 4. 模型权重 —— ⚠️ 本审查最重的结构性风险

### 4.1 InsightFace 权重（非商用研究限制）

- 打包清单：`src-tauri/tauri.conf.json:62-65`：`"resources/models/*": "models"` → `resources/models/` 内 `det_10g.onnx`、`det_500m.onnx`、`w600k_mbf.onnx` **全部进入每一个安装包/便携包**。
- 许可原文（`THIRD_PARTY_NOTICES.txt:410-412` + 内嵌 Notice[157]/[158] 即 insightface README）：*"The pretrained model weights have separate terms from the MIT-licensed code. Commercial use requires appropriate authorization"*；insightface 官方口径为 **non-commercial research purposes only**。
- **原缺口**：条目只点名 buffalo_s（det_500m/w600k_mbf），**det_10g（buffalo_l 检测器，同为 insightface 权重）未被索引点名**。
- **已整改**：条目已扩为 *"buffalo_s (det_500m / w600k_mbf) and buffalo_l detector (det_10g)"*，并写明 *"bundled for local, personal, non-commercial use only and must not be redistributed as part of any public release without authorization"*。
- **风险定性（P0，未触发）**：本项目是 GPL-3.0 且存在公开 Release 通道；GPL 义务允许再分发，但 insightface 权重的非商用条款**不允许**。冲突成立的唯一条件是「公开分发含权重的包」。当前状态（不推送、不发布，包仅本机自用）**合规**；今后任何一次发布前必须二选一：
  1. 发布包剥离 insightface 权重（首启时提示用户自行下载，或指向上游 lap-binaries 的分发渠道，由用户自行接受其条款）；
  2. 向 insightface 取得分发授权（`recognition-oss-pack@insightface.ai`，见内嵌 README :9907）。
- **与模型升级方案的联动**：`docs/superpowers/specs/2026-12-26-model-upgrade-plan.md` 中 AdaFace/antelopev2 训练数据同为研究许可，方案已注明"个人本地使用无碍"——同样受本节边界约束。

### 4.2 CLIP 文本/视觉模型（标签自动匹配）

- 来源：`src-tauri/src/t_ai.rs:60-66` —— `https://github.com/julyx10/lap-binaries/releases/download/models/{text_model.onnx, tokenizer.json}` + sha256 校验（`:627-651` `verify_downloaded_file`，摘要不匹配即拒绝）。
- **结论**：从上游自己的发布渠道按需下载，非 LAP 再分发；许可溯源随上游（P1：建议上游补一份模型来源说明，fork 侧记录待上游）。

### 4.3 NVIDIA CUDA / cuDNN（GPU 加速包）

- 实测：`src-tauri/src/t_gpu_pack.rs:17-34` —— 仅从 NVIDIA 官方 redist 端点（`.com` / `.cn` 双源）下载，且对 manifest 校验：*"verified against the SHA-256 that NVIDIA publishes in its own redist"*（:5）。
- **结论**：按需直接从 NVIDIA 下载、不经 LAP 转发 → 不构成 LAP 的再分发，合规良好。无用户数据外发（纯下载）。

## 5. 隐私与网络行为（逐条对照 PRIVACY.md）

### 5.1 出站 URL 全量枚举（src-tauri/src 内全部 `https://`）

| URL | 位置 | 性质 |
|---|---|---|
| `https://github.com/julyx10/lap/releases/latest/download/latest.json` | `tauri.conf.json:70-74`（updater active） | 更新检查（上游正式版通道；README 双通道口径一致） |
| `https://github.com/julyx10/lap-binaries/releases/download/models/…` + `api.github.com/repos/julyx10/lap-binaries/…` | `t_ai.rs:60-66` | 标签模型下载（缺文件时用户触发 + sha256 验证） |
| `https://developer.download.nvidia.{com,cn}/compute/{cuda,cudnn}/redist/…` | `t_gpu_pack.rs:17-34` | GPU 包按需下载（用户触发） |
| `https://aka.ms/vs/17/release/vc_redist.{arch}.exe` | 安装器引导 | 微软官方运行库（NSIS 安装场景） |
| `https://code.danielnagel.at/…/photocraft/commit/8c7544…` | `t_affinity.rs:23-24` | **仅注释**（Affinity 容器 Thmb 记录的文档引用），非网络请求 |
| `https://example.com` / `example.invalid` / `docs.rs/walkdir` | 测试与文档注释 | 非运行时 |

**无其他遥测端点；无用户数据上传。**

### 5.2 Aptabase 分析组件（PRIVACY.md:44-54 声明逐条核实）

- `PRIVACY.md:44`：*"Lap includes Aptabase, a privacy-first analytics service… enabled by default in release builds"*。
- 代码实测：
  - `src-tauri/src/lib.rs:607-612`：`option_env!("APTABASE_KEY")` —— **编译期门控**，本地/未设密钥的构建完全不包含该插件；
  - `src-tauri/src/lib.rs:1154-1155`：仅 `track_event("app_started", None)` 一个事件，无载荷。
- **结论**：与声明一致（*"carries only the Lap version, device platform, and operating system"*，:52）。合规。

### 5.3 本地图库纪律

`PROJECT_STATUS.md` §9 及各文档口径（*"任何真实图库文件只读；改动真实 %LOCALAPPDATA% 前必须备份/隔离"*）与代码访问模式一致（catalog 只读打开，eval-set `export` 明确标注 "只读打开 catalog"，`PROJECT_STATUS.md:346`）。

## 6. 前端资产与文档

- **字体**：`src-vite` 源码内无捆绑字体文件（仅 node_modules 内测试工具自带；生产 bundle 未引入）—— 无字体许可问题。
- **图标**：199 个 SVG 继承自上游仓库，随 GPL-3.0 源码分发，许可继承成立。
- **文档图片**：`docs/public/`（icon/screenshots/demos）继承上游。
- **贡献文件**：`contrib/`、`scripts/` 为本仓自有，无第三方拷贝。

## 7. 整改清单

| 编号 | 级别 | 事项 | 状态 |
|---|---|---|---|
| C1 | P0 | THIRD_PARTY_NOTICES 补 det_10g/buffalo_l 权重条目并写明"仅本地个人使用、不得随公开 Release 再分发" | ✅ 本次已修 |
| C2 | P0 | THIRD_PARTY_NOTICES 区分 FFmpeg Windows（gyan GPL 构建）与 macOS 构建许可差异 | ✅ 本次已修 |
| C3 | P0 | 发布前决策点：公开 Release 不得含 insightface 权重（剥离或授权）——已写入声明与本文 §4.1 | 📌 边界守则，未触发 |
| C4 | P1 | Release 页附 FFmpeg（及 x264/x265）源码提供指引（GPL §6） | 待发布时执行 |
| C5 | P1 | LibRaw 许可分支（CDDL vs LGPL-2.1）显式选择声明 | 待办 |
| C6 | P1 | libheif/libde265 静态链接的 LGPL 重链接说明随 Release 附一行 | 待发布时执行 |
| C7 | P2 | CLIP 模型溯源说明向上游（lap-binaries）提出 | 待办 |
| C8 | P2 | 模型升级方案实施时逐个新权重做许可核查（AdaFace/Glint360K 同为研究许可） | 方案已注明 |

## 8. 复审建议

1. 每次打包（重打 0.0.11+）前跑一遍本报告 §4.1/§5.1 的两处实测（resources/models 清单 + 出站 URL 枚举），确认无新增。
2. 依赖变更时按 `THIRD_PARTY_NOTICES.txt:11` 自带要求同步声明文件。
3. 若未来解除"不推送"约束，C3/C4/C6 是发布检查单的硬门槛。
