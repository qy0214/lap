# GPU 加速改造强化方案（v1，2026-12-14）

> 目标：让独立显卡**真正**参与计算、可被观测、失败可回退，并且只在能带来收益的负载上使用。
> 本文所有"现状"结论都来自本仓库的实测（命令与日志可复现），不是推测。

---

## 0. 结论摘要

1. **当前 DirectML 路径不可用**：在 ort 2.0.0-rc.10（封装 ONNX Runtime 1.22）上，DML EP 注册成功但
   **不产生任何 GPU 设备**——独显显存/占用全程 0，且计时与 CPU 几乎一致；启用 `directml` feature 后，
   DML 会话创建直接 **崩溃（0xC0000005）**。
2. **不是模型问题**：人脸检测模型只有 2.4 MB、batch=1，即便 GPU 可用收益也接近 0；真正吃 GPU 的是
   **批量负载**（图像搜索的 CLIP 编码器，85 MB，可 batch）。
3. **推荐路线**：先升级 `ort` 到 **2.0.0-rc.15（ONNX Runtime 1.31）** 复验 DirectML；仍不可用则走
   **CUDA EP 可选加速包**（NVIDIA 专用，显式绑定设备）；GPU 计算的落点改为**图像搜索批量推理**，
   人脸检测继续用已调优的 CPU 池（现 3.9x）。
4. **工程护栏**：EP 探测必须放进**子进程**（崩溃只死子进程）、加速包按需下载、回退链
   TRT → CUDA → DML → CPU、等价性门禁进 CI。

---

## 1. 实测证据链（现状核查）

| # | 实验 | 方法 | 结果 | 结论 |
|---|---|---|---|---|
| 1 | 独显是否被用 | 锁 device 1（RTX 3060）跑 300 张，1s 间隔采样 `nvidia-smi` | 40 次采样全为 **0 MiB / 0%** | 独显从未工作 |
| 2 | 进程是否分配 GPU 内存 | Windows `\GPU Process Memory(*)\Local/Shared Usage` | Lap.exe **无任何实例** | 进程未创建 GPU 资源 |
| 3 | Windows 图形首选项 | 写 `HKCU\...\DirectX\UserGpuPreferences` = `GpuPreference=2`（等价于"高性能"） | DXGI 顺序变化（#0 = 3060），但显存仍 0 | 首选项生效但不足以改变 EP 行为 |
| 4 | 锁定真实 3060（device 0） | 同上，`bench --accel gpu` | 36.8 ms vs CPU 42.2 ms，显存 0 | `device_id` 无可观测效果 |
| 5 | GPU 友好负载对照 | CLIP 视觉编码器 85 MB，batch 8×224×224 | CPU 107–155 ms；DML 87–108 ms（device 0/1 几乎一致） | EP 有算力提升，但仍无独显占用 → 落在默认适配器（核显） |
| 6 | 启用 `directml` feature（链接 D3D12/DirectML） | `cargo test dml_vs_cpu_heavy_model` | DML 会话创建 **0xC0000005 崩溃** | rc.10 + 本机组合下 DML 路径不可用 |
| 7 | 构建差异敏感性 | 实验 5 与 6 的 CPU 基线 | 107–155 ms vs 57–63 ms | **ORT 构建形态显著影响性能，基准必须固定构建** |

补充事实（版本核查，crates.io 一手数据）：

- `ort` 最新为 **2.0.0-rc.15（2026-10-19，封装 ONNX Runtime 1.31）**；我们在 **rc.10（2025-06-01，ORT 1.22）**。
- `directml` 是 ort 的独立 feature（`directml = ["ort-sys/directml"]`），负责链接 `D3D12` + `DirectML`；
  未启用时 EP 仅"注册"，不会真正建 GPU 设备——与我们观察一致。
