# 2026-12-26 识别模型升级调研与方案

> 背景：用户要求评估 9 个开源人脸识别仓库对 LAP（Rust + ONNX Runtime 直跑 insightface 模型）的精度/速度提升价值。硬约束：RTX 3060 6GB 显存预算；本地图库仅作功能测试材料，不产生任何对外基准数字；不推送不发布。

## 现状（升级基线）

- 检测：SCRFD det_500m（fast）/ det_10g（accurate，存在即自动优先）→ 这就是 insightface buffalo_s / buffalo_l 的检测器
- 嵌入：w600k_mbf 512d（fast）/ w600k_r50 512d（accurate），5 点关键点 norm_crop 对齐 + 水平翻转 TTA
- 推理：Rust + ort（ONNX Runtime），CUDA EP；`lap bench` 已有分段计时与 GPU 探针
- 候选模型已在本机：`.verify/models-candidates/adaface_ir_{18,50,101}.onnx`（未集成）
- 粘性聚类已保证换模型重索引不丢人工合并/确认（reviewed_at 种子机制）

## 九仓库逐一裁定

| 仓库 | 精度贡献 | 速度贡献 | 结论 |
|---|---|---|---|
| deepinsight/insightface | ★★★ 已在用 | ★★★ 已在用 | **主力升级源**：antelopev2(R100@Glint360K)、buffalo_m(det_2.5G)、2d106 对齐、性别年龄模型可直接取 ONNX。注意模型非商用研究许可（个人使用无碍，THIRD_PARTY_NOTICES 已记） |
| serengil/deepface | ★★ 模型/方法论来源 | — | 取 AdaFace ONNX 权重 + 其 benchmark 方法论（检测器影响可达 42%，对齐 6%）。Python 运行时本身不引入 |
| ageitgey/face_recognition | ✗（LFW 同检 69.4，2017 代） | ✗ dlib 慢 | 跳过。dlib HOG/CNN 检测 + 128d 老嵌入，全面落后 |
| cmusatyalab/openface | ✗ 已死（torch7，2016） | ✗ | 跳过 |
| timesler/facenet-pytorch | ✗（MTCNN+InceptionResNet 旧一代） | ✗ MTCNN 比 SCRFD 慢 | 跳过，最多当对比基线 |
| ZhaoJ9014/face.evoLVe | △ 仅架构/权重出处 | — | 跳过运行时集成；AdaFace IR-SE 架构出处在此 |
| exadel-inc/CompreFace | ✗（包装的就是 insightface 同款模型） | ✗ 加外部 Java 服务 | 跳过。精度不会超过直跑 ONNX，徒增部署面 |
| Faceplugin-ltd SDK | ✗ 来源不透明 | ? | 跳过。权重出处/license 不清，无独立 ONNX |
| vladmandic/human | ✗（TFJS 前端栈，识别模型弱） | △ | 跳过。Tauri 后端已在 Rust 做全量索引，前端跑脸无场景 |

**一句话结论**：这批仓库里没有"新引擎"，真正的提升来自把 insightface 生态里 LAP 还没用上的东西用足——AdaFace（低质量鲁棒）、R100@Glint360K（最高精度）、det_2.5G（检测档位）、批量推理与 FP16（吞吐）。其余 8 个仓库要么是旧一代、要么是同款模型的包装、要么已停维护。

## 方案（四阶段，全部走现有门禁与 bench 验证）

### P-A 吞吐提速（先做，纯工程，无精度风险）
1. **批量嵌入推理**：`get_face_embedding` 目前逐脸调用；改为把一图内全部对齐 crop 组 batch（pad 到同 shape）一次送 ORT。GPU 上 MBF 吞吐可达数千/秒，R50 数百/秒，预期一图多脸时 3-8 倍提速。
2. **FP16 权重**：预转换 det_500m/det_10g/w600k_r50/adaface 为 FP16 ONNX；CUDA EP 减少 VRAM 与拷贝（6GB 显存预算友好）。
3. **det_2.5G 检测档位**（buffalo_m 同款）：作为新 "balanced" profile——500M 召回不足、10G 又偏慢时的中间档。
- 验收：`lap bench --dir <功能测试图库>` 分段计时对比，只留 .verify 产物，不进文档。

### P-B AdaFace 低质量/侧脸档（精度主升级）
4. 集成 `adaface_ir_50.onnx` 为第三 profile "robust"（model_tag 入库，复用 profile 选择与 TTA 路径）。AdaFace 论文卖点即低质量人脸（IJB-C 96.4+，TinyFace 显著优于同代 ArcFace），正对应用户反馈的"姿态/客观因素导致未识别"。
5. **嵌入融合（可选）**：normalized(w600k_r50) ⊕ normalized(adaface) 拼接 1024d，余弦取两段均值；合成基准 A/B 判定是否值得双倍嵌入存储。
- 验收：现有 eval-set/合成基准跑 A/B；观察本机图库干预率变化（只观察不记录基准）。

### P-C 极限精度档（可选）
6. antelopev2 的 `glintr100.onnx`（R100@Glint360K，IJB-C ≈97.4）作为 "max" profile；显存单图推理远低于 6GB，索引耗时翻倍可接受。
7. **2d106 landmark 对齐**（insightface 对齐模型）：侧脸对齐优于 5 点 norm_crop，作为 P-B 之后的二级精度增强。

### P-D 决策与收尾
8. 三档 profile（fast/balanced/robust/max）落在设置页可选；默认档由 bench 吞吐 + 用户实测干预率决定，不作对外宣称。
9. THIRD_PARTY_NOTICES 补 AdaFace/antelopev2 训练数据来源说明（均为研究许可权重，个人本地使用）。

### 明确不做
- 不引入任何 Python/Java 运行时（deepface/CompreFace/Faceplugin 均不集成）
- 不换检测器到 MTCNN/YOLO（SCRFD 已是速度/召回最优点）
- 不引入 vladmandic/human 前端推理
- 所有 A/B 数字只在 .verify 内部使用，不写入任何对外文档
