# 人脸聚类的 GPU / 多线程计算层设计

- 日期：2026-12-25
- 状态：待评审
- 关联：`PROJECT_STATUS.md` §9（人脸聚类三阶段）、`AUDIT_REPORT.md` §11
- 本机实测环境：RTX 3060 Laptop GPU (6 GB) + 已安装的 CUDA 加速包（ONNX Runtime GPU 版 + cuDNN 9 + CUDA 12.4）

---

## 1. 目标

人脸聚类的密集相似度计算必须**吃满独立显卡**，同时**多线程跑满 CPU**；但本机硬件只是参考实现，软件要分发给**任意硬件基础**的用户（无独显、核显、无 CUDA、老 CPU、显存很小）。

三条硬约束：

1. **不假设硬件**：运行时探测，不做编译期硬件假设。
2. **永不崩**：任何 GPU 路径失败都必须无声降级到 CPU，并留下可见记录。
3. **不牺牲可复现性**：离线评测与门禁必须跑 CPU 精确路径，GPU 的近似值不得进入门禁数字。

## 2. 现状（已核对代码）

- 聚类链路全部在 CPU：kNN 建图（`hnsw_rs` 0.3.4）、阈值校准采样（`collect_best_neighbor_sims`，O(512×N) 精确余弦）、中文 whispers、质心二次合并。
- GPU 只用于**检测/嵌入推理**（`t_face.rs` 的 ORT session + execution provider）。聚类阶段显卡完全闲置。
- 已有可复用基础设施：`t_ort.rs`（动态加载 ONNX Runtime，加速包优先于捆绑 CPU 库）、`t_ep.rs`（子进程 EP 探针 + 决策缓存）、`t_gpu_pack.rs`（加速包下载/校验/卸载）、`t_face.rs`（CUDA / DirectML session 构造）。

## 3. 关键实测数据（可行性已验证）

在真机上用一次性 spike 验证（源码留存于 `.verify/gpu_matmul_spike.source.rs`、`.verify/gpu_topk_spike.source.rs`）：

**方法**：运行时生成一个几百字节的 ONNX 图（`MatMul(A[rows,512], B[512,cols])`，可选 `TopK` 节点），交给已内置的 ONNX Runtime，用 CUDA EP 执行。**不新增任何安装资源**，任何 ORT 构建都能加载这张图。

| 形态 | GPU (CUDA, TF32) | CPU 朴素点积（对照） | 值误差 |
|---|---|---|---|
| 512×4096（MatMul） | 5.7 ms / 378 GFLOP/s | 2162 ms | 3.0e-3 |
| 512×20000（MatMul） | 26.3 ms / 398 GFLOP/s | 7248 ms | 2.4e-3 |
| 4096×4096（MatMul） | 23.8 ms / 722 GFLOP/s | 11999 ms | 3.0e-3 |
| 4096×4096（MatMul+TopK） | **8.8 ms / 1954 GFLOP/s** | — | 5.3e-3 |
| 4096×32768（MatMul+TopK） | **37.9 ms / 3626 GFLOP/s** | — | 5.7e-3 |

结论：

1. **GPU 路径可行且无需新增分发物**。
2. **TopK 也能在 GPU 上跑**（CUDA EP），而且比只做 MatMul 还快——因为只有每行 64 个值需要回传，传输量从 O(rows×cols) 降到 O(rows×64)。这意味着**精确建图的全部重活都在 GPU 上，CPU 完全不必扫 O(N²) 候选**。
3. 误差 3e-3–6e-3 来自 cuBLAS 的 TF32（ORT 提供 `with_tf32(false)` 可关）。对照阈值步长 0.02–0.1，决策边界几乎不受影响；索引"不一致"经核对是**并列值的换序**，值本身一致。
4. CPU 对照列是朴素点积（1.0–2.9 GFLOP/s，且本机同时有其他程序在抢 CPU）。优化后的分块 CPU 实现预计 50–100 GFLOP/s，因此**对优化后 CPU 路径的真实预期是 GPU 快 5–20 倍**，而不是 300 倍。

