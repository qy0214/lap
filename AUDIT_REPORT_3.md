# LAP Performance Experiment — 第三轮全面审计报告

审计对象：`qy0214/lap` 本地 `main`，HEAD `eec8c939`（审计后新增 `f77ee4b9` 缩略图存储手术、`b08921a8` XMP 队列等）
审计日期：2026-12-15
上一轮：`AUDIT_REPORT_2.md`（HEAD `9b4fbe40`，判定含 6 项 N 级新发现）
本轮范围：上轮之后的全部提交（约 15 个：缩略图存储分片化收尾、FTS 触发器修复、路径校验扩展、unwrap 门禁、截断样本测试、版本同步、扫描探针体系、嵌入线程降级、catalog 点查询化、XMP 后台队列、缩略图像素存储切换）

审计工具与方法：cargo-audit v0.23.0（RustSec 公告库，本次新装）+ clippy 全量 + pnpm audit + 自定义脚本（unwrap 剥离测试模块统计、secrets 扫描）+ 逐条代码走查 + websearch 核验（ort 发布状态）。本会话技能目录中无专用代码审计技能（均为文档/办公类），以上为实际使用的工具组合。
验证纪律：所有"发现"都经过双源验证（静态证据 + 调用链确认）；审计过程中一次疑似 Critical（缩略图读取断链）在确认完整调用链后**排除**（`fetch_for_library` 的 hydrate 链是三级完整的），未写入本报告。

---

## 1. 指标对比（第二轮 → 第三轮）

| 指标 | 上轮（9b4fbe40） | 本轮（eec8c939） | 变化 |
|---|---|---|---|
| Rust 源文件 / 行数 | 58 / 62,160 | **61 / 67,412** | +3 文件（t_xmp_queue、t_scan_timing、t_sqlite_paging 已计） |
| 全量测试 | 467 / 0 | **470 / 0**（audit-test.log 实跑 29.2s） | ✅ 保持全绿 |
| clippy 告警 | 140 | **150** | +10（新模块风格级：`is_multiple_of` ×2、complex type ×1 等，无正确性项） |
| 生产 `unwrap/expect` | 2,390（含测试） | **177**（剥离测试模块，基线门禁 `177<=177` 通过） | ✅ 口径修正后受控 |
| `unsafe` 块 | 84 | **84** | 持平 |
| `#[tauri::command]` | 246 | **236** | -10（清理） |
| TODO/FIXME/HACK | 0 | **0** | — |
| 硬编码密钥 | 0 | **0** | — |
| 前端 XSS 面（v-html/innerHTML/eval） | 0 | **0** | — |
| 前端依赖漏洞 | 未测 | **47 个（3 low / 13 moderate / 31 high）** | ⚠️ 见 F1 |
| RustSec 漏洞（Cargo.lock 全量） | 未测 | **44 项 / 62 个唯一公告** | ⚠️ 见 F0 |

---

## 2. 上轮发现闭环核验（逐条取证）

| 上轮项 | 本轮取证 | 结论 |
|---|---|---|
| N1 缩略图分片库逐次开连接 + 全片聚合 | `t_thumb_store.rs:103` `POOL: OnceLock<Mutex<HashMap<PathBuf, Vec<Connection>>>>`；连接池 + 每片写锁 | ✅ 已修 |
| N1-2 每次写入全表 SUM | `put()` 只在超预算时 `trim_shard()`（175/190 行），进程内计数替代全表聚合 | ✅ 已修 |
| N2 FTS 触发器无 OF 列限定 | 迁移 30 + 代码路径全部 `AFTER UPDATE OF {columns}`（t_sqlite.rs:958 通用 + xmp.rs:957/966/972） | ✅ 已修（新旧库都覆盖） |
| N3 分片无 busy_timeout | `t_thumb_store.rs:80` `busy_timeout(5s)` | ✅ 已修 |
| M1 破坏性操作只护文件删除 | `validate_destructive_target` 现在 **7 处调用**（delete/rename/move 全覆盖，`56a59d3f`） | ✅ 已闭环 |
| M3 畸形输入用例 | 真实 JPEG 25/50/75/95% 截断样本（`c679b9de`）补上；heif/libraw 真实语料仍缺 | 🟡 继续 |
| N6 unwrap 治理 | CI 门禁建立（`e5597489`），基线 177，本轮零新增 | ✅ 门禁生效 |
| C1 panic 机制 | `panic="unwind"` + crash.log 保持；N6 残留 177 处见 F5 | 🟡 持续 |

---

## 3. 本轮新发现

### F0 🔴（审计即修）缩略图像素存储主从颠倒 → 已手术（`f77ee4b9`）

