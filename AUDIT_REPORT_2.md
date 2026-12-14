# LAP 性能实验分支 — 复审报告（第二轮）

审计对象：`C:\Users\Admin\Desktop\lap-dev`，分支 `main`，HEAD `9b4fbe40`
上一轮报告：`AUDIT_REPORT.md`（基线 `a8413a2b`，判定 Request Changes）
本轮新增提交（9 个）：`878dfeb4` `bf92fe11` `d528b20d` `f067dee2` `bf66fa67` `b466063a` `c416da91` `e83a7359` `9b4fbe40`
框架：`code-review` / `tech-debt` / `testing-strategy` / `deploy-checklist`
方法：静态度量 + clippy + 全量测试实跑 + 关键修复逐条取证 + 对本轮新代码的反向走查

---

## 1. 指标对比

| 指标 | 上轮 | 本轮 | 变化 |
|---|---|---|---|
| Rust LOC | 61,801 | 62,160 | +359（FTS/缩略图库/测试） |
| Rust 文件 | 57 | 58 | +`t_sqlite_paging.rs` |
| `#[test]` | 477 | 483 | +6 |
| 全量测试结果 | 458 通过 / **3 失败** | **467 通过 / 0 失败** | ✅ 全部清零 |
| clippy 告警 | 324（按 lint 计数 647） | **140** | ✅ 降 78% |
| `unsafe` 块 | 81 | 84 | +3（未新增 unsafe 代码，属行数统计漂移） |
| `.unwrap()` | 2,379 | 2,390 | +11（测试） |
| `#[tauri::command]` | 246 | 246 | — |
| 发布二进制 | 53.4 MB | **74.1 MB** | ⚠️ +39%（见 N5） |

---

## 2. 上轮发现的修复验证（逐条取证）

| 项 | 取证 | 结论 |
|---|---|---|
| C1 panic 静默闪退 | `Cargo.toml` `panic = "unwind"`；`main.rs` 有 `install_panic_log()` 写 `crash.log` | ✅ 机制已改（仍有大量 `unwrap`，见 N6） |
| C2 缓存被当照片扫描 | 扫描器跳过 `lap-thumbnail-cache`；`t_thumb_store` 在 `%LOCALAPPDATA%` | ✅ |
| C3 目录库 1.74 GB | `athumbs` 只存元数据；启动后台迁移 + VACUUM（现在带独占写锁） | ✅ |
| H1 深翻页 | `t_sqlite_paging::defer_page_join` 在树里（6 处引用） | ✅ 实测 15.4 ms |
| H6 搜索 LIKE | `afiles_fts`（11 处引用）+ 迁移 29 + 3 个触发器；≥3 字符走 MATCH | ✅ 但见 N2 |
| M1 路径校验 | `validate_destructive_target` 只接在**文件删除**（`t_cmds.rs:3536/3539`） | 🟡 **部分**（移动/重命名/删文件夹未接） |
| M2 SQL 参数化 | `search_param_tests::search_text_is_bound_not_interpolated` | ✅ |
| M4 clippy | 140 条（`collapsible_if`/`too_many_arguments` 已 allow） | ✅ |
| M5 失败测试 | 467/0 | ✅ |
| M7 启动迁移互斥 | `FILE_REFRESH_LIBRARY_LOCK.try_write()` 等 10 s | ✅ |
| M8 前端测试 | `updateVersion.ts` + 3 用例 + `npm run test:update-channel` | ✅（注：前端原有 59 个 node --test 文件） |
| M3 unsafe FFI | jpeg / heif / libraw 各 1 组畸形输入用例 | 🟡 最小门禁，非 fuzz |
| M6 拆文件 | `t_sqlite_paging.rs` 抽出，`t_sqlite.rs` 14,401 → 14,336 行 | 🟡 刚开始 |
| L1 重复依赖 | 未做 | ⛔ 上游锁文件，动它影响合并 |

---

## 3. 本轮新发现（对我自己改动的反向审计）

### N1 🔴 缩略图缓存每次写入都开连接 + 全分片扫表
`t_thumb_store::put` 每次都 `open_shard()`（新建 SQLite 连接 + 5 条 PRAGMA，含 `journal_mode=WAL`），然后 `trim_shard()` 里 `SELECT SUM(LENGTH(data)) FROM thumbs` —— 对整片做一遍聚合。
- 影响：一次全库扫描约 14.6 万次写入 → 14.6 万次开连接/PRAGMA + 14.6 万次全表聚合；分片越大越慢（O(n²) 倾向）。
- 修正建议：分片连接放进 `OnceLock<Mutex<HashMap<PathBuf, Connection>>>` 缓存；`SUM(LENGTH(data))` 改为进程内计数（写入/淘汰时增减），每 N 次写入或文件超过预算 1.1 倍时才 trim。

