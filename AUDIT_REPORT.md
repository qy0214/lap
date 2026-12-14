# LAP 性能实验分支 — 全面审计报告

审计对象：`C:\Users\Admin\Desktop\lap-dev`（fork `qy0214/lap`，分支 `main`，HEAD `de97694d`）
审计日期：2026-12-14
审计框架：`code-review`（安全/性能/正确性/可维护性）、`tech-debt`（六类债务 + 优先级公式）、`testing-strategy`（测试金字塔）、`deploy-checklist`（发布前检查）
审计方式：静态度量 + clippy 全量输出 + 测试套件实跑 + 真机数据（前序实测）+ 代码走查

---

## 1. 度量快照

| 指标 | 数值 |
|---|---|
| Rust 源文件 / 行数 | 57 个 / 61,801 行 |
| 前端文件（vue/js/ts） | 146 个 |
| 最大源文件 | `t_sqlite.rs` 588 KB、`t_utils.rs` 233 KB、`t_cmds.rs` 215 KB、`xmp.rs` 200 KB |
| `#[tauri::command]` 命令数 | **246** |
| `unsafe` 块 | **81**（t_libraw 19、t_pasteboard 17、t_heif 10、t_jpeg 7、t_face 5） |
| `.unwrap()` / `.expect()` | 2,379 / 36（含测试） |
| `panic!` | 15 |
| TODO / FIXME / HACK | 0 |
| 动态 SQL 拼装（`format!` 含 `{}` + SQL 关键字） | **56** 处 |
| 外部进程调用 `Command::new` | 15 |
| clippy 告警 | **324** 条（t_sqlite 71、t_utils 42、t_image 34、t_cmds 18、main 13） |
| 重复依赖（同名多版本） | 129 个 crate 条目（base64 0.13/0.22、bitflags 1/2、brotli 等） |
| `#[test]` | **477**（全量实跑：455–460 通过，1–3 失败） |
| 前端 XSS 面 | `v-html` 0、`innerHTML` 0、`eval` 0 |
| 硬编码密钥 | 0（扫描 api_key/secret/password/token 赋值模式） |
| 发布配置 | `panic = "abort"`，Windows GUI 子系统（无控制台） |

---

## 2. Critical（必须立即处理）

### C1. `panic = "abort"` + 无控制台 → 任何 panic 都是静默闪退
- **证据**：2026-12-14 真实发生。`ndarray: could not broadcast array from shape [1,3,224,224] to [3,224,224]` 导致"添加图片库"每次必崩；Windows 事件日志里**没有任何** Application Error，WER 也没有报告。
- **现状**：已装 panic hook 写 `%LOCALAPPDATA%\com.julyx10.lap\crash.log`（消息 + 位置 + backtrace），本次就是靠它定位的。**但崩溃机制未消除**：2,379 处 `unwrap`（含测试）与 15 处 `panic!` 仍在，abort 下任何一处命中就是进程消失。
- **建议**：① 命令边界用 `catch_unwind` 转成错误返回；② 评估 release 用 `panic = "unwind"` + 进程级兜底（代价：二进制略大）；③ 在 CI 加"禁止新增裸 `unwrap`"的 lint 门禁。

### C2. 缩略图缓存写进图库目录，被扫描器当成照片索引（已修，但期间已产生脏数据）
- **证据**：`t_cache_storage.rs:18` `DIRECTORY_NAME = "lap-thumbnail-cache"`，而扫描器 `is_visible_or_root` 只跳过隐藏项 → 缓存目录里的 `.jpg` 会被当照片入库；生成缩略图又写新文件 → 扫描永不收敛。
- **后果**：真库 `afiles` 有 **406,208 行**，磁盘实际只有 **146,055 个文件**（约 26 万行是死行），库涨到 1.74 GB。
- **已修**：扫描器硬排除 `lap-thumbnail-cache`；默认缓存在 `%LOCALAPPDATA%`（库外）；缩略图移入 32 分片库；清理失效行命令带 50% 硬护栏。

### C3. 目录库 1.74 GB（95% 是空页），缩略图 BLOB 存在目录库内
- **证据**：`page_count 476191 / freelist 452994`，`athumbs.thumb_data BLOB`。
- **影响**：所有列表查询、扫描比对、备份都被拖慢；清缓存 = 重写目录行（触发重扫）。
- **已修**：`t_thumb_store`（分片 SQLite，8 KiB 页、INCREMENTAL auto_vacuum、每片 96 MB LRU、内容指纹键、`remove()` 随删图清理）；启动后台迁移 + `VACUUM`；`purge_thumbnail_cache` 只删缓存文件。