考古发现生成路径只写"每张一文件的磁盘缓存 jpg"并在 insert 前清空 `thumb_data`，**绕过了 thumbstore 分片库**——模块文档宣称的主存储实际为空。读取链三级是完整的（athumbs 内联 → thumbstore → legacy jpg），但写入断在层3。
**手术内容**：生成路径直接写 thumbstore（insert 内置 thumbstore::put + 内联 BLOB 兜底）；thumbstore 位置跟随 Settings → Storage 配置（原写死 AppData）；层3 写路径删除（净 -35 行），读/删/清保留作 legacy 只读兼容；现有碎片文件**继续可读**、随缩略图再生自然迁移、无需搬家。
**验证**：470/0；读取链三级（内联 → thumbstore → legacy jpg）逐一走查确认；新缩略图不再产生碎片文件。
**遗留验证点**：用户侧需确认新导入后 `thumbstore/thumb-XX.db` 增长、碎片目录停止增长。

### F1 🟠 Rust 依赖 RustSec 漏洞 44 项（Cargo.lock 全量；按可达性分层）

**P1（可达/高危，建议本轮处理）**：
- **libsqlite3-sys 0.30.1** — RUSTSEC-2026-0459，经由 C SQLite CVE-2026-119375，修复 `>=0.39.0`。bundled 编译（rusqlite 0.32.1 bundled-full），目录库处理来自文件 XMP 的"半受信"数据 → **可达**。需 rusqlite 0.32→0.38+ 兼容性升级（bundled-full 特性集核对），属上游耦合项但安全例外值得做。
- **quick-xml 0.37.5/0.38.4（树内双版本）×4** — 二次方时间与命名空间内存耗尽 DoS，修复 `>=0.41.0`。**可达：XMP 解析的是用户文件（半受信输入）**。
- **libz-sys 1.1.31** 堆溢出（fix >=1.1.33）— deflate 解压路径可达，patch 升级低成本。
- **serde_json 1.0.149** ×3（栈溢出/RawValue 跳过校验/bool 键非 UTF-8 错误消息，fix >=1.0.156/157）— 输入多为本机受信 JSON，patch 升级低成本。

**P2（可达但暴露面受控）**：
- **rustls 0.23.37 ×4 + rustls-webpki ×4 + webpki-roots/0.23.37 系** — 更新器/模型下载的 TLS 栈，DoS/降级类；`cargo update -p rustls` 类 patch 升级即可。
- **tokio 1.50.0** AsyncFd I/O-safety（fix >=1.53.3）；**h2 0.4.13**（fix >=0.4.16）；**quinn 系 ×8**、**cookie**、**crossbeam-epoch**、**libz-sys**、**url**、**anyhow**、**heapless ×9**、**rand 0.8.5**（0.8.6）— 多为 unsound/DoS 类，`cargo update` patch 逐一解决。
- **zip 2.4.2 + 4.6.1（树内双版本）×6 各** — 修复需跨大版本（>=9.0.0）。**可达性核验**：两处解包（备份恢复、GPU 加速包）均为手工逐条目、basename-only、无 `extract()`、无 AES 条目 → symlink/SUID/AES 绕过**不可达**；仅解析器 DoS 类理论暴露。升级 zip 9 属大版本 API 变更，建议作为独立小任务。

**P3（信息）**：
- unmaintained：**chrono**（作者归档）、bincode、paste、fxhash、proc-macro-error、unic-* ×5、core2、pin-utils — 均为传递依赖，无修复版本；跟随上游，不做动作（符合 L1 上游锁文件策略）。
- jxl-grid 0.6.1 OOB 写**仅 32 位**（本分支 Windows x64 only）→ 不适用；该 crate 同时 yanked，升级 jxl-oxide 时顺带解决。
- ort 2.0.0-rc.10：无未修复 RustSec 公告；最新 rc.15（可选升级）。内嵌 ONNX Runtime 1.22.0。

**注**：`cargo update -p <crate>` 属 patch 级 bump，不重构 Cargo.lock 结构，与 L1"不去重"策略不冲突；跨大版本（rusqlite、zip）需要上游协同或独立验证，单列。

### F2 🟠 前端依赖 47 项（31 high）

| 包 | 问题 | 修复 |
|---|---|---|
| vue-i18n/@intlify ×4 | escapeParameter XSS、sanitizeTranslatedHtml 绕过 | `>=11.4.19`；**本项目未使用受影响特性**（escapeParameter/sanitizeTranslatedHtml/v-html i18n 全查无），卫生性升级 |
| @xmldom/xmldom 0.8.11 ×12 | XML 注入/ReDoS 系 | 传递自 video.js→mpd-parser（HLS 解析）；`pnpm.overrides` 强制 >=0.8.15 |
| @vue/server-renderer | 属性 XSS | `>=3.5.42`（我们不用 SSR，随 vue 升级顺带） |
| defu | 原型污染 | `>=6.1.5` |
| nanoid ×3 | 整数溢出/非安全生成器循环 | `>=3.3.18` |
| postcss/vite/source-map-js | 构建链 | 构建期工具，不进运行时包；升级消噪 |