### N2 🟠 FTS 触发器对**每一次** afiles 更新都重写索引
`afiles_fts_au AFTER UPDATE ON afiles` 不带 `OF` 列限定；扫描时 `last_scan_time` 等字段更新会触发 7 列文本的 delete+insert。
- 修正建议：改成 `AFTER UPDATE OF name, comments, e_title, e_headline, e_artist, e_copyright, e_software ON afiles`，只在可搜索列变化时重建索引。

### N3 🟠 分片连接没有 `busy_timeout`
`open_shard` 设了 WAL 与 synchronous，但没设 `busy_timeout`。缩略图写入现在是多线程并发的（12 许可），并发写同一分片时会直接抛 `SQLITE_BUSY`，表现为偶发"缩略图没生成"。
- 修正建议：`conn.busy_timeout(Duration::from_secs(5))`。

### N4 🟡 路径校验只覆盖"删除文件"
`validate_destructive_target` 目前只接在 `delete_file_group_with`。`move_file` / `move_file_outside_library` / `rename_file` / `delete_folder` / `delete_folder_permanently` 都还没有。
- 修正建议：在上述命令入口各加一行；`move_to_folder` 的目标目录用同一函数校验（现在它允许任意目录，这正是"移动到资源管理器"的功能，所以只拒根目录/系统目录）。

### N5 🟡 发布体积从 53.4 → 74.1 MB
`panic = "unwind"` 带上了 unwind 表（`opt-level="z"` + LTO 仍 +39%）。
- 判断：为了不再静默闪退，这个代价可以接受；若在意体积，可对 `t_opt` 等非关键 crate 单独降级，或改回 abort + `catch_unwind` 边界（工作量大）。

### N6 🟡 仍有 2,390 处 `unwrap()`（含测试）
C1 从"必崩"降为"线程崩"，但大量 `unwrap` 仍会让命令返回错误/线程中止。非测试代码的 `unwrap` 未逐一审计。
- 建议：CI 加 `clippy::unwrap_used` 的 warn 基线，逐步清理。

### N7 🟢 `search_index_available()` 每次搜索开一次连接
每次按键都 `open_conn()` 查 `sqlite_master`。开销小（~1 ms），但可缓存成 `OnceLock<bool>`。

---

## 4. 技术债优先级（tech-debt 公式）

| 项 | I | R | E | 优先级 | 建议 |
|---|---|---|---|---|---|
| N1 缩略图写入路径 | 4 | 4 | 2 | **32** | 立刻修（约 30 行） |
| N3 busy_timeout | 3 | 4 | 1 | **35** | 立刻修（1 行） |
| N2 FTS 触发列限定 | 3 | 3 | 1 | **30** | 顺手（2 行） |
| N4 路径校验补全 | 3 | 4 | 2 | **28** | 本轮可做 |
| N6 unwrap 清理 | 3 | 3 | 4 | **12** | 持续 |
| M6 继续拆 t_sqlite | 4 | 2 | 5 | **6** | 长期 |
| N5 体积 | 1 | 1 | 4 | **4** | 观察 |
| L1 依赖去重 | 1 | 2 | 3 | **9** | 不做 |

---

## 5. 测试策略现状（testing-strategy）

- Rust：483 个 `#[test]`，**467 通过 / 0 失败 / 11 ignored**。
- 前端：59 个 `node --test` 文件 + 本轮新增 `updateChannel.test.ts`（3 用例）。
- 缺口：
  1. **缩略图缓存库的写入冲突/并发**没有测试（对应 N1/N3）；
  2. **FTS 与 LIKE 结果等价性**没有对照测试（当前只测了"参数不拼进 SQL"）；
  3. **端到端扫描**（临时库 200 张 → 扫描 → 缓存命中 → 目录库体积）没有自动化；
  4. 性能回归（翻页/扫描/缓存 IO）仍靠手工脚本。

---

## 6. 发布检查清单（0.0.5，当前未满足）

- [x] 测试全绿（467/0）
- [x] clippy 基线 140（可接受，建议继续降）
- [ ] **N1/N3 修掉**（否则大库扫描缩略图可能丢图/变慢）
- [ ] N2/N4 修掉
- [ ] 真库冒烟：扫描 / 滚动 / 翻页 / 删缓存 / 全库移动
- [ ] 旧库副本上验证迁移 28/29
- [ ] 0.0.4 包保留为回滚点

---

## 7. 结论

**Verdict：Request Changes（仍不建议发布）**

- 上一轮 Critical/High 全部落地并有取证；测试从 458/3 变为 **467/0**，clippy 从 647 降到 140。
- 但本轮**反向审计自己新增的代码**发现 3 个真问题：缩略图缓存写入路径的开销（N1）、缺 busy_timeout（N3）、FTS 触发器无列限定（N2）——这三个都在我上轮引入的模块里，属于必须修完才能发版的级别（N1/N3 优先级高于上轮任何一项）。
- 修完 N1–N4 后，0.0.5 可以进入打包流程。
