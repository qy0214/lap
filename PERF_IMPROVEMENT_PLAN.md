# Lap 实验性能模式：改进方案

> 状态：已实施　|　分支目标：`main`　|　适用于 fork 仓库 qy0214/lap
>
> 本方案**不假设任何特定硬件**。所有并发数、batch 尺寸、执行器（CPU/GPU）选择均由运行时探测决定，
> 在无 GPU、少核心、低内存机器上自动降级，并保证识别结果与原实现等价。

---

## 0. 设计原则

1. **硬件无关**：不做任何机型假设。一切参数来自运行时探测（CPU 逻辑核数、可用内存、GPU 能力）。
2. **自适应 + 优雅降级**：GPU 探测失败 → 回落 CPU 多 worker；worker 探测失败 → 回落单线程原行为。任何情况下应用不崩溃、不退化到不可用。
3. **结果等价可验收**：无论走哪条执行路径，embedding 与原实现对齐（余弦相似度 ≥ 0.99），聚类人数偏差 ≤ 2%。性能改造不允许改变识别质量。
4. **可开关、可回退**：新增设置项（默认"自动"），可手动锁定旧行为；每个阶段独立 feature/开关。
5. **先小样本后全量**：每项改造先跑内置基准（数百~数千张样本），拿到相对基线的实测数据后再全量启用。

---

## 1. 现状基线（代码事实，2026-12 核实）

| 环节 | 现状 | 瓶颈定位 |
|---|---|---|
| 缩略图生成（JPEG） | `t_image.rs:507` 已用 libjpeg-turbo 降采样解码（自动 1/8、1/4、1/2） | ✅ 解码路径已最优 |
| 缩略图后台并发 | `t_sqlite.rs:43` `MAX_BACKGROUND_THUMB_GENERATIONS = 4` 写死 | 多核机器吃不满 |
| 前端缩略图调度 | `thumbnailScheduler.js` `concurrency = 4, batchSize = 4` 写死 | 同上 |
| 非 JPEG 格式首建 | HEIC/PNG/JXL/视频走解码器全尺寸输出（这些格式无缩放解码概念） | 解码无法跳过，只能靠并发与流水线 |
| 人脸索引并行度 | `t_face.rs`：`FaceState(Arc<Mutex<FaceEngine>>)` 全局单实例，图片间单线程串行 | **最大瓶颈** |
| 人脸推理执行器 | ONNX Runtime 默认 CPU EP，`with_intra_threads(4)`；`Cargo.toml` 无 cuda/directml/coreml | GPU 完全未启用 |
| 人脸原图回退路径 | `image::open`（zune-jpeg）全尺寸解码后 letterbox 到 640 | 高像素原图浪费 90%+ 解码 |
| 人脸缩略图复用 | 优先用库内缩略图字节（512px），无缩略图才读原图 | ✅ 已有 |
| DB 写入 | 每张图逐条 `mark_scanned` + 逐条 `add face`（单条事务） | 可批量化 |
| SQLite 配置 | WAL + `synchronous=NORMAL` + foreign_keys | ✅ 已配好 |
| 聚类 | Chinese Whispers + Top-K(80) 修剪，CPU 秒级~分钟级 | 不是瓶颈，不动 |

---

## 2. 改进项

### P0 浏览与缩略图吞吐（无新依赖，低风险，人人受益）

**P0-1 后台缩略图并发自适应**
- 位置：`t_sqlite.rs` `MAX_BACKGROUND_THUMB_GENERATIONS`。
- 公式：`permits = clamp(logical_cores - 2, 2, 16)`，再受内存约束 `min(permits, free_mem_gb / 2)`。
  - 例：4 核 8GB → 2；12 核 16GB → 10；24 核 64GB → 16（封顶）。
- 兼容：新增设置项"缩略图生成并发：自动 / 1 / 4 / 8 / 16"，默认自动。