- 官方文档明确：DirectML EP 在**输入尺寸动态**时性能差，建议配合 `with_dimension_override`；
  我们的检测模型输入是 `[1,3,-1,-1]`（H/W 动态），本身就不利于 DML。

---

## 1.5 M2 结论：DirectML 在本机不可用；CUDA 只差运行库

用**官方** ONNX Runtime（非本项目的 ort 封装）做对照，排除"我们代码写错"的可能：

| 对照组 | 运行时 | 结果 |
|---|---|---|
| CPU | onnxruntime 1.24.4 | 正常，CLIP batch8 = 56–60 ms |
| DirectML（device 0 / 1） | onnxruntime-directml 1.24.4 | 请求 DML 后 `get_providers()` 返回 **`['CPUExecutionProvider']`** → DML 未挂载；换一种调用姿势直接 **0xC0000005 崩溃**（Windows 事件日志指向 `onnxruntime_pybind11_state.pyd`） |
| CUDA（device 0） | onnxruntime-gpu 1.32.0 | `Error loading onnxruntime_providers_cuda.dll which depends on cublasLt64_13.dll which is missing (Error 126)`；`Failed to create CUDAExecutionProvider. Require cuDNN 9.* and CUDA 13.*` |

**结论**

1. DirectML 在这台机器（Intel Iris Xe + RTX 3060 混合显卡）上是**运行环境级不可用**：官网运行时同样挂不上/崩溃，
   与本项目的 ort 版本、模型、代码无关。DirectML 路线在本机**判定放弃**（保留为其它机器的兜底）。
2. CUDA 路线**只缺运行库**（CUDA 13 + cuDNN 9），不是硬件或驱动问题——这直接验证了 M3 的可行性。
3. 探测判据必须升级：**看"EP 是否真的挂载"而不是看计时**。官方 ORT 会通过 `get_providers()` 直接告诉你；
   我们的 ort rc.10 不暴露该接口，因此 M1 必须改为"子进程 + 显存增长/日志判据"。

---

## 2. 目标与验收标准

| 编号 | 目标 | 验收指标（硬门槛） |
|---|---|---|
| G1 | 独显确实被占用 | 索引期间 `nvidia-smi` 显存 ≥ 300 MB 且 utilization > 0 持续 ≥ 10 s；`GPU Process Memory` 出现本进程实例 |
| G2 | 结果等价 | 人脸数一致、bbox IoU ≥ 0.98、embedding 余弦 ≥ 0.99、聚类人数偏差 ≤ 2%（bench 已有前四项） |
| G3 | 吞吐不回退 | 人脸索引 ≥ 3.9x（现状）；图像搜索索引 ≥ 1.5x（目标 2–4x） |
| G4 | 包体可控 | 主安装包增量 ≤ 5 MB；GPU 运行库走**可选加速包**（按需下载，落地到用户目录） |
| G5 | 崩溃安全 | 任一 EP 初始化失败/崩溃都不得影响主程序：探测在子进程，失败即回退 CPU 并提示 |
| G6 | 可观测 | 设置页显示：适配器名、显存、生效 EP、实测吞吐；日志含 EP 初始化结果 |

---

## 3. 技术路线对比

| 路线 | 能否真正用独显 | 代价 | 风险 | 建议 |
|---|---|---|---|---|
| **A. ort 升级 rc.15（ORT 1.31）+ DirectML** | 待验证（新版可能修复 device_id/稳定性） | 升级依赖 + 回归测试，1–2 天 | ORT 1.31 与 Tauri/onnx 模型兼容性；DML 仍可能不可用 | **先做**，成本最低 |
| **B. CUDA EP（NVIDIA 专用）** | ✅ 显式绑定 NVIDIA 设备 | 加速包 ~200 MB ORT + CUDA 12/cuDNN 9 运行库 2–3 GB | 用户环境差异、驱动版本 | **A 失败即做** |
| C. TensorRT EP | ✅ 最快 | 运行库更重，构建复杂 | 首次引擎构建慢、版本耦合 | B 稳定后再评估 |
| D. DirectML（保持现状） | ❌（本机不可用） | 0 | 继续误导用户 | 仅作兜底 |
| E. OpenVINO EP（Intel 核显） | 用核显而非独显 | 中等 | 只对 Intel 有意义 | 可选，优先级低 |