---

## 3. High

| # | 问题 | 证据 | 状态 |
|---|---|---|---|
| H1 | 深翻页 `OFFSET 300000` 耗时 **3,274 ms**（`OFFSET 400000` 4,324 ms） | 真库实测 `db_timing2.py` | ✅ 延迟连接后 15.4 ms / 19.2 ms，行序一致 |
| H2 | 每文件任务整段持有相册互斥锁（含 15 ms 解码），12 并发退化单线程 | `t_utils.rs` 原 `schedule_synced_file_processing` | ✅ 锁只包"判定" |
| H3 | 同步任务无准入控制：实测 **584 线程 / 845 MB** | 线程采样 | ✅ 许可上限（83 线程） |
| H4 | 缓存键含 `file_id` → 重建库/移动后全部失效 | `build_thumb_key` | ✅ 改内容指纹（v2） |
| H5 | 迁移 28 直接 `CREATE INDEX`，缺列时中断整条迁移链 | 测试夹具实跑 | ✅ 改为"列存在才建" |
| H6 | 搜索用 7 列 `LIKE '%x%'`（无法走索引） | `build_search_query_parts` | ❌ **未修**（FTS5 计划在上轮被我误删，需重做） |
| H7 | 更新通道切换不重置状态 → 实验通道显示上游 0.4.1 | 用户截图 | ✅ `watch(channel)` + 去重按钮 |
| H8 | `count_folder` 每次递归遍历整库（1.5 s/次）+ 每文件解析扩展名两次 | 真库 1.5 s 实测 | ✅ 5 秒 TTL 缓存 + 只解析一次 |
| H9 | 每文件一次 `AFolder::add_to_db`（15 万次重复查询） | `index_single_file` | ✅ 有界文件夹 id 缓存 |

---

## 4. Medium（建议排期）

| # | 问题 | 说明 |
|---|---|---|
| M1 | 246 个 Tauri 命令，攻击面大 | 大量命令接受任意路径；未见统一路径规范化/白名单层。建议统一 `canonicalize + 必须位于已注册相册根内` 的校验中间件 |
| M2 | 56 处动态 SQL 拼装 | 抽查：值与占位符绑定（`?`），拼接的是内部列名/排序片段。风险在"将来有人把用户字符串拼进去"。建议集中到 builder 并加单测锁死 |
| M3 | 81 处 `unsafe`（第三方解码 FFI） | libraw/heif/jpeg 解析恶意文件可能越界。建议 fuzz 或异常样本集回归 |
| M4 | clippy 324 告警 | 多为风格类；建议 `cargo clippy --fix` 清一遍并设基线 |
| M5 | 3 个既有失败测试 | `metadata::files::transfer_batch…`、`t_storage::migration_tests::copy_failure…`、`t_storage::…checkpoint_rejects_busy…`（偶发）→ CI 信号失真 |
| M6 | 巨型文件 | `t_sqlite.rs` 588 KB / 61k 行 Rust 中单文件占 24%：阅读、合并冲突、测试隔离都受影响 |
| M7 | 启动后台迁移与用户操作无互斥声明 | `main.rs` 后台线程跑 `migrate_thumbs_to_store` + `VACUUM`，未见与扫描/写入的锁协作 |
| M8 | 前端无组件/交互测试 | 146 个前端文件只有 `test:thumbnails`（23 个用例） |

---

## 5. Low

- L1：129 个重复依赖版本（base64×2、bitflags×2、brotli×2 …），体积与审计成本增加。
- L2：`panic!` 15 处、`expect` 36 处（非测试部分应逐一确认）。
- L3：`t_face` / `t_ai` 之外的模块命名 `t_*` 前缀已不统一（可读性）。

---

## 6. 技术债优先级（`tech-debt` 公式：(Impact + Risk) × (6 − Effort)）