## 4. 架构

新增模块 `src-tauri/src/t_cluster_sim.rs`，只做一件事：**为聚类提供相似度计算后端**。

```rust
pub enum SimKind { Cpu, Cuda, DirectMl }

pub trait SimEngine {
    fn kind(&self) -> SimKind;
    /// base 为已转置的 DIM×N 连续内存（每列一个脸），返回每行的 top-K 邻居。
    fn topk(&mut self, queries: &[f32], base_t: &[f32], n_base: usize, k: usize)
        -> Result<(), String>;
}
```

**注入点**：`cluster_embeddings_core` 增加一个可选后端参数（默认 `None` = 内建 CPU 路径）。生产路径 `cluster_faces` 由 `t_face` 传入；**离线评测 harness 与所有单测继续走 CPU 精确路径**（用户已确认：门禁数字不接受 TF32 近似）。

### 4.1 CPU 引擎（兜底，所有机器都要有）

- 不新增依赖：手写分块 + `std::thread::scope`，线程数按 `available_parallelism()` 自适应（现有代码里硬编码的 8 worker 一并改掉）。
- 数据布局：base 一次性转置成 DIM×N 连续内存（一次性成本，4096 脸 63 ms，2 万脸 304 ms，可并行化）。
- 单测：与朴素参考实现逐元素一致。

### 4.2 GPU 引擎

- ONNX 图在运行时生成（手写 protobuf 编码器，约 130 行，已在 spike 中验证）：`MatMul` + 可选 `TopK`。
- session 用 ORT 动态加载的运行库；EP 按 §6 的降级链选择。
- **同一个图在任何 EP 上都能跑**：不支持的算子（例如 DirectML 没有 TopK 核）由 ORT 自动把该节点回落 CPU，图仍然正确执行——这是可移植性的关键。
- 显存分块：base 按列分块（默认 32k 列一块 ≈ 64 MB），块间在 CPU 上做 top-K 合并（200k 脸 × 7 块 × 64 ≈ 90M 次合并，可忽略）。
- **不用 fp16**：TF32 即可（用户确认）。

## 5. 建图策略：GPU 精确 kNN 取代 HNSW（HNSW 保留为兜底）

需求是"HNSW 建图也搬上 GPU"。诚实的技术结论：

> HNSW 的建图是**逐点贪心 + 逐邻居剪枝**的控制流，既无法表达成静态 ONNX 图，而且它每次搜索的候选集只有几十到几百个，单次 GPU 调用的开销（传输 + 会话调度）会超过那点计算量。硬把 HNSW 搬到 GPU 上，大概率比 CPU 更慢且不可复现。

因此 GPU 路径采用**精确分块 kNN 建图**：

1. GPU 分块计算全部两两相似度，并在 GPU 上直接取每行 top-K（实测 4096×4096 用时 8.8 ms）。
2. CPU 只做块间合并，拿到的是**精确 kNN 图**（不是近似图）。
3. 下游的**中文 whispers + 质心合并完全不变**——聚类语义不变，只是图的质量更好（精确 vs 近似）。

选择规则（运行时判定，不是硬编码常量）：

| 条件 | 建图方式 |
|---|---|
| GPU 可用，且估算 GPU 精确建图耗时 < 现有 HNSW 估算耗时 | **GPU 精确 kNN** |
| GPU 不可用 / 库太大 / 显存不够 | **CPU HNSW**（现状，不动） |
| N ≤ 4096 | 现有精确 kNN（CPU 或 GPU，取决于后端） |

估算公式写进代码并单测：GPU 侧 `2·N²·D / 实测吞吐`，CPU 侧用 HNSW 的历史吞吐常数。

## 6. 硬件适配与降级

```
CUDA（需加速包） → DirectML（Windows，需 DX12） → CPU
```

