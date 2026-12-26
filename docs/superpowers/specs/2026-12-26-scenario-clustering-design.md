# C 情景聚类：设计（2026-12-26）

> **定位**：与人脸聚类完全解耦的另一种聚类维度。A（人物簇网格）负责「谁在照片里」，B（3D 球形）负责「怎么浏览同一批簇」，C 负责「这些照片属于哪一次拍摄情景」——不检测人脸、不猜测身份、不写入任何库表、不改动人脸聚类结果。

## 1. 定义

**情景簇（scenario cluster）**＝ 同一文件夹上下文内、拍摄时间连续（默认间隔 ≤ 30 分钟）的一组可见照片。它回答的是「哪次拍摄/活动」，而不是「谁是同一个人」。

- 分组键：规范化后的相对文件夹路径（`folder_prior_key`，语义无关，**不解析也不猜测文件夹名称**）；
- 连续性：相邻照片的 `taken_date` 差值 ≤ `gap_secs`（默认 1800 秒）并入同一情景；
- 缺失拍摄时间（`taken_date` 为 0 / NULL）的照片按同文件夹归为「时间未知」情景，不参与时间连续性拼接；
- 每个情景输出：起止时间、照片数、封面 `file_id`、本地化时间范围标题、文件夹上下文键。

## 2. 约束

- **只读**：只查 `afiles` / `afolders` 与既有可见性条件，不写库、不移动/改名任何图库文件；
- **零新依赖**：仅用已在 `Cargo.toml` 的 `rusqlite` 与 `chrono`；
- **不把情景当身份**：情景标题只写时间范围，不取目录名；不参与 P0-1 的人脸准确率评测，也不改变 `cluster_snapshots`；
- **确定性**：按 `(taken_date, folder_path, file_id)` 排序后线性切分，同样输入永远得到同样分组与 id。

## 3. 接口

- Rust：`t_scenario::collect_scenarios(conn, gap_secs)`、`t_scenario::get_scenario_clusters(gap_secs)`；
- 命令：`get_scenario_clusters(gapSecs: Option<i64>) -> Vec<ScenarioCluster>`（Tauri camelCase 参数）；
- 前端：`api.js::getScenarioClusters`、`ScenarioGrid.vue`（消费 `{ clusters, selectedIds }` + `open-scenario` 事件），入口在人物区渲染器切换旁，与 A/B 共存。

## 4. 验收

- 单测：时间连续的照片合并、超间隔拆分、不同文件夹拆分、时间未知归入独立情景、确定性；
- 组件测试：情景卡片渲染与点击下钻事件；
- 全量门禁：Rust 单测、clippy、unwrap/cast 棘轮、前端 typecheck×3 / test:all / test:component / test:locales / build 全绿。