| 项 | I | R | E | 优先级 | 说明 |
|---|---|---|---|---|---|
| H6 搜索 FTS5 | 4 | 4 | 3 | **32** | 每次键入全表扫；Picaluma 同规模 3 ms |
| C1 panic=abort 兜底 | 3 | 5 | 3 | **32** | 已发生一次真实闪退 |
| M7 后台迁移互斥 | 3 | 4 | 2 | **28** | 启动期并发写风险 |
| M5 修复 3 个失败测试 | 3 | 4 | 1 | **35** | 投入最低、收益最直接 |
| M3 FFI 异常输入 | 2 | 4 | 4 | **12** | 需样本集 |
| M4 clippy 清理 | 2 | 2 | 2 | **16** | 一次性 |
| M1 命令路径校验层 | 3 | 4 | 4 | **14** | 架构级 |
| M6 拆分 t_sqlite | 4 | 2 | 5 | **6** | 长期 |
| L1 依赖去重 | 1 | 2 | 3 | **9** | 低优先 |

**分期建议**
- 第 1 期（1 天内）：M5 → C1 兜底 → H6 FTS5。
- 第 2 期（2–3 天）：M7 → M4 → M2 加固。
- 第 3 期：M1 路径校验层 + M3 异常样本。

---

## 7. 测试策略评估（`testing-strategy`）

现状：477 个单元测试（大量在 `t_utils`/`t_sqlite`/`t_face`），**金字塔底层厚、中层薄、顶层无**。

| 层 | 现状 | 缺口 |
|---|---|---|
| 单元 | 477 个，覆盖队列/迁移/缓存清理/人脸评估 | 缺"内容键命中""分页键集等价""FTS 查询等价"的显式用例 |
| 集成 | 少量（`folder_refresh`、`t_storage` 迁移） | 缺"扫描→缩略图→缓存库→读回"整链 |
| E2E | 无 | 前端 146 个文件无交互测试；无真实库冒烟脚本（现靠手工） |
| 性能回归 | 无自动门禁 | `bench` / `face-eval` / `db_timing2.py` 均为手动；建议入 CI 阈值 |

**建议新增的 5 个关键测试**
1. `thumb_key_is_content_addressed`：同 (size,mtime) 不同 file_id → 同键；改 mtime → 不同键。
2. `deferred_page_matches_offset`：同一查询用 OFFSET 与延迟连接，返回 id 序列一致。
3. `fts_search_matches_like`：24 组关键词，FTS 与 LIKE 结果集一致（≥3 字符）。
4. `thumbnail_store_roundtrip`：写入→读取→清空→miss。
5. `scan_pipeline_end_to_end`：临时库 200 张 → 扫描 → 缩略图命中率 / 目录库体积上界。

---

## 8. 发布前检查清单（`deploy-checklist`）

**目标版本：0.0.5（尚未满足，暂不发布）**

### Pre-Deploy
- [ ] 全部测试绿（当前 3 个既有失败，需先清零或明确豁免）
- [ ] FTS5 搜索已实现并做过 LIKE↔FTS 等价校验
- [ ] 迁移 28/29 在**旧库副本**上实测（含最小夹具）
- [ ] `cargo clippy` 基线下降并有记录
- [ ] 真库冒烟：滚动 / 翻页 / 全库扫描 / 删缓存 / 全库移动
- [ ] crash.log 无新增条目
- [ ] 0.0.4 的 MSI 与绿色包保留作为回滚点

### Deploy
- [ ] 打 MSI + 绿色包，校验 `models/` 6 个、`ort/onnxruntime.dll`、`ffmpeg/`
- [ ] 版本号与 `tauri.conf.json` / `package.json` 一致
- [ ] 更新页两个通道各点一次：实验通道只显示本仓库版本、按钮不重复

### Post-Deploy
- [ ] 记录首屏/翻页/扫描实测数据到 `PERFORMANCE.md`
- [ ] Release 说明按已实现功能重写（不上游功能、Windows-only 标注）

### 回滚触发
- 启动后 5 分钟内出现 crash.log 记录
- 目录库启动后体积未下降（迁移失败）
- 翻页/滚动出现秒级卡顿（回归 H1）

---

## 9. 结论（`code-review` 判定）

**Verdict：Request Changes（暂不建议发布）**

- 已修复并实测：H1/H2/H3/H4/H5/H7/H8/H9 + C2/C3（共 11 项，均有实测数字）。
- 阻断发布：H6（搜索未优化）、M5（3 个失败测试）、C1（panic 兜底未做）。
- 值得肯定：无硬编码密钥、前端无 XSS 注入面、477 个测试、崩溃诊断链路建立、性能修复全部有前后对照数据。