---

## 4. 分阶段实施（里程碑）

### M1 执行器抽象 + 子进程探测（1–2 天，必做前置）

- 新增 `t_ep.rs`：
  - `enum EpKind { Cpu, DirectMl, Cuda, TensorRt }`
  - `struct EpProbe { kind, device_id, adapter, vram_mb, latency_ms, ok, reason }`
- 新增隐藏子命令：`Lap.exe ep-probe --ep directml --device 0 --json` —— **在独立进程里**建会话、跑一次
  真实输入、报告耗时与显存变化（父进程用 `GPU Process Memory` 或 `nvidia-smi` 观测）。
  **任何崩溃（如本次 0xC0000005）只死子进程**，父进程解析 stderr/退出码后决定回退。
- 设置页新增"加速方式：自动 / 仅 CPU / DirectML / CUDA（若可用）"，并展示探测结果与适配器名。
- 删除现有"盲测 device 0..4 取最快"的逻辑（已被证明会被无效 id 欺骗）。

### M2 ort 升级与 DirectML 复验（1–2 天）

- 升到 `ort = "2.0.0-rc.15"`，启用 `directml` feature，用 M1 的探测跑 3 组：
  `nvidia-smi` 占用、CLIP batch8 吞吐、检测模型 640 单张吞吐。
- 判定：
  - 独显被占用且 CLIP 有 ≥1.5x → 保留 DML 作为默认 GPU 路径，进入 M4。
  - 仍无占用或崩溃 → DML 降级为"实验性、默认关闭"，进入 M3。

### M3 CUDA 加速包（3–5 天）