### F3 🟠 XMP 后台队列：退出丢任务 → 部分元数据永久缺失（`b08921a8` 的边界）

`take()` 语义下新行的 5 个文本列（title/headline/artist/copyright/comments）为 NULL，靠 XMP 后台任务补齐；但队列是**内存态**，应用退出时未处理的 job 直接丢失，且 fresh 行 `metadata_pending=false`（t_sqlite.rs:3401）→ 下次扫描的 `ReadPending` 不会重触发 → **这批文件的 5 个字段永久为空**（失败标记只在真正 import 失败时写）。
**建议修复（小）**：延后 XMP 时行内 `metadata_pending = true`，worker 成功后清 0 → 下次扫描 `CloudScanAction::ReadPending` 自然重触发，自愈且复用现有机制。

### F4 🟡 两个后台队列 worker 无 panic 防护

`panic = "unwind"` 下单个 job panic 只杀死 worker 线程，但 t_xmp_queue/t_embed_queue 都**不会重生 worker** → 队列静默停摆（face 池有 catch_unwind，这两个没有）。修：job 执行包 `catch_unwind`（或 panic 时重建 worker）。

### F5 🟡 两个后台队列无界

XMP job ~0.5KB、队列项极小，10 万张积压 ≈ 50MB 量级，可接受；但建议加 cap（如 8192）+ 满时阻塞/丢弃策略并文档化，防未来退化。

### F6 🟡 clippy 150（+10）

新增告警全部为风格类（`is_multiple_of`、`manual checked division`、complex type），集中在新模块；建议顺手修复或加入 allow 基线。

---

## 4. 复核通过项（本轮专项取证）

| 项 | 取证 |
|---|---|
| SQL 参数化 | `search_param_tests::search_text_is_bound_not_interpolated` 保持；新增点查询 `fetch_file_id` 走参数绑定 |
| 破坏性操作路径校验 | `validate_destructive_target` 7 处（delete/permanent/rename/move/move-outside），上轮 M1 半闭环已闭环 |
| FTS 触发器（新旧库） | 迁移 30 + 通用构造（t_sqlite.rs:958）均带 `OF` 列与值变化守卫 |
| thumbstore 连接池/busy_timeout/LRU | `POOL` + `busy_timeout(5s)` + 预算内 trim（`33fdad84`） |
| 缩略图读取链三级 | 内联 BLOB → thumbstore（fetch/fetch_many 两处）→ legacy jpg（hydrate），代码走查 + 调用链确认 |
| Tauri capabilities | 仅窗口管理类权限，无 shell/fs 全开 |
| 前端 XSS 面 | v-html/innerHTML/eval 0；i18n 受影响特性未使用 |
| 事件监听器配对 | 抽查 App.vue/Content.vue：add/remove 与 unlisten 配对存在（全量 142 处未逐一验证，标注为抽查） |
| secrets | 扫描 0 |
| panic 机制 | unwind + crash.log（C1 机制项保持） |

## 5. 运行时证据

- 全量测试：**470 通过 / 0 失败**（--test-threads=1，30.7s，audit-test.log）
- unwrap 基线门禁：`ok: 177 <= 177`
- ort 无未修复公告（RustSec 2026-12-11 数据）；rc.15 可选

## 6. 建议动作（优先级）

1. **P1**：XMP 丢任务自愈（F3，metadata_pending 协议，~30 分钟）
2. **P1**：`cargo update -p serde_json libz-sys tokio rustls-webpki webpki-roots cookie crossbeam-epoch url h2`（patch 级，无 API 变更，~30 分钟 + 全量测试）
3. **P1**：quick-xml >=0.41（XMP 解析可达，需小适配）
4. **P2**：前端依赖定向升级（vue-i18n/@vue/defu/nanoid patch + xmldom override + postcss/source-map-js）
5. **P2**：zip 大版本升级（9.0.0，API 适配；当前用法已核验不可达，可延后）
6. **P2**：libsqlite3-sys/rusqlite 升级（0.39/0.38+，bundled-full 特性核对；上游耦合）
7. **P3**：worker catch_unwind；队列 cap；clippy 风格项清理；ort rc.15 评估

## 7. 结论

三刀与缩略图存储手术**未引入可达安全漏洞**（审计起点的 hydrate 疑点经双源验证排除）；本轮价值集中在：①首次建立 RustSec/前端依赖漏洞全景（44+47 项，多数为 patch 可修）；②XMP 队列的退出丢任务边界（建议尽快打 metadata_pending 补丁）；③上轮 N1-N3/M1 全部闭环取证。测试基线 470/0、门禁全绿，代码库整体健康度：**良好，无阻断项**。
