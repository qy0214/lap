# 2026-12-26 公开分发合规方案（远程推送、所有人可用）

> 前提变更：用户决定本软件要**远程推送、公开分发给所有人使用**（此前约束为"不推送、不发布"）。
> 本文基于 `docs/compliance-audit-2026-12-26.md` 的取证结论，给出合规发布路径。全部引用沿用该报告的 file:line 口径。

## 0. 冲突总览（公开分发后会触发什么）

| 资产 | 许可 | 公开分发后果 |
|---|---|---|
| 项目源码（含上游 fork） | GPL-3.0（`LICENSE:1-3`） | ✅ 允许，需履行源码义务（本仓公开即满足） |
| FFmpeg gyan GPL 构建（`resources/ffmpeg/`，实测 `--enable-gpl --enable-libx264/x265`） | GPL-3.0-or-later | ✅ 允许，需随 Release 提供/指明对应源码（GPL §6） |
| libheif / libde265 / LibRaw（静态链接，`build.rs:62`） | LGPL-3.0 / LGPL-2.1 OR CDDL | ✅ 允许，附重链接说明（源码公开实质满足） |
| **InsightFace 权重**（`resources/models/` 6 文件中 3 个：det_10g / det_500m / w600k_mbf，`tauri.conf.json:62-65` 全量入包） | **Non-commercial research only** | ❌ **禁止随包再分发**——唯一硬冲突 |
| CLIP text/vision 模型 | 随上游 lap-binaries 公开分发 | △ 跟随上游渠道按需下载（现状已是） |
| NVIDIA CUDA/cuDNN | 按需从官方 redist（`t_gpu_pack.rs:17-34`） | ✅ 现状即合规（不构成再分发） |
| Aptabase 匿名统计（`lib.rs:607-612` 编译期门控，仅 `app_started`） | 隐私声明已覆盖（`PRIVACY.md:44-54`） | ✅ 允许，建议加退出开关（PIPL/GDPR 更稳） |

**结论：只有一件事挡路 —— InsightFace 权重不能进公开分发包。** 其余全部是"补一行声明/一个开关"级别的收尾。

## 1. 核心方案：权重剥离 + 官方渠道按需下载（推荐，立即可行）

复用项目已有的、已被合规审查确认的 **NVIDIA redist 模式**（`t_gpu_pack.rs`：从权利人官方端点下载 + 官方 manifest SHA-256 校验），把 InsightFace 权重从"随包捆绑"改成"首启引导 + 用户自担条款下载"：

1. **打包剥离**：`tauri.conf.json` resources 去掉 `det_10g/det_500m/w600k_mbf`；`CLIP` 模型维持现状（已是从上游按需下载）。
2. **按需下载**：新增 `t_model_pack.rs`（镜像 `t_gpu_pack.rs` 结构），下载源指向 **insightface 官方 GitHub Releases**（`https://github.com/deepinsight/insightface/releases/download/v0.7/buffalo_l.zip`、`buffalo_s.zip`），下载前弹一次**许可确认对话框**（展示 non-commercial research 条款原文 + 用户勾选同意），下载后 SHA-256 校验落盘到 `LAP_PROFILE_DIR` 下模型目录。
3. **法律性质**：应用不再"再分发"权重——每个用户直接从权利人（insightface）官方渠道获取并自行接受条款，与 `t_gpu_pack.rs` 的 NVIDIA 模式同构，是开源项目的通行做法。
4. **未下载时的降级**：功能入口显示"人脸索引需要下载模型包（约 160MB）"引导页；其余功能不受影响。

## 2. 随方案同步的收尾清单

| 编号 | 级别 | 事项 |
|---|---|---|
| D1 | P0 | 上述权重剥离 + `t_model_pack.rs` + 许可确认对话框 |
| D2 | P0 | **updater 端点改指向 fork 自己的 Release**：`tauri.conf.json:70-74` 现指向 `julyx10/lap/releases/latest` —— fork 用户会被"更新"到上游版本（功能冲突 + 让用户运行未经你验证的代码）。公开推送前必须改 |
| D3 | P0 | FFmpeg 源码提供义务：Release notes 附 gyan.dev 构建页与 `--enable-gpl` 配置说明（即 C4） |
| D4 | P1 | LGPL 重链接说明一行随 Release（C6）；LibRaw 许可分支显式声明（C5） |
| D5 | P1 | **Aptabase 退出开关**：设置页加"匿名使用统计"开关（默认开、一键关），并同步 `PRIVACY.md`。面向国内用户，PIPL 下"提供关闭途径"是更稳的做法 |
| D6 | P1 | `PRIVACY.md` 增补两段：① 模型包下载来源与条款确认流程；② **人脸特征属生物识别信息**的说明（本地处理、不入云端、GDPR/BIPA 场景提示用户自行注意所在法域） |
| D7 | P1 | 发布名称/标识与上游区分（fork 公开发布建议改名或明确标注 experimental fork，避免与上游 Lap 混淆、商标混淆）；`README.md` 已是 fork 声明，补一句分发说明 |
| D8 | P2 | 国内分发可达性：GitHub Releases 在国内可达性不稳，可加镜像下载通道（模型包支持多源回退，同 `t_gpu_pack.rs:17-34` 的 .com/.cn 双源模式） |
| D9 | P2 | 若走国内应用商店分发，需软著；走 GitHub/官网直接分发则无强制要求 |

## 3. 备选路线（不推荐作为首选，留作备案）

- **B 全 Apache-2.0 模型栈**：OpenCV Zoo 的 YuNet（检测）+ SFace（嵌入）可商用、可随包分发，无需下载环节；代价是识别精度显著低于当前 SCRFD+w600k 栈（SFace LFW 92.4 vs R50 99.8），与你"准确率优先"的诉求相悖。适合未来若要做**商业版**时切换。
- **C 向 insightface 申请授权**：`recognition-oss-pack@insightface.ai`（内嵌 README :9907）。流程慢、结果不确定，不阻塞发布；若将来商业变现再走。

## 4. 模型升级方案的合规联动

`2026-12-26-model-upgrade-plan.md` 中 AdaFace / antelopev2 权重**同为研究许可**，实施时一律走 §1 的按需下载模式（不进包），并在许可确认框里写明对应来源与条款。可商用备选（SFace/GhostFaceNet）已在方案 P-D 备注为低优先档。

## 5. 发布检查单（每次公开 Release 前跑一遍）

1. `resources/models/` 无 insightface 权重（`ls src-tauri/resources/models/` 应只剩 CLIP 相关，或已全剥离）
2. updater 端点 = fork 自己的 Release（`tauri.conf.json:70-74`）
3. Release notes 含：FFmpeg 构建来源与配置、模型包下载说明与条款确认、LGPL 重链接说明、Aptabase 退出开关说明
4. `THIRD_PARTY_NOTICES.txt` 与实际打包清单 diff 一致（C1/C2 已修，后续新增资产同步）
5. 出站 URL 全量枚举复核（合规报告 §5.1 方法）
