# 公开发布合规检查单（每次 Release 前逐条执行）

> 依据 `docs/compliance-audit-2026-12-26.md`（取证）与
> `docs/superpowers/specs/2026-12-26-public-distribution-compliance-plan.md`（方案）。
> 本文件是发布时的硬门槛清单；合规审查报告是长期事实载体。

## 1. 打包内容（硬门槛）

- [ ] `ls src-tauri/resources/models/` **不含** `det_10g.onnx`、`det_500m.onnx`、`w600k_mbf.onnx`（InsightFace 权重禁止进公开包）。应只剩 `text_model.onnx`、`vision_model.onnx`、`tokenizer.json`（上游 lap-binaries 自有分发）。
- [ ] 人脸功能在无权重包上的行为：首次进入人脸索引触发官方渠道下载引导 + 许可确认框（`t_model_pack`），拒绝则功能入口停用、其余功能正常。
- [ ] 生成包后抽查：安装包/便携包内 `models/` 目录内容与上面一致。

## 2. 更新通道

- [ ] `src-tauri/tauri.conf.json` updater endpoint 指向 fork 仓库（`qy0214/lap`），**不是**上游 `julyx10/lap`。
- [ ] ⚠️ `pubkey` 当前仍是上游 minisign 公钥：**首次发布前必须生成 fork 自己的签名密钥对**（`pnpm tauri signer generate -w <私钥路径>`），把公钥替换进 `tauri.conf.json`，私钥存入 CI secret。在此之前 updater 会拒绝一切签名（fail-safe：不会装到错误更新，但也装不了 fork 更新）。
- [ ] latest.json 与安装包用同一把 fork 私钥签名。

## 3. 源码提供义务（GPL-3.0 §6）

- [ ] Release notes 附 FFmpeg 说明：Windows 包为 gyan.dev 8.1 essentials 构建（`--enable-gpl --enable-version3`，含 libx264/libx265/libxvid），源码获取指向 https://www.gyan.dev/ffmpeg/builds/ 与 https://ffmpeg.org/download.html 。
- [ ] Release notes 一句话声明："Complete corresponding source: https://github.com/qy0214/lap （含 src-tauri/third_party 子模块与构建脚本）。"
- [ ] 子模块指针（libheif/libde265/LibRaw/libjpeg-turbo）随发布 tag 一致，`git submodule status` 干净。

## 4. 第三方声明同步

- [ ] `THIRD_PARTY_NOTICES.txt` 与实际打包资产 diff 一致（新增依赖/模型/图标必须同步）。
- [ ] InsightFace 条目保持"non-commercial research only + 不随包再分发"口径（C1 已修）。
- [ ] FFmpeg 条目区分 Windows（gyan GPL 构建）/ macOS 构建许可（C2 已修）。
- [ ] LibRaw 条目保持 LGPL-2.1 选择声明（C5 已修）；libheif/libde265 保持静态链接重链接说明（C6 已修）。

## 5. 隐私与网络行为

- [ ] `PRIVACY.md` 与实际行为一致：出站 URL 仅更新检查 / 模型下载 / NVIDIA redist / vc_redist（见合规报告 §5.1）。
- [ ] Aptabase：仅 `app_started` 一个事件、无载荷；设置页开关（`get/set_analytics_enabled`）生效——关掉后 `lib.rs` 不发事件。
- [ ] 模型包下载前许可确认框展示条款并要求显式同意（`accepted_license=true` 才开始下载）。

## 6. 验证命令

```powershell
# 打包清单抽查（重量级：解包 nsis/便携 zip 后核对 models/）
ls src-tauri/resources/models/

# 出站 URL 枚举（无新增遥测）
grep -rnoE "https://[^\"']+" src-tauri/src --include="*.rs" | sort -u

# updater 端点
grep -n "endpoints" -A2 src-tauri/tauri.conf.json
```