- **探测**：复用 `t_ep.rs` 的**子进程探针**思路——DirectML 在这台机器上曾经把进程直接带崩，注册成功不等于真能跑，所以必须真建会话 + 真跑一次。
- **缓存**：探测结果写入 `<app data>/ep_decision.json`，不每次重探。
- **规模阈值**：只有当工作量够大（GPU 传输与调度开销能摊薄）才启用 GPU，小库直接走 CPU，避免"为了用 GPU 反而更慢"。
- **用户覆盖**：设置页提供"自动 / CPU / CUDA / DirectML"，默认自动。
- **降级**：任何 GPU 错误 → `t_log` 记录 + 回落 CPU，**绝不失败、绝不崩**。

## 7. 精度策略

| 场景 | 后端 | 理由 |
|---|---|---|
| 生产聚类 | GPU TF32 允许 | 误差 ~5e-3 << 阈值步长 0.02–0.1；换取 5–20 倍速度 |
| 离线评测 harness | CPU 精确 | 门禁数字必须可复现（用户确认） |
| 单元测试 | CPU 精确 | 同上 |

因此**同一份代码在 CPU 与 GPU 下允许产生略有差异的聚类结果**，但评测与门禁永远只跑 CPU 路径。文档必须写清这一点。

## 8. 顺带必须修的两个现存问题

1. **开发/测试构建看不到加速包**：debug 构建用 `com.julyx10.lap.debug` 独立 profile，加速包装在 release profile 的 `ep/cuda` 下 → 开发环境**根本测不到 GPU 路径**（本次 spike 第一次失败就是这个原因）。修法：EP 探测允许显式指向加速包目录（环境变量 + 设置项），并在文档里写明。
2. **EP 决策没有 UI**：`t_ep.rs` 里的探针/决策 scaffolding 注释明确写着"给设置页里程碑用"，但从没接 UI。至少要在设置页暴露"聚类计算后端"与"当前实际生效的后端"。

## 9. 验证计划

| 验证项 | 方法 | 通过标准 |
|---|---|---|
| CPU 引擎正确性 | 单测：与朴素参考实现逐元素比对 | 完全一致 |
| GPU 引擎正确性 | 真机 spike：与 CPU 引擎 top-K 比对 | 值误差 ≤ 1e-2（TF32），索引仅并列换序 |
| 降级链 | 单测：无 GPU / EP 失败 → 自动回落 CPU | 不报错、不崩 |
| 聚类结果一致 | hegre 40 身份数据集：CPU 精确 vs GPU 精确 | 簇数比/pF1 差异在噪声级 |
| 性能 | 本机基准（R50/MBF，267 脸与 2 万脸） | 记录到 `.verify/`，不做硬指标 |
| 门禁 | cargo test / clippy -D warnings / cast 棘轮 / unwrap 棘轮 / 前端全套 | 全部绿灯，棘轮不升 |

## 10. 明确不做

- 不引入 cuNS / FAISS / candle / wgpu 等新依赖（保持零新增供应链）。
- 不做 fp16。
- 不改中文 whispers 与质心合并算法。
- 不做 AB 开关 / 回退兼容层（沿用项目既有约束）。
- 不把 GPU 近似值用于任何门禁数字。

## 11. 风险与未知

| 风险 | 说明 | 应对 |
|---|---|---|
| TF32 误差影响边界 | 相似度差 < 1e-3 的邻居排序可能翻转 | 评测走 CPU；生产接受，且误差远小于阈值步长 |
| 大库显存 | 200k 脸 × 512 维 = 400 MB base | 按列分块（默认 32k 列 ≈ 64 MB），与显存大小无关 |
| 老 ORT / 老驱动 | TopK 在某些 CUDA EP 版本不可用 | ORT 自动把不支持的节点回落 CPU，图仍正确；速度下降但不失败 |
| CPU 路径反而更快 | 小库上 GPU 传输开销大于计算 | 规模阈值 + 运行时估算，未达阈值直接走 CPU |
| 独占 GPU 与用户交互 | 聚类时 GPU 被占满 | 沿用现有"后台任务"模型，进度可取消；必要时限制并发会话数 |