- 主程序：`ort` 用 `load-dynamic`，默认只带 CPU 运行库。
- 加速包：`lap-cuda-pack-win-x64.zip`（onnxruntime_gpu + providers_cuda + cudnn/cublas 精简集），
  下载到 `%LOCALAPPDATA%\com.julyx10.lap\ep\cuda\`，校验 SHA-256 后生效。
- 探测/回退链：`TensorRT? → CUDA → DirectML → CPU`，每级做一次真实推理健康检查。
- 设置页显示：CUDA 版本、驱动版本、显存、选中 device。

### M4 GPU 落点转向图像搜索（3–5 天，收益最大）

- 对 `vision_model.onnx` 做**批推理**：`vision_encode_batch(&[preprocessed], batch=8..32)`。
- 索引流程改为攒批（`target_batch` + `max_wait_ms`），显存不足时自动降 batch。
- 门禁：同一批图的 embedding 与逐张 CPU 结果余弦 ≥ 0.999；检索 Top-10 命中率不下降。
- 预期：建索引从 CPU 的数十分钟级显著缩短，且**独显显存/占用可见**（这才是用户能感知的"用上了"）。

### M5 检测模型批推理（3–5 天，需模型工具链）

- 重导出 `det_500m.onnx` 为动态 batch（`onnx` 工具链 + 校验输出一致性）。
- `detect_faces_batch(&[Image])`，batch 4–16；带"batch=1 回退"开关。
- 门禁：IoU ≥ 0.98、人脸数一致。

### M6 模型替换评估（2–3 天，可选）

| 用途 | 现模型 | 候选 | 说明 |
|---|---|---|---|
| 检测 | SCRFD-500MF (2.4 MB) | SCRFD-10GF / RetinaFace-R50 / YOLOv8n-face | 大模型 GPU 才划算；CPU 侧会变慢，需按机器自动选型 |
| 嵌入 | MobileFaceNet (13 MB) | ArcFace R50/R100 | 质量更好、批量友好；聚类阈值需重标定 |
| 图像搜索 | CLIP ViT-B/32（现状） | 不变 | 已是最适合 GPU 的负载 |

### M7 打包、签名与发布（2 天）

- 主包保持 MSI + 绿色包；CUDA 加速包单独发布（可选下载，README 说明）。
- 代码签名（如拿到证书）：MSI/exe 签名，消除 SmartScreen 警告。

---

## 5. 关键实现细节

1. **探测隔离**：子进程退出码 `0xC0000005`、超时（>30s）、显存无增长 → 一律判定该 EP 不可用。
2. **显存护栏**：用 DXGI `QueryVideoMemoryInfo` 取当前 Budget，`batch = clamp(budget_mb / per_item_mb, 1, 32)`。
3. **数值等价**：GPU/批量路径必须与 CPU 单张路径比对（已有 bench 门禁），超阈值自动回退。
4. **Optimus**：启动时读适配器表并写入 `UserGpuPreferences`（已验证可写），保证独显优先；日志记录实测适配器。
5. **失败可见**：所有 EP 失败写 `ep_probe.json`（时间、EP、设备、错误），设置页可导出，便于用户反馈。
6. **不做的事**：不改聚类算法；不做云端；不为 GPU 引入 Python 运行时（用 ORT 的 EP 即可）。

---

## 6. 风险与对策

| 风险 | 影响 | 对策 |
|---|---|---|
| rc.15 仍未修 DML | A 路线失败 | 直接转 M3（CUDA），DML 标"实验性" |
| DML/CUDA 初始化崩溃 | 应用闪退 | 子进程探测 + 主进程永不直接建 GPU 会话（先探测后使用） |
| CUDA 运行库缺失/版本不符 | 加速不可用 | 加速包内置精简运行库 + 启动自检 + 明确提示 |
| 批推理数值漂移 | 识别质量下降 | 硬门禁（IoU/余弦）+ batch=1 回退开关 |
| 大模型在 CPU 上更慢 | 无卡机器变差 | 按 `EP × 机器` 自动选模型档位（小模型 CPU / 大模型 GPU） |
| 加速包体积/带宽 | 下载失败 | 断点续传（已有 download_resume 测试）+ 校验 + 镜像 |

---

## 7. 工作量估算

| 里程碑 | 人日 | 交付物 |
|---|---|---|
| M1 执行器抽象 + 子进程探测 | 1–2 | 代码 + 设置项 + 探测报告 |
| M2 ort 升级复验 | 1–2 | 结论文档 + bench 数据 |
| M3 CUDA 加速包 | 3–5 | 加速包 + 下载器 + 回退链 |
| M4 CLIP 批量 GPU | 3–5 | 索引提速 + 独显可见 |
| M5 检测批推理 | 3–5 | 动态 batch 模型 + 门禁 |
| M6 模型替换 | 2–3 | 选型报告 + 阈值标定 |
| M7 打包签名 | 2 | 签名产物 + 文档 |
| **合计** | **15–24 人日** | |

---

## 8. 验收清单（逐条勾选）

- [ ] 探测子进程能区分"注册成功但无 GPU"与"真实 GPU 执行"（用显存增长 + 计时双判据）
- [ ] 任一 EP 崩溃都不影响主程序（人为注入崩溃用例）
- [ ] 独显索引期间 `nvidia-smi` 显存 ≥ 300 MB、utilization > 0
- [ ] CLIP 批量路径吞吐 ≥ 1.5x，embedding 余弦 ≥ 0.999
- [ ] 人脸索引不回退（≥ 3.9x），等价性门禁全绿
- [ ] 设置页可显示/切换 EP，并给出适配器名与显存
- [ ] 主安装包增量 ≤ 5 MB；加速包可独立下载、校验、卸载
- [ ] `lap bench` 支持 `--ep` 选择并输出各 EP 对照