**P0-2 前端调度并发自适应**
- 位置：`thumbnailScheduler.js`。
- 后端新增 `device_profile` 命令（返回 `logical_cores / mem_gb / gpu_ep`），前端据此设置 `concurrency`（同 P0-1 公式），`batchSize` 保持 4~8。
- 滚动丢弃/优先级逻辑不变（现有设计已很好）。

**P0-3 人脸索引原图回退路径改用降采样解码**
- 位置：`t_face.rs` 的 `process_image`（`image::open` 分支）。
- 改法：JPEG 原图改走 `t_jpeg::decode_rgb8_scaled`（已有模块，需扩展一个"按目标尺寸取最优 scale"的现有入口即可复用），目标 ≈ 640px（检测输入上限）。
  - 50MP 原图：全尺寸解码 ~150MB 内存 / 数百 ms → 1/8 解码 ~2MB / 数十 ms。
- HEIC/RAW 等格式保持现状（RAW 本就优先内嵌预览）。
- 附带收益：这是对低内存笔记本最友好的一项——解码峰值内存直接砍两个数量级。

**P0-4 人脸索引 DB 写入批量化**
- 位置：`t_face.rs` 索引循环。
- 改法：`mark_scanned` 与 `add face` 攒批（每 32 张或 500ms 一个事务提交）。
- 一致性：崩溃时最多丢最后一批的"已扫描"标记，重新扫描幂等，不破坏断点续跑语义。

**预期收益（相对自身基线）**：缩略图首建吞吐 ×2~4（核越多越高）；人脸索引 CPU 阶段解码耗时 -80%+。

---

### P1 人脸索引 CPU 并行化（核心架构改造，无新依赖，所有用户受益）

**P1-1 引擎从"单实例 + Mutex"改为 worker 池**
- 现状：`FaceState(Arc<Mutex<FaceEngine>>)`，20 线程机器只用 4 线程。
- 改法：
  ```
  FaceWorkerPool {
      workers: N × (FaceEngine 独立实例 + 任务通道接收端)
  }
  ```
  - 每个 worker 独立 `Session`（ONNX 会话不跨线程共享，各持一份）；
  - 任务 = `(file_id, 图像字节或路径, 原始宽高)`；结果回传主线程写库。
- worker 数自适应：`N = max(2, min(logical_cores / 2, 12))`；每 worker `intra_threads = max(1, logical_cores / N)`，保证 `N × intra ≤ logical_cores`。
  - （2026-12-13 实测修订：并发扫描显示「更多 worker + 每 worker 1 线程」明显更快，故实现改为 `N = clamp(0.8 × 核数, 2, 16)`、按内存封顶，`intra = 核数 / N`；数据见第 6 节。）
  - 例：4 核 → N=2×2；12 核 → N=6×2；24 核 → N=12×2（封顶 12，防内存膨胀）。

**P1-2 阶段化流水线**
```
[IO 取件线程 ×1] → 有界队列(64) → [预处理线程 ×N/2：解码+letterbox+归一化]
                                → 有界队列(N×2) → [推理 worker ×N] → 结果通道 → [写库线程 ×1]
```
- 队列有界：天然限流，防 OOM；
- 解码与推理重叠，GPU/CPU 双侧都不空转。

**P1-3 内存预算护栏**
- 解码峰值 = worker 相关。P0-3 落地后单张峰值 ≤ 8MB，N=12 时 ≈ 100MB，安全；
- 保留检查：`free_mem < 1GB` 时 worker 数减半（启动时一次性探测即可，不做运行时抖动调节）。

**P1-4 取消 / 断点 / 进度语义保持**
- 取消：任务通道关闭 + 每个 worker 在每次推理前查 token，已入队任务快速丢弃；取消响应 < 1s；
- 断点续跑：`mark_scanned` 语义、`get_unprocessed_image_files` 查询完全不变；
- 进度事件：合并为每 500ms 或每 50 张发一次（原来是每 10 张），减少 IPC 压力，UI 显示不变。

**预期收益（相对自身基线）**：CPU 路径 ×3~6（随核数）；小库（<1 万张）从"分钟级"进"秒级"。

