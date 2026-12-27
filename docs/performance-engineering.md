# 性能工程记录（合并归档版）

> 本文合并归档了四份早期性能文档（`PERFORMANCE.md`、`PERF_IMPROVEMENT_PLAN.md`、`GPU_ACCELERATION_PLAN.md`、`PERFORMANCE_SCAN_FIX.md`，均已全部实施完毕），只保留仍然有效的**长期事实**；逐项方案、实施细节与实测日志可从 git 历史取回（精简前最后版本见提交历史）。

## 1. Fork 定位（长期有效）

- 上游 `julyx10/lap`（只读，不向上游推送）；本分支 Windows x64-only，产出 MSI + 免安装便携 zip。
- 两条更新通道：**性能实验版**（手动下载 + 打开发布页）与**上游正式版**（自动更新）。
- 所有性能改造**硬件无关**：并发数、batch 尺寸、执行器（CPU/GPU）选择均由运行时探测决定；无 GPU / 少核 / 低内存机器自动降级到原行为，识别结果与原实现等价（embedding 余弦相似度 ≥ 0.99，聚类人数偏差 ≤ 2%）。

## 2. 已落地的性能工程（全部完成，2026-12）

| 主题 | 结果 | 备注 |
|---|---|---|
| 入库速度「三刀」 | 12.6 → 28.5 张/秒（2.26×） | ① CLIP 嵌入降核（`LAP_AI_THREADS`）② 存在性检查点查询 + readback 消除 ③ XMP 导入移出热路径（`t_xmp_queue.rs`） |
| 缩略图存储 | 每张一文件的碎片缓存 → 分片库 thumbstore（`f77ee4b9`） | 旧缓存降级为 legacy 只读层 |
| GPU 路径 | DirectML 在 ort 2.0.0-rc.10 上不可用（不产生设备/会创建即崩溃），最终走 CUDA EP | GPU 探测失败自动回落 CPU 多 worker |
| 卡顿修复 | 40 万行 `afiles` 上的实测归因与改动 | 详情见 git 历史的 `PERFORMANCE_SCAN_FIX.md` |

## 3. 环境变量（仍然有效）

| 变量 | 默认 | 作用 |
|---|---|---|
| `LAP_FACE_GPU` | Windows 上启用 | `0`/`false` 禁用 GPU 路径 |
| `LAP_FACE_GPU_DEVICE` | 自动 | 固定 GPU 设备 id |
| `LAP_FACE_GPU_WORKERS` | `2` | GPU 模式并发会话数（1..=8） |
| `LAP_FACE_EMBED_BATCH` | 启用 | `0` 关闭 TTA 视图批量推理（每脸一次 (N,3,112,112) 调用；模型无动态 batch 轴时自动回落逐张） |
| `LAP_AI_THREADS` | `cores/4` | 后台 CLIP 嵌入线程数（1..=32） |
| `LAP_BENCH_MODELS` | unset | `lap bench` 的模型目录（`--models` 未给时） |

## 4. 当前基准与验证入口

- 吞吐/分段计时：`lap bench --dir <dir> [--n 300] [--accel auto|cpu|gpu]`（`.verify/run_sim_bench*.ps1`）
- 门禁脚本：`.verify/run_final_gates.ps1` / `run_frontend_gates.ps1` / `run_p0_gate.ps1`
- 当前数字口径与门禁基线见 `PROJECT_STATUS.md` 与 `AUDIT_REPORT.md`（精简版）。