---

### P2 GPU 推理（可选增强，运行时探测，无卡用户零影响）

**P2-1 编译与分发策略（关键决策）**
- 采用 `ort` 的 `load-dynamic` 模式：主程序只带 CPU 的 onnxruntime，**运行时按需加载 EP 库**：
  - Windows：探测 DirectML（系统自带 `DirectML.dll`，Win10/11 免安装）→ 可用则启用；
  - NVIDIA：检测到 CUDA/cuDNN 运行库（或随"GPU 加速包"提供）→ 启用 CUDA EP；
  - macOS：CoreML EP（系统内建）；
  - 全部探测失败 → CPU worker 池（P1 行为）。
- 可选"GPU 加速包"：Release 附带 zip（对应平台的 `onnxruntime_providers_*.dll` 等），项目已有 `download_models.ps1` 脚本模式，照搬即可；主程序体积不变，无卡用户零负担。
- 备选（若 load-dynamic 验证不顺利）：cargo feature `gpu-cuda` / `gpu-directml` 双构建发布。**先做 spike 验证再定**。

**P2-2 推理改造**
- EP 注册顺序：`CUDA → DirectML → CoreML → (默认 CPU)`，逐个 `try_register`，失败静默降级；
- **batch 推理**：检测（640×640）与嵌入（112×112）都改为 batch 输入；
  - `batch = clamp(显存 GB × 4, 4, 32)`（检测网络每 batch 显存开销小，经验值区间内自适应）；
- GPU 侧 1~2 个推理 worker 足够，CPU 预处理流水线（P1-2）照常供料。

**P2-3 显存与降级护栏**
- 启动推理前查询可用显存：< 2GB → 不启用 GPU；运行中 OOM/EP 错误 → 该会话永久回落 CPU，标记设置页提示；
- 笔记本双显卡：按平台默认适配器即可，不主动选独立显卡（避免唤醒独显烧电），设置里可强制切换。

**P2-4 设置与可见性**
- 设置 → AI：`加速方式：自动 / 仅 CPU / 强制 GPU(若可用)`；显示当前生效 EP 与探测到的设备名；
- 人脸索引进度面板显示吞吐（张/秒），方便用户自证提升。

**预期收益（相对自身基线）**：有可用 GPU 的机器，在 P1 之上再 ×2~5；无 GPU 机器零变化。

---

### P3 基准与等价性验证（每项改造的准入门禁）

**P3-1 内置基准模式（一次性开发，长期复用）**
- 命令/入口：设置 → 高级 → "运行性能基准"，或 CLI `lap bench`；
- 样本集：从当前库分层抽样生成 manifest（JPEG/HEIC/RAW/视频 × 有脸/无脸，各 ≥ 100 张，总量默认 1000，可调）；
- 输出 JSON 报告：每阶段耗时（取件/解码/预处理/推理/写库）、总吞吐（张/秒）、内存峰值、EP 名称；
- 对比：同一台机器跑"改造前（关闭开关）/ 改造后"，报告自动给出倍数。

**P3-2 等价性验收（硬门槛，全部满足才算通过）**
| 指标 | 阈值 |
|---|---|
| embedding 与原实现对齐（同图同人余弦相似度） | ≥ 0.99 |
| bbox 偏差（batch/GPU vs 原单发 CPU，IoU） | ≥ 0.98 |
| 聚类人数（Person 数） | 偏差 ≤ 2% |
| 断点续跑 | 重跑零重复、零遗漏 |
| 取消响应 | < 1s |
| 内存峰值 | ≤ 基线 1.5× |
| 无 GPU 机器全功能回归 | 不变 |

**P3-3 平台冒烟**：Windows（有卡/无卡两台）、macOS（CoreML 开/关）、Linux（纯 CPU）各跑一轮 bench + 一轮完整人脸索引。

---

## 3. 实施顺序与分支

| 里程碑 | 内容 | 预估 | 交付 |
|---|---|---|---|
| M1 | P0 全部（并发自适应 + 解码路径 + 批量写库） | 1~2 天 | PR #1 + bench 报告 |
| M2 | P1（worker 池 + 流水线 + 护栏） | 3~5 天 | PR #2 + bench 报告 + 等价性报告 |
| M3 | P2（EP 探测 spike → batch 推理 → 加速包脚本 → 设置 UI） | 3~5 天 | PR #3 + 有卡机器报告 |
| M4 | 文档（README 性能章节、bench 使用说明）与发布 | 1 天 | PR #4 |

- 每个里程碑独立 PR、独立开关、独立回退路径；
- `feat/perf` 单分支推进，bench 数据（JSON）随 PR 附带，评审可复现。

## 4. 风险清单

| 风险 | 缓解 |
|---|---|
| `ort` rc.10 的 load-dynamic EP 兼容性未知 | M3 先做 spike；不通则退回双构建发布 |
| `t_jpeg` 现有接口仅支持文件路径解码，内存源 + scaled 需扩展 | turbojpeg API 支持 buffer 输入（tj3），改动局部 |
| batch 推理引入的浮点差异影响聚类 | P3-2 硬门槛把关；超阈值则 batch=1 + 仅并行化 |
| worker 池崩溃面变大 | 每个 worker panic 被 catch → 该文件标记跳过，池不死 |
| 前端并发调大后 IPC 压力 | 缩略图走 thumb:// 协议不经 IPC 正文；进度事件已合并 |
| 高并发在机械盘上反而变慢 | P0-1 公式含内存约束；文档提示 HDD 用户选低并发 |

## 5. 明确不做的事

- 不改聚类算法与阈值语义（识别质量零妥协）；
- 不做云端/混合计算（项目本地优先原则）；
- 不为 benchmark 引入重型依赖（rayon 可选，优先 std + 现有 tokio 设施）；
- 不动视频缩略图与地图等非瓶颈路径。

## 6. 实施状态（代码核实，2026-12-13）

| 方案项 | 状态 | 落地位置 / 说明 |
|---|---|---|
| P0-1 后台缩略图并发自适应 | ✅ 完成 | `t_sqlite::background_thumb_generation_limit()`：`clamp(核数-2, 2, 16)`，并按可用内存封顶（每 2GB 一个 permit） |
| P0-2 前端调度并发自适应 + device_profile | ✅ 完成 | `get_device_profile` 返回核数、可用内存、缩略图预算、人脸 worker 数与生效 EP；前端取两者较小值 |
| P0-3 原图回退降采样解码 | ✅ 完成 | `load_for_face_analysis` → `t_jpeg::decode_rgb8_scaled(640)` |
| P0-4 人脸写库批量化 | ✅ 完成 | `flush_pending_face_writes`：每 32 张一个事务 |
| P1-1 worker 池替代单实例锁 | ✅ 完成 | `TaskQueue` + N 个独立 ONNX 会话 worker；worker 数按 `0.8×核数`（2~16）并经内存封顶，每 worker 1 个 intra-op 线程 |
| P1-2 阶段化流水线 | ✅ 已用实测否决 | 阶段耗时实测：解码仅占 2.4%，加解码阶段只增加复杂度；生产/消费分离 + 有界队列已让 IO 与计算重叠 |
| P1-3 内存预算护栏 | ✅ 完成 | worker 数按可用内存封顶（每 256MB 一个），可用内存 < 1GB 时再减半（Windows `GlobalMemoryStatusEx` / Linux `/proc/meminfo`） |
| P1-4 取消 / 断点 / 进度语义 | ✅ 完成 | 取消每张检查；断点查询不变；进度合并为 50 张或 500ms，并带 `processed_per_sec` |
| P2-1 EP 加载策略 | ⚠️ 部分 | DirectML 按 provider 注册 + 真实输入计时探测（未采用 load-dynamic 分包）；CUDA / CoreML 未做 |
| P2-2 batch 推理 | ❌ 检测不可行 / 嵌入收益低 | 检测模型输入 `[1,3,-1,-1]` batch 固定为 1；嵌入模型支持 batch 但只占 30% 耗时且输入仅 112×112，CPU 上收益很小，GPU 才有意义 |
| P2-3 显存与降级护栏 | ⚠️ 部分 | 未做显存查询；用真实输入计时探测 + 运行期推理失败后永久回落 CPU 覆盖可检测的故障 |
| P2-4 设置与可见性 | ✅ 完成 | 设置 →「加速方式：自动 / 仅 CPU / GPU」+ 上次生效路径与 worker 数 + 索引进度显示「张/秒」 |
| P3-1 内置基准 | ✅ 完成 | `lap bench --dir --n --accel --workers --models --out`，JSON 含耗时、阶段耗时、吞吐、峰值内存、EP、模型输入形状、等价性 |
| P3-2 等价性验收 | ✅ 完成（可测部分） | 300 张样本：人脸数 194=194、全匹配、bbox IoU 1.0、embedding 余弦 1.0；聚类在输入与阈值相同时确定性一致 |
| P3-3 平台冒烟 | ⚠️ Windows 已测 + CI 补位 | 本机（20 核 / 混合显卡）已跑；新增 `ci-tests.yml` 在 Linux/macOS/Windows 上跑单元测试与前端测试（非阻塞信息性） |
| 每里程碑独立 PR | ⚠️ 改为单分支 | 全部提交进入同一分支后合并到 `main`，远端只保留 `main` |
| 上游同步 | ✅ 完成（0.0.1） | 取消快照式 fork：本地 17 个提交已 rebase 到上游 `main@7e658409` 之上，落后 0 个提交；`upstream` remote 设为只读（禁止推送），不向上游提 PR |
| 版本与产物 | ✅ 完成（0.0.1） | 产品名 `LAP Performance Experiment`、版本 `0.0.x` 迭代；MSI `LAP Performance Experiment_0.0.1_x64_en-US.msi` 已构建并通过 VC++ 运行时前置校验；绿色免安装包由 `scripts/make_portable_windows.ps1` 生成 `LAP-Performance-Experiment-0.0.1-win-x64-portable.zip`；可执行文件仍为 `Lap.exe`（`mainBinaryName`） |
| 平台范围 | ✅ 只看 Windows | CI 三个工作流（测试 / 构建 / 发布）全部改为 Windows-only，只产出 MSI 与绿色包；macOS/Linux 不构建、不适配 |

实测数据（本机 20 核，debug 构建）：

- 并发扫描（150 张）：2/4/6/8/10/12/16/20/24/32 workers → 0.59x / 1.28x / 1.93x / 2.70x / 2.49x / 3.28x / 3.42x / 3.19x / 2.95x / 2.83x；结论是「多 worker + 每 worker 1 线程」最优，拐点在 0.8×核数。
- 默认规则（300 张）：16 workers × 1 线程，debug 串行 17.7ms/张 → 4.6ms/张（**3.86x**）；release 串行 14.9ms/张 → 4.3ms/张（**3.50x**）；两次均人脸 194=194、IoU 1.0、余弦 1.0，峰值内存 ≈942MB。
- 阶段占比：解码 2–10% / 检测 57–67% / 嵌入 30–34%。
- DirectML 探测：CPU 32.5ms、最佳 DML 设备 19.5ms，未达 2x 阈值，自动保持 CPU 模式。
- release 构建产物已验证：`Lap.exe bench` 可写出 JSON 报告（Windows GUI 子系统下自动附着父控制台，并额外写 `CONOUT$`；脚本化请用 `--out` 或 `Start-Process -Wait`）。
- 发布产物已验证：`tauri build --bundles msi` 生成 `Lap_0.4.1_x64_en-US.msi`（218MB），并通过 `scripts/test_windows_msi_runtime.ps1` 的 VC++ 运行时前置检查（14.40.33810.0）。
