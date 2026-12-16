# LAP Performance Experiment — 审计总报告（四轮合并 + 全项目复核）

审计对象：`C:\Users\Admin\Desktop\lap-dev`，分支 `main`，HEAD `b09c32e3`（第七轮 T18–T24 代码完成后；第六轮复审见 §1d，第七轮执行见 §11）
最后更新：2026-12-16（第七轮执行 `c55d0d64`→`b09c32e3`：T18 依赖分栏、T19 拆 lib、T20 fuzz 目标与夜间 workflow（Linux 首跑待推送后触发）、T21/T22 cast 降至 98、T23 `impl Album` 搬出、T24 组件用例 9 文件 / 34 用例；此前第六轮 `96112d85`→`98882040`、阶段 D 文档 `c55d0d64`、第五轮 `6e674be4`→`0aa249b4`、修复轮 `7472030d`→`030efa20`、合并轮 `ca5ec8cf`）
合并来源：`AUDIT_REPORT.md`（第一轮，`de97694d`）、`AUDIT_REPORT_2.md`（第二轮，`9b4fbe40`）、`AUDIT_REPORT_3.md`（第三轮，`eec8c939`）、`AUDIT_REPORT_4.md`（第四轮 + 收尾轮，`fad425b6`→`521dd24b`）
合并后：分轮报告已删除，原文可从 git 恢复（`git show 521dd24b:AUDIT_REPORT_4.md` 等）。`521dd24b` 之后的修复轮（`ca5ec8cf` 合并报告、`52076c55`+`e5e35288` 让 CI 真阻断并接线 47 个测试文件、`16f8bba2`→`ff3be38d` 和解最后 13 个测试文件、`7472030d`→`030efa20` 做掉 N4–N12）已全部回填进本报告。

本报告 = **四轮结论去重合并** + **以 HEAD `030efa20` 为基准的复核**。凡"已修"条目都给出当前代码位置或实测数字；凡"未修"条目给出为什么还没修、卡在哪。

状态图例：

| 标记 | 含义 |
|---|---|
| ✅ | 已修复，且本轮在 HEAD 上复测/取证 |
| 🟡 | 部分修复，剩余范围已量化 |
| ⛔ | 未修（判定为跟踪项或已接受） |
| 🔵 | 本轮新发现（四轮均未覆盖） |

---

## 1. 基线快照（2026-12-16，第七轮完成后 HEAD `b09c32e3`；第六轮复审见 §1d，第七轮执行见 §11）

> `521dd24b..ff3be38d` 只改前端、CI 与文档（无 `.rs` 改动），因此 Rust 侧指标沿用 `521dd24b` 的实测；前端四套门禁（typecheck / component / test:all / test:locales）在 `ff3be38d` 上重跑。修复轮（`7472030d`→`030efa20`）动了 `.rs`（`t_utils::authorize_directory_scope`）、`tauri.conf.json`、capabilities、CI 与依赖，因此 Rust 三套门禁与前端五套在该 HEAD 上重跑，结果见下表与下方命令块。
>
> 之后合并上游 `julyx10/lap` 的 11 个提交（`f6875ce0..fbc4106a`，含 IPTC 位置字段与 Edit Location 重做、dedup 忽略 JPEG 元数据、视图焦点记忆等）再补两个收尾提交（`038269b2` clippy、`7ede9a4c` 前端测试基线），**下列数字已在该 HEAD 重跑**：Rust 476 → 490 通过（上游新增 14 个用例）、`clippy -D warnings` 与 `count_unwraps` 基线不变（0 / 166）；前端 `test:all` 在合并后一度把上游新文件 `viewFocus.test.mjs` 漏在门禁之外（详见 §1b.4 S1），补回后 537 → **554 用例 / 60 个文件**；`tauri.conf.json`、capabilities、`Cargo.toml` 在上游同步中未被改动，CSP 与能力面收窄保持原样。

> 第五轮计划的两阶段随后执行到 `0aa249b4`（阶段 1：运行期日志 + 4 处静默失败上报 + 22 处危险 cast 收敛；阶段 2 的 T5/T16：前端类型门禁三套归零）。这批提交只动前端、CI 与文档，**没有 `.rs` 改动**，所以下表 Rust 行仍沿用 `7ede9a4c` 的实测值；前端门禁则在该 HEAD 重跑，见下面的命令块。
>
> 第六轮（§10）随后把阶段 A/B/C 全部做完到 `cf094c47`：T2 启动期 pending 计数 + 告警去重、T3 迁移 31 的 FTS 重建改分块、T17 切片测试助手、T7 组件用例 3→6 文件、T6 truncation 121→78、T8 `impl Person`/`Face` 搬出 `t_sqlite.rs`（新增 `t_sqlite/person.rs` 829 行）、T15 `Home` chunk 480.56→42.42 KB。下表与命令块已在该 HEAD 重跑；Rust 侧测试 493→**495**（T2/T3 各 1 条新用例）。
>
> 阶段 D 随后完成 **T10–T13**（`8de64318` T11、`7f7c9dca` T10、`98882040` T12，T13 见 §10 实测）：T11 把 pedantic 从 4,843 降到 **3,052**（原始口径；去重 2,428→1,508）；T10 用 `playwright-core` + 系统 Edge 跑通了 `tagFilter.browser.test.mjs` 并加了独立 CI job；T12 加了每周依赖漂移 workflow 与 `cargo tree -d` 基线（333 条）；T13 做了 `opt-level` 体积对比。**T9（cargo-fuzz）仍阻塞**，原因见 §10。阶段 D 不新增 Rust 单测，`cargo test` 仍是 495。
>
> 第六轮复审（在 `c55d0d64` 上重跑全部门禁，见 §1d）：全部通过，数字与阶段 D 结束时一致；仅把下表 `Rust 源文件 / 行数` 回填为 T11 机械修后的 **70,556**（`t_sqlite.rs` 12,748、`t_sqlite/person.rs` 825）。
>
> 第七轮（§11）随后执行完成到代码 HEAD `b09c32e3`：T18 依赖漂移按已知/新公告分栏（离线验证通过；远程 `workflow_dispatch` 待推送后首跑）、T19 拆出 `src/lib.rs`（bin 剩 9 行，CI 改跑 `cargo test --lib`）、T20 新增 3 个 fuzz 目标与 `fuzz-nightly.yml`（Linux CI 首跑待触发）、T21/T22 把危险 cast 从 208 降到 **98**（21/33/44）、T23 `impl Album` 搬出为 `t_sqlite/album.rs`（`t_sqlite.rs` 12,748→**12,002**）、T24 组件用例 6→**9 文件 / 34 用例**。下表与命令块已在该 HEAD 重跑（Rust **66 文件 / 70,641 行**；测试仍 495）。

> 口径说明：下表 LOC 自本轮起按 `src-tauri/src/**/*.rs` 的物理行（含空行）统计，与早前口径不同，该行不做纵向比较。

| 指标 | 第一轮 | 第二轮 | 第三轮 | 第四轮 | **本轮** |
|---|---|---|---|---|---|
| Rust 源文件 / 行数 | 57 / 61,801 | 58 / 62,160 | 61 / 67,412 | 61 / 63,026 | **66 / 70,641**（第七轮完成后实测；新增 `src/lib.rs` 878 行、`t_sqlite/album.rs` 759 行、`t_sqlite/person.rs` 830 行；口径见上） |
| 全量测试 | 458 通过 / 3 失败 | 467 / 0 | 470 / 0 | 472 / 0 | **495 / 0 / 11 ignored**（29.53 s；`cargo test --lib`） |
| clippy（默认 lint） | 324 | 140 | 150 | 0 | **0**（`-D warnings`） |
| clippy pedantic+nursery | 未测 | 未测 | 未测 | 5,047 | **2,834**（`--all-targets` JSON 口径）/ **1,401**（按 code+文件+行+消息去重）——第七轮 T21/T22 再清 110 条 cast 相关；T11 后 `uninlined_format_args` 1,345→0 |
| cast 三类（trunc+sign+wrap） | 未测 | 未测 | 未测 | 731 | **98**（21+33+44，CI 数量锁去重口径）；第七轮 T21/T22：trunc 78→**21**、sign 58→**33**、wrap 72→**44** |
| 生产 `unwrap/expect/panic!` | 未测 | 未测 | 177 | 166 | **166 ≤ 166**（门禁绿） |
| RustSec | 未测 | 未测 | 44 项 | 2 项 | **2 项**（同一公告源） |
| 前端依赖漏洞 | 未测 | 未测 | 47（31 high） | 0 | **0**（`pnpm audit --prod`） |
| 重复 crate 版本条目 | 129 | 未测 | 未测 | 193 | **333**（`cargo tree -d --prefix none --format "{p}"` 去 `(*)`/`Lap` 行后 sort -u，= `scripts/cargo_tree_duplicates.baseline.txt`；早前 139/136 为未去重口径） |
| `#[tauri::command]` | 246 | 246 | 236 | 246 | **249** |
| `unsafe` | 81 | 84 | 84 | 66 | **63**（`unsafe {` / `unsafe fn`） |
| TODO / FIXME / HACK | 0 | 0 | 0 | 0 | **0** |
| 前端 XSS 面（v-html/innerHTML/eval） | 0 | 0 | 0 | 0 | **0 / 0 / 0** |
| release 二进制 | 53.4 MB | 74.1 MB | — | 75.68 MiB | **79,356,928 B**（现行 `opt-level="z"`；T13 测得 `"s"` 为 85,061,120 B，+7.2%，不切换，§10） |
| 前端组件测试 | 无 | 无 | 无 | 3 文件 / 8 用例 | **9 文件 / 34 用例全绿**（第七轮 T24 新增 `EditCaptureMetadataDialog` 5 例、`TaggingDialog` 5 例、`AlbumEdit` 5 例；`DedupPane` 挂载桩超 200 行按计划退化为 `AlbumEdit`） |
| 前端 node --test 接线 | 19 / 60 文件 | 19 / 60 | 19 / 60 | 19 / 60 | **72 / 72 文件全覆盖**（`test:all` 61 文件 / 559 用例 + `test:locales` 1 文件 / 2 用例 + `test:browser` 1 文件 / 1 用例（T10）+ `test:component` 9 文件 / 34 用例，全绿；顶层 63 + 组件 9） |
| CI 是否阻断 | 否 | 否 | 否 | 否（作业级 `continue-on-error`） | **是**（作业级开关已删除） |
| 前端类型门禁 | 无 | 无 | 无 | 有（覆盖 44 个 .ts） | **三套全绿**：`tsc`（`.ts` 5,921 行）/ `checkJs`（`.js` 3,996 行）/ `vue-tsc`（87 个 SFC 的 `<script>` 31,970 行），合计 41,887 行 = 前端 68%，见 R6 |
| 前端类型棘轮基线 | — | — | — | — | **`.js` 0**（696→488→12→9→0）、**`.vue` 0**（278→0），两个 `TYPE_ERRORS_*_BASELINE.txt` 只降不升 |
| CSP（`app.security.csp`） | 无 | 无 | 无 | 无 | **有**：`default-src 'self'`，只放开 thumb/preview/asset 自定义协议、`127.0.0.1:*` 回环媒流、`blob:`/`data:`、三家地图瓦片域名、`api.github.com`、`ipc:`；`withGlobalTauri` 已关 |
| capabilities 授予面 | 未审 | 未审 | 未审 | 未审 | **fs/shell 整插件移除**（Cargo 依赖 + `init()` + 全部权限），`process` 收窄为 `allow-restart`；asset scope = `$APPCACHE/**` + 运行时注册的相册根 |

本轮实跑命令与结果（`b09c32e3` 第七轮完成后重测）：

```text
cargo clippy --all-targets -- -D warnings                    → 0 警告
cargo test --lib -- --test-threads=1                         → 495 passed / 0 failed / 11 ignored (29.53s)
python scripts/count_unwraps.py --check                      → ok: 166 <= 166
python scripts/count_casts.py <pedantic.json>                 → trunc 21 / sign 33 / wrap 44（全部 = 基线）
cargo clippy --all-targets -- -W clippy::pedantic -W clippy::nursery → 2,834 条原始 / 1,401 条去重（T21/T22 后；阶段 D 为 3,052 / 1,508）
cargo audit --no-fetch                                       → 本地缓存 1,651 条公告：2 vulnerabilities（quick-xml 0.37.5 的 RUSTSEC-2026-0194/0195，见 R5）；完整拉取仍由 .github/workflows/dependency-watch.yml 在 CI 跑
cargo tree -d --prefix none --format "{p}"（去 (*)/Lap 后 sort -u）→ 333 条 = 基线 333 条（diff 为空）
pnpm install --frozen-lockfile                               → 通过（corepack → pnpm 12.29.0）
pnpm run typecheck                                           → 0 错误
pnpm run typecheck:js                                        → 0 错误（基线 0，696→0）
pnpm run typecheck:vue                                       → 0 错误（基线 0，278→0，全量 8.9 s）
pnpm run test:component                                      → 9 files / 34 tests passed
pnpm run test:all                                            → 559 passed / 0 failed（61 个文件）
pnpm run test:locales                                        → 2 passed / 0 failed（基线已收紧到 37）
pnpm run test:browser                                        → 1 passed（tagFilter Escape 顺序，playwright-core 1.66.0 + 系统 Edge headless，~2.07 s）
pnpm run build                                               → 通过；Home chunk 42.42 KB（gzip 13.68），Content 独立成 433.29 KB 懒加载块
pnpm audit --prod                                            → No known vulnerabilities
```

---

## 1b. 上游同步复审（2026-12-16）

把上游 `julyx10/lap` 在 `7e658409` 之后的 11 个提交合进 `main`（`f6875ce0..781dfe31`）后，只针对"这次合并新带进来的东西"重新取证，不重复四轮已有结论。

### 1b.1 体量与面变化

| 指标 | 合并前 | 合并后 |
|---|---|---|
| Rust 源文件 / 行数 | 62 / 63,450 | **63 / 65,675**（上游 +2,035 行；query 限长、dedup 回归、`t_log` 与阶段 1 改动 +190 行） |
| `#[tauri::command]` | 247 | **249**（新增 `edit_capture_metadata`、`search_geo_locations`） |
| clippy pedantic+nursery | 4,802 | **4,843**（+41，去重后 2,428） |
| cast 危险三类 | 452 | **458**（+6，全在 `cast_possible_truncation`） |
| 最大单文件 `t_sqlite.rs` | 12,294 行 | **12,524 行**（+230，占 Rust 19.1%） |
| 新增前端测试文件 | — | `tests/viewFocus.test.mjs`（14 用例） |
| 前端运行期依赖 | — | **无新增**（`package.json` 只加了一条 `test:views` 脚本） |
| `v-html/innerHTML/eval` | 0 / 0 / 0 | **0 / 0 / 0** |
| TODO / FIXME / HACK | 0 | **0** |
| CSP / capabilities / `Cargo.toml` | 见 §1 末两行 | **未改动**（`git diff` 为空，审计收窄原样保留） |

### 1b.2 新增 IPC 面复审

- `edit_capture_metadata`：只接受 catalog 内的 `file_ids` + 结构化 `changes`，日期走 `format_capture_timestamp`（拒绝越界年份）、GPS 走 `validate_gps_coordinates` + `is_finite` 校验，非法 `date_mode`/`gps_mode` 直接报错；函数本身**只改库、不碰文件**，落盘仍走既有的 XMP writeback 队列（`validate_destructive_target` 所在的那条路径），没有新开旁路的文件写入面。
- `search_geo_locations`：查询走内存城市库 `GEOCODER.search_by_name`（无 SQL 拼接），`limit` 被 `clamp(1, 30)`，返回结构体只回地理名称与坐标，不回文件路径。**`query` 已限长**：`normalized_geo_query` 先 `trim`，超 **120 字符**（按 `chars()` 计，不按字节，所以 120 个汉字不被误杀）直接返回 `Search query is too long`，空白串走 `Ok(vec![])` 不进 `spawn_blocking`；前端该调用点已有 try/catch（失败即清空候选），不会把错误弹给用户。

### 1b.3 数据层复审（合并最容易埋雷的地方）

- **迁移版本号冲突**：上游把 IPTC 位置列写成它的 `28`，与我们的排序索引(28)/FTS5(29)/触发器收敛(30) 撞号 → 改判 **31**。`check_and_migrate` 的 `user_version` 断言从 30 同步到 31，迁移用例（18 个）全绿。
- **迁移 31 幂等**：逐列 `table_has_column` 判断后 `ALTER TABLE`，只在新加列时把 `metadata_pending=0` 置 1 触发回填（"迁移已跑完但版本没落盘"的重复执行不会重复回填，有专门用例 `iptc_location_migration_schedules_metadata_backfill` 锁住）。
- **FTS5 索引扩到 12 列**：这是合并里的**语义陷阱**。上游把位置字段塞进 `LIKE` 兜底；我们的搜索在 ≥3 字符时**只走 FTS**，若索引不扩列，搜"Kyoto"会静默无结果，而 1–2 字符反而能搜到。处理：`SEARCH_INDEX_COLUMNS` 单一来源 + `rebuild_search_index`，迁移 31 在加列后重建索引与三个触发器。
- **列号对齐**：`build_base_query` 被上游重新加回 `t_sqlite.rs`（我们已拆到 `t_sqlite_query.rs`），保留拆分版并在尾部追加 5 列，`from_row` 的 66–70 与 `companion_size=64`/`live_photo_video_name=65` 一起对齐；重复实现已删除。
- **类型宽度**：`EmbeddedText` 由 5 扩到 10（`t_xmp_queue.rs`），XMP 后台队列透传位置字段，`import_scanned_xmp` 的 10 元组解构一致。

### 1b.4 合并暴露的四类问题（均已修）

| # | 问题 | 证据 | 处置 |
|---|---|---|---|
| S1 | 新测试文件 `viewFocus.test.mjs` **没进 `test:all`**，N2（"每个测试文件都要进门禁"）被合并复发 | `package.json` 只有单独的 `test:views` 脚本 | 加进 `test:all`：59 → **60 个文件 / 554 用例**，覆盖率回到 61/65 + 3 个组件用例（仅 `tagFilter.browser` 需 Playwright） |
| S2 | 上游 `captureMetadata.test.mjs` 仍断言 #643 之前的 `file-info-grid`（组件已删该 class），上游自身为红 | `EditCaptureMetadataDialog.vue` 与上游 `67abd86a` 逐字节相同 | 断言改为"经纬度输入在 MapView 之前、Clear 在 Cancel 之前"，保留原意不锁死旧 DOM |
| S3 | 仓库级 `core.autocrlf` 曾为 true：`git am` 把工作区写成 CRLF 而 blob 是 LF，**3 个按 `\n}\n` 切源码的测试直接红** | `tests/cullingPersistence.test.mjs` 的 `indexOf('\n}\n')` | 仓库级 `core.autocrlf=false` + 工作区 619 个文件归一回 LF（blob 0 差异） |
| S4 | 上游 dedup 代码带 2 处 `-D warnings` 报点（`needless_borrow` ×2、`field_reassign_with_default`） | `cargo clippy --all-targets -- -D warnings` | 合并内修掉（`038269b2`），门禁回到 0 |

### 1b.5 残余风险（未修，按严重度）

1. **中**：迁移 31 会让**已升级的老库**重建一次 FTS5 索引（406k 行库按迁移 29 的实测是一次性重建成本），升级首启会慢一拍；只影响一次，不做增量优化。

> 原本列在这里的另外两条已闭环：
> - `search_geo_locations` 的 `query` 未限长 → 120 字符上限 + 按字符计 + 超限报错（§1b.2）；
> - dedup「忽略 JPEG 元数据」缺我们的回归 → 已补两条：Rust 侧 `ignore_jpeg_metadata_only_relaxes_jpegs_and_leaves_full_hash_dedup_untouched`（开/关两态各起一个内存库，断言关闭时只按整文件哈希分组、开启时只多出一个 `jpeg:{content_hash}` 组、PNG 组的成员与体积在两种模式下完全一致 —— 即该开关**只**放宽 JPEG），以及前端 `dedupKeep.test.mjs` 里对 `ignoreJpegMetadata` 默认值必须为 `false` 的棘轮（默认开启会让所有用户被动改变"什么算重复"）。

---

## 1c. 第五轮：运行时行为审计（2026-12-16）

前四轮与 §1b 的取证集中在「静态面」（依赖、权限、SQL 拼接、i18n、门禁接线）。本轮换轴，只查**运行时行为**：并发写入、迁移原子性、静默失败、破坏性操作的守卫覆盖面。方法是读连接工厂/迁移执行器/写回路径的**调用点**并逐个核对语义，凡是能用「代码里没有这个调用」证伪的假设都写进 §1c.5。

### 1c.1 并发与持久化：三个假设全部证伪（已验证安全）

| 担忧 | 取证 | 结论 |
|---|---|---|
| 多写入者撞 `SQLITE_BUSY` | 四个连接工厂（`t_sqlite::setup_conn`、`t_storage:153`、`t_thumb_store:80`、`metadata/writeback:653`）**都**显式设了 `busy_timeout`（5 s，写回 1 s）；`PRAGMA journal_mode=WAL` + `synchronous=NORMAL` + `foreign_keys=ON` 在 `setup_conn` 里成组设置 | 不会立刻抛 locked，等待有上限 |
| 迁移中途失败会留半成品库 | `check_and_migrate`（`t_migration.rs:442`）每条迁移都在 `tx` 内执行，`user_version` 与 DDL 在**同一事务**里 `pragma_update`（717/726/734/753/764/777/802 行）；测试断言迁移后 `user_version=31` | 迁移是全或无 |
| 连接池会漏连接/涨爆 | `CONN_POOL: Mutex<Vec<(String, Connection)>>`（10310），只在路径匹配时复用、库切换时 `clear_conn_pool` 清空，`PooledConn` 在 Drop 归还 | 池**无高水位上限**（按峰值并发增长），当前并发受 worker 数约束，记为观察项而非缺陷 |

### 1c.2 破坏性操作的守卫：两条闸门，覆盖面已核对

- 目录级：`t_utils::authorize_directory_scope` 5 个调用点，逐个核对到函数：`add_album`（新建相册，`t_cmds.rs:688`）、`select_folder`（选择目录，898/918）、`relink_album`（相册重定位，`t_utils.rs:1263`）、`restore_album_scopes`（启动恢复相册作用域，1291）。
- 文件级：`t_utils::validate_destructive_target`（`t_utils.rs:781`）9 个调用点，逐个核对到函数：`validate_folder_delete`（文件夹删除，1090）、`rename_file_impl`（改名，2123）、`move_file`（移动，源+目标，2199–2200）、`move_file_outside_library`（跨库移动，2349–2350）、`delete_file_group`（单组删除，3563/3566）、`delete_resolved_files`（多文件删除，4064/4078）。
- 结论：删除（单组/多文件/文件夹）、改名、移动（库内/跨库）都能追到文件级闸门，没有"裸删/裸移"路径。

### 1c.3 新发现（3 项，全部低危）：静默失败

| 编号 | 位置 | 现象 | 后果 |
|---|---|---|---|
| V1 🟡 | `t_sqlite.rs:4784` | `clear_metadata_pending` 的 `UPDATE ... SET metadata_pending = 0` 结果被 `let _ =` 丢弃 | 若该行更新失败，文件永远停在 pending，每次扫描/启动都会重做一次 XMP 合并（性能，非数据损坏） |
| V2 🟢 | `t_sqlite.rs:9590`、`9955` | 人物头像缓存 `UPDATE persons SET thumbnail` 被 `let _ =` 丢弃 | 头像缓存不更新，下次重新生成；自愈 |
| V3 🟢 | `t_thumb_store.rs:208-212` | 缩略图 `DELETE` 被 `let _ =` 包裹，外层 `with_shard` 的 Result 也丢弃 | 删除失败会留旧缩略图；缓存按 mtime/哈希校验，不影响显示正确性 |

三处都是「缓存/标志位」而非用户数据，属于**可观测性缺口**而不是正确性缺陷：失败时既无日志也无返回值，出问题时无法从日志判断。

> **已修（§9 T1）**：4 处失败现在都写 `WARN` 到 `<LOCALAPPDATA>\com.julyx10.lap\lap.log`（2 MiB 轮转一次）并同时 echo 到 stderr，由新增的 `t_log.rs` 提供；标志位与缓存的返回值语义未动，所以只增加可观测性。

### 1c.4 元数据写回：补偿事务成立，崩溃窗口仍在

- `apply_setting`（`metadata/writeback.rs:476-486`）：先 `UPDATE axmp_sync_control`，再 `persist(enabled)` 落配置文件，`commit` 失败则 `persist(previous)` 回滚配置 —— **补偿事务**，避免"库说关、配置说开"。
- 残留窗口：进程在 `persist(enabled)` 与 `tx.commit()` 之间被杀，配置为开、库内为关；下次 worker 访问时按"非活动库沿用全局偏好"自愈（注释 470 行），影响是一次不同步，不是丢数据。
- `copy_metadata_to_output`（`t_image.rs:1026-1059`）写的是**编辑导出副本**且先做了源文件备份（1006-1015），直写目标文件不构成原图风险；`catch_unwind` 仍包着 `little_exif` 的解析。

### 1c.5 本轮否证的假设（写下来避免下轮重复查）

1. **位置字段缺索引会导致慢查询** —— 否证：`e_city/e_state/e_country/e_country_code` 只出现在 SELECT 列表与 `UPDATE ... SET`，**没有出现在任何 WHERE**（全库 grep 确认），不参与过滤，不需要索引。
2. **构建产物带 sourcemap 泄露源码** —— 否证：`vite.config` 里 `build.sourcemap: false`，`dist/**/*.map` 数量为 0。
3. **RAW 预览缓存写入非原子会留半截文件** —— 否证：`write_raw_preview_disk`（`t_image.rs:2052-2059`）是 temp + rename，且末尾 `remove_file(temp)` 兜底；即使失败也只是缓存未命中。

### 1c.6 本轮度量补充（口径写明，便于下轮对比）

| 指标 | 值 | 口径 |
|---|---|---|
| `SELECT *` | **0** | `src-tauri/src` 全量，忽略大小写 |
| `unsafe` | **83 行**（66 个 `unsafe {}`，0 个 `unsafe fn/impl`） | 全部集中在 FFI/GPU 解码 |
| `Command::new` | **19**（exiftool ×3、sips ×2、powershell ×2、open ×2、ffmpeg、gst-inspect-1.0、explorer、nice、reg 等） | 见下"已验证" |
| `TODO/FIXME/HACK` | Rust **0**、前端 **1**（`components/Image.vue`） | 命中行数 |
| 前端 `console.log(` | **0**（清理前 61） | 见 V4 |
| `v-html`/`innerHTML`/`dangerously` | **0 / 0 / 0** | 与四轮一致 |
| 迁移与库结构 | 28 条迁移（版本 1–5、9–31，跳 6/7/8）、**28 个索引**（含 3 个唯一索引）、9 个触发器 | `t_migration.rs` |
| 前端产物 | `dist` 3.56 MB / 101 个资源；最大 `Home` chunk **469.5 KB**、`Video` 282.4 KB、CSS 275.9 KB | `vite build` 产物 |

**新增低危 V4 🟢**：`src-vite/src` 里有 **61 处 `console.log(`**，且 `vite.config` 没有 `esbuild.drop: ['console']` —— 生产包里会带着这些调试输出（压缩但未剔除）。不影响功能，但会在用户控制台刷日志、也可能把路径/文件名打进 devtools。

> **已修（§9 T14）**：61 处拆成两类处理 —— **28 处纯调试输出删除**，**33 处 `catch` 里的失败上报从 `console.log` 升级为 `console.error`**（原来把错误当调试信息打，属于同一类可观测性缺陷）；`vite.config` 另加 `esbuild.pure: ['console.log','console.debug']` 兜底。实测构建产物 `console.log` = **0**、`console.error` = 19，`test:all` 仍 555/0（`thumbnail-scheduler.test.mjs` 的假 console 补了 `error` 收集）。

**已验证（本轮核对，非缺陷）**：
- 19 处子进程调用里唯一走 shell 的 2 处 PowerShell 都不拼接用户输入 —— `t_startup.rs:174-179` 的 URL 由编译期 `arch` 常量拼出；`t_utils.rs:1396-1400` 把路径走 `LAP_APP_PATH` 环境变量传给固定脚本。其余（exiftool/ffmpeg/sips…）都是 `Command` 参数数组，不经 shell。
- `cargo audit` **本轮不可用**：advisory-db 拉取超时（沙箱内外一致）。因此 §4 R5 的 `quick-xml` 结论仍是第三轮的数据，不是本轮复测；这也是 §9 T12 要改成"周快照"的原因。
- `cargo tree -d` 本轮实测 **136** 个顶层重复条目 / **56** 个重复包名（前五：`windows-sys` ×5、`windows` ×5、`windows-core` ×4、`windows-strings` ×4、`windows-result` ×4），比 §4 记的 139 略降。

### 1c.7 本轮未发现

- **0 个阻断项、0 个高危项**。
- 新增 **4 项低危**（V1–V3 静默失败 + V4 `console.log` 残留），已并入 §9 阶段 1。
- 静态度量与门禁数字见 §1 表格（本轮复跑结论：clippy 0、`cargo test` 493/0、unwrap 166、cast 锁 121/58/72、前端 `test:all` 555/0）。

---

## 1d. 第六轮复审（2026-12-16，HEAD `c55d0d64`）

对阶段 D 收尾后的 HEAD 做一次不写代码的复核：重跑全部门禁、核对报告与 `PROJECT_STATUS.md` 的口径、检查 T12 新 workflow 的首跑条件与 T9 的阻塞条件。**结论：可发布判定不变（0 阻断），门禁全绿；发现 1 个跟踪流程缺陷（T12 首跑会因已跟踪公告开 issue）+ 3 处报告口径滞后（已在本轮回填）。**

### 1d.1 门禁复跑（全部通过）

| 门禁 | 实测 | 与阶段 D 记录 |
|---|---|---|
| `cargo clippy --all-targets -- -D warnings` | 0 告警 | 一致 |
| `cargo test --lib -- --test-threads=1` | 495 passed / 0 failed / 11 ignored（30.05 s） | 一致 |
| `python scripts/count_unwraps.py --check` | 166 ≤ 166 | 一致 |
| `count_casts.py`（pedantic JSON） | trunc 78 / sign 58 / wrap 72 | 一致 |
| pedantic+nursery | 原始 3,052 / 去重 1,508 | 一致 |
| `pnpm install --frozen-lockfile` | 通过（122 ms） | — |
| `pnpm run typecheck` / `:js` / `:vue` | 0 / 0 / 0 | 一致 |
| `pnpm run test:all` | 559 passed / 0 failed（61 文件） | 一致 |
| `pnpm run test:component` | 6 文件 / 19 用例全绿 | 一致 |
| `pnpm run test:locales` | 2 passed / 0 failed（棘轮 37） | 一致 |
| `pnpm run test:browser` | 1 passed（约 2.07 s，playwright-core + 系统 Edge headless） | 一致 |
| `pnpm run build` | 通过（1.74 s）；`Home` 42.42 KB，`Content` 433.29 KB 懒加载块 | 一致 |
| `pnpm audit --prod` | No known vulnerabilities | 一致 |
| `cargo tree -d --prefix none --format "{p}"` 对基线 | 333 = 333，新增/缺失均为空 | T12 自检通过 |

### 1d.2 复核发现

1. 🔵 **T12 的 `dependency-watch.yml` 首跑必开 issue**：`cargo audit` 在 `quick-xml 0.37.5` 的两条公告（RUSTSEC-2026-0194/0195，R5 已跟踪）存在时必然返回非 0，workflow 的 `if: audit.status != '0' || drift == '1'` 会把它当新漂移，每周开/追加 issue，淹没真正的新公告。本机 `cargo audit --no-fetch` 已可用本地缓存（1,651 条公告）复现：2 vulnerabilities（同一上游）。处置列入 §11 T18：在 workflow 侧把「已知 2 条」与「新公告」分开；注意 `.gitignore` 第 5 行忽略 `.cargo/`，若走 `audit.toml` 方案须加负向规则。T18 修完后用 `workflow_dispatch` 手动首跑验证一次。
2. 🟡 **报告口径滞后**：T11/T8/T10 之后仍有旧数字（§1 的 Rust 行数、§4 R1 的各文件行数、§7 的 pedantic 与 `test:all` 数字、§8 的「阶段 D 仍是跟踪项」与 62/66、§9 的「阶段 3 全部未开始」），以及 §4 R2 仍写「Playwright 明确不引入」与 T10 的 `playwright-core` 单用例矛盾。本轮已逐一回填/改写（见 §1、§4、§7、§8、§9）。
3. **T9 阻塞条件复核**：`Lap` 是 binary-only crate（`src-tauri/src/main.rs` 864 行、48 个 `mod`，`Cargo.toml` 无 `[lib]`、无其他 bin），`cargo fuzz` 无法把 `t_heif`/`t_libraw`/`t_jpeg` 当依赖解析；本机只有 stable 工具链且 cargo-fuzz 不支持 Windows。解锁路径成立但必须先拆 lib（§11 T19 → T20），不能用「写个 fuzz 目录」冒充完成。
4. **`browser-tests` job 的 submodule 依赖**：`.gitmodules` 只有 `src-tauri/third_party/{LibRaw,libjpeg-turbo,libheif,libde265}`；该 job 只跑 Node 层浏览器用例、不编译 Rust，不做 `submodules: recursive` 无影响。

### 1d.3 结论

- 0 阻断项；0 高危项；门禁与基线数字与 §1 表格一致。
- 新增 1 项流程缺陷（T12 首跑，列入 §11 T18）与 3 处文档漂移（已修）。
- 下一轮工作见 §11（T18–T24）。

---

## 2. 四轮审计时间线

| 轮次 | HEAD | 方法学增量 | 结论 | 该轮新增问题数 |
|---|---|---|---|---|
| 第一轮 | `de97694d` | 静态度量 + clippy + 全量测试 + 真机实测 | Request Changes（H6/M5/C1 阻断发布） | C1–C3、H1–H9、M1–M8、L1–L3 |
| 第二轮 | `9b4fbe40` | 反向审计上一轮自己写的代码 | Request Changes（N1/N3 优先级高于上轮任何项） | N1–N7 |
| 第三轮 | `eec8c939` | 首次引入 cargo-audit + pnpm audit + unwrap 剥离统计 | 良好，无阻断项 | F0–F6 |
| 第四轮 | `fad425b6` | 许可证全量、`tree -d`、pedantic 全量、cast 定向、动态 SQL 溯源、执行面 | 无新增阻断项；只剩系统性上限 | F1–F8 + G1–G7 |
| 收尾轮 | `521dd24b` | 把剩余项逐条做掉（L2/N7/M1/C1/M2/M3/F4 + M6 第一刀 + M8） | 阻断项清零 | — |
| **本次复核** | `521dd24b` | 四轮合并 + 全项目文件复查（含此前未覆盖的 CI/权限/i18n/测试接线） | 阻断项 0；新增 12 项非阻断缺陷 | **N1–N12（见 §5）** |
| **本次复核（续）** | `ff3be38d` | 和解 N2 遗留的 13 个测试文件，并在该 HEAD 上重跑前端四套门禁 | 阻断项 0；N1/N2/N3 全部闭环 | —（未新增；1 处产品小修：`fileMenu.ts`） |
| **N4–N12 修复轮** | `030efa20` | 逐项取证后按「配置/CI/文档」三类落刀（`7472030d` 安全面、`5c4d98e8` 更新通道、`030efa20` CI） | 阻断项 0；N4–N7/N9/N11/N12 全部闭环 | — |
| **第五轮** | `8a3d24a1` | 换轴：只看运行时行为 —— 并发写入（4 个连接工厂）、迁移原子性、静默失败、破坏性守卫覆盖面；并主动否证 3 个假设 | 阻断项 0、高危 0；新增 4 项低危 | **V1–V4（见 §1c）** |
| **第五轮计划执行** | `6e674be4` → `0aa249b4` | 按 §9 落地：阶段 1（轮转日志、4 处静默失败上报、`console.log` 清零）与阶段 2 的 T5/T16（`.js` + `.vue` 类型门禁，696→0 / 278→0） | 阻断项 0；门禁由「五套」扩到「七套」，且全部归零 | 无新增风险；顺带修掉 4 处上游死引用（R6 附注） |
| **第六轮计划执行** | `96112d85` → `cf094c47` | 按 §10 落地阶段 A/B/C：T2 启动期 pending 计数 + 告警去重、T3 FTS 重建分块、T17 切片测试助手、T7 三个破坏性弹窗用例、T6 truncation 121→78、T8 `Person`/`Face` 搬出（781+35 行）、T15 `Home` chunk 480.56→42.42 KB | 阻断项 0；Rust 测试 493→495，前端 `test:all` 555→559、组件用例 8→19 | 新增 1 个 Rust 模块（`t_sqlite/person.rs`）；`CAST_BASELINE` 与 4 个文档同步下调 |
| **第六轮阶段 D** | `8de64318` → `98882040`（+T13） | T11 pedantic 机械修（4,843→3,052 原始 / 2,428→1,508 去重）、T10 `test:browser`（playwright-core + Edge）+ 独立 CI job、T12 周依赖漂移 workflow + 333 条 tree 基线、T13 release 体积实验（只测量） | 阻断项 0；`cargo test` 495、clippy 0、cast 208 不变；`test:browser` 1 passed | T9（cargo-fuzz）仍阻塞（无 lib 目标 + Windows 无 libFuzzer + 无 nightly）；`cargo audit` 只可在 CI 运行 |
| **第六轮复审 + 第七轮计划** | `c55d0d64` | 重跑全部门禁、核对 T12 基线（333=333）、检查 `dependency-watch` 首跑条件与 T9 阻塞路径 | 阻断项 0；门禁全绿；T12 首跑会对已跟踪公告开 issue（列入 §11 T18），3 处口径滞后已回填 | 1 个流程缺陷（T12 首跑，见 §1d） |
| **第七轮计划执行** | `c55d0d64` → `b09c32e3` | 按 §11 落地 T18 已知/新公告分栏、T19 拆 `lib.rs`、T20 fuzz crate + nightly workflow、T21/T22 cast 208→98、T23 `impl Album` 搬出、T24 组件用例 9 文件 / 34 用例 | 阻断项 0；clippy 0、`cargo test --lib` 495/0/11 ignored、unwrap 166、cast 21/33/44（≤ 基线）、组件 34 用例全绿 | T18 远程 `workflow_dispatch` 与 T20 Linux CI 首跑待推送后执行（按约束未 push）；T9 阻塞在 T19/T20 首跑验证后解除 |

四轮共记录 **52 个独立问题**，其中 **42 个已闭环**（含本轮回测）、**10 个仍未修**（§4），另本轮新增 **12 个**（§5）：**12 项全部闭环**（N1/N2/N3 在 `ff3be38d` 前完成，N8/N10 随文档与清理完成，N4–N7、N9、N11、N12 在修复轮 `7472030d`→`030efa20` 完成）。第五轮（§1c）**未新增阻断项**，新增 3 项低危静默失败（V1–V3）。

---

## 3. 问题总账（按主题合并去重）

### 3.1 崩溃与稳定性

| 编号 | 问题 | 首见 | 状态 | 当前取证 |
|---|---|---|---|---|
| C1 | `panic = "abort"` + 无控制台 → 任何 panic 静默闪退（真实发生过「添加图片库必崩」） | 一 | ✅ | `Cargo.toml` `panic = "unwind"`；`main.rs` panic hook 写 crash.log；`t_utils::guard_command`（`t_utils.rs:52-75`）把 7 个同步破坏性命令的 panic 转 `Err`，调用点 8 处 |
| N6/L2 | 2,390 处 `unwrap()` 含测试，无门禁 | 二 | ✅ | `scripts/count_unwraps.py` 剥离测试模块后基线 166，CI `Production unwrap/expect/panic baseline` 步骤回退即红；脚本自身的 `#[cfg(all(test, …))]` 漏剥缺陷已修 |
| F4（三轮） | 两个后台队列 worker panic 后不重生 → 队列静默停摆 | 三 | ✅ | `t_xmp_queue.rs:111`、`t_embed_queue.rs:139` 均 `catch_unwind`，行保持 `metadata_pending=1` |
| G4 | 本机媒体服务 `accept` 一次 Err 即永久退出 | 四 | ✅ | `t_http.rs:26-50` 改为 `loop` + 记录后 50 ms 继续；64 许可 `Semaphore` 限并发 |
| G5 | 两个队列 worker 起不来时静默停摆；AI 不可用整库「失败」无原因 | 四 | ✅ | spawn 失败落日志（`t_xmp_queue.rs:50-61`、`t_embed_queue.rs:80-88`）；`EmbeddingQueueStatus.failure` 记录首个原因 |
| M7 | 启动后台迁移与用户操作无互斥 | 一 | ✅ | `FILE_REFRESH_LIBRARY_LOCK.try_write()` 等 10 s |

### 3.2 数据正确性与破坏性操作

| 编号 | 问题 | 首见 | 状态 | 当前取证 |
|---|---|---|---|---|
| C2 | 缩略图缓存写进图库目录 → 被扫描器当照片索引，库内 26 万死行 | 一 | ✅ | 扫描器硬排除 `lap-thumbnail-cache`；缓存默认在 `%LOCALAPPDATA%`；清理失效行带 50% 硬护栏 |
| C3 | 目录库 1.74 GB（95% 空页）+ 缩略图 BLOB 存库内 | 一 | ✅ | `t_thumb_store` 分片库（8 KiB 页、INCREMENTAL auto_vacuum、每片 96 MB LRU、内容指纹键）；启动迁移 + VACUUM |
| F0（三轮） | 缩略图像素存储「主从颠倒」：模块宣称的主存储实际为空，写入断在层 3 | 三 | ✅ | 生成路径直写 thumbstore（`insert` 内置 `put` + 内联 BLOB 兜底）；层 3 写路径删除，读/删/清保留作 legacy 兼容 |
| H5 | 迁移 28 直接 `CREATE INDEX`，缺列中断整条迁移链 | 一 | ✅ | 改「列存在才建」；`t_migration.rs` 每步幂等前置 |
| G1 | 删除「当前库」时库文件在 Windows 删不掉且完全静默 | 四 | ✅ | `t_cmds.rs:427-437` 写锁内先判当前库并 `clear_conn_pool()`；`t_config.rs:790-853` 先删文件（4 次重试）再落配置，失败返回错误 |
| G2 | 删除命令信任前端 `file_path`，不与 `file_id` 交叉校验 | 四 | ✅ | `t_cmds.rs:3528-3536` 用 `AFile::get_file_info` 比对路径，不一致返回 `File deletion selection changed` |
| M1/N4 | 破坏性操作只护「删除文件」一条入口 | 一/二 | ✅ | `validate_destructive_target` 20 处引用（7 个命令入口 + 批量删除预检 + 文件夹删除）；词法检查后追加 `parent().canonicalize()` 复核并剥离 `\\?\` 前缀（`t_utils.rs:705-731`） |
| G3 | GPU 加速包解压无 Zip Slip 防护、安装非原子 | 四 | ✅ | `dll_file_name`（`t_gpu_pack.rs:382-388`）只取末段并拒空/`.`/`..`/NUL；单文件 512 MiB、单次 4 GiB 上限；解压到 `bin.new` + `replace_dir` 失败回滚 |
| G6 | DB 位置迁移「先删目标再 rename」，失败即丢唯一副本 | 四 | ✅ | `t_storage.rs:237-285` 改为 `.{id}.bak` 中转，发布失败自动回滚 |
| F3（三轮） | XMP 后台队列退出丢任务 → 5 个文本字段永久为空 | 三 | ✅ | 延后 XMP 时置 `metadata_pending=1`，worker 成功 `clear_metadata_pending`，下次扫描 `CloudScanAction::ReadPending` 自愈 |

### 3.3 性能与存储

| 编号 | 问题 | 首见 | 状态 | 当前取证 |
|---|---|---|---|---|
| H1 | 深翻页 `OFFSET 300000` 3,274 ms | 一 | ✅ | `defer_page_join`（6 处引用）延迟连接，实测 15.4 / 19.2 ms，行序一致 |
| H2 | 每文件任务整段持有相册互斥锁（含 15 ms 解码） | 一 | ✅ | 锁只包「判定」 |
| H3 | 同步任务无准入，实测 584 线程 / 845 MB | 一 | ✅ | 许可上限 83 线程 |
| H4 | 缓存键含 `file_id`，重建库/移动后全失效 | 一 | ✅ | 改内容指纹（v2） |
| H6 | 7 列 `LIKE '%x%'` 无法走索引 | 一 | ✅ | `afiles_fts`（17 处引用）+ 迁移 29/30 + 触发器 `AFTER UPDATE OF <可搜索列>`；<3 字符回落 LIKE |
| H8 | `count_folder` 每次递归遍历整库 + 每文件解析扩展名两次 | 一 | ✅ | 5 秒 TTL 缓存 + 只解析一次 |
| H9 | 每文件一次 `AFolder::add_to_db`（15 万次重复查询） | 一 | ✅ | 有界文件夹 id 缓存 |
| N1/N1-2 | 缩略图写入每次开连接 + 每片 `SUM(LENGTH(data))` 全表聚合 | 二 | ✅ | `POOL: OnceLock<Mutex<HashMap<PathBuf, Vec<Connection>>>>` + 进程内计数，仅超预算才 trim |
| N2 | FTS 触发器对每次 `afiles` 更新重写索引 | 二 | ✅ | `AFTER UPDATE OF {columns}`（通用构造 + xmp 三处），新旧库均覆盖 |
| N3 | 分片连接无 `busy_timeout`，并发写丢图 | 二 | ✅ | `t_thumb_store.rs:80` `busy_timeout(5s)` |
| N7 | `search_index_available()` 每次搜索开连接查 `sqlite_master` | 二 | ✅ | 按当前库文件缓存，`clear_conn_pool()` 与迁移 29 建表后失效 |
| N5 | 二进制约 +39%（abort→unwind 的代价） | 二 | ⛔ | 75.68 MiB（+2.0% vs 上轮 74.16 MiB）；判定可接受，仅为观察项 |

### 3.4 安全面

| 编号 | 问题 | 首见 | 状态 | 当前取证 |
|---|---|---|---|---|
| M2 | 56 处动态 SQL 拼装，风险在「将来有人拼用户串」 | 一 | ✅ | 三个 `UPDATE … SET {column}` 助手统一走 `update_column_statement`（表/列名 `[a-z_][a-z0-9_]{0,63}` 白名单），值全走 `params!`；`update_column_sql_tests` 锁定拒注字样例 |
| F5（四轮） | 39 处 `format!` 拼 SQL 的标识符来源逐条溯源 | 四 | ✅ | 全部来自内部字面量/常量表名，无 `#[tauri::command]` 暴露列名参数 → 注入面为零 |
| F6（四轮） | 进程与外链执行面 | 四 | ✅（口径已更正） | 生产 `Command::new` **16 处**（非报告 4 所述 5 处）：`gst-inspect-1.0`/`gsettings`/`open`/`sips`/`mdls`/`explorer`/`nice`/`reg`/`powershell` 与用户选定程序路径；`exiftool` 3 处全部是 `LAP_TEST_EXIFTOOL=1` 门控的测试代码。无 `sh -c` 拼接 |
| F1（三轮） | RustSec 44 项 / 62 公告 | 三 | 🟡 | 剩 **2 项同一上游**：`quick-xml 0.37.5` ← `little_exif 0.6.23`（RUSTSEC-2026-0194/0195），crates.io 已是最新，`catch_unwind` 兜底存在 |
| F2（三轮） | 前端 47 漏洞（31 high） | 三 | ✅ | `pnpm audit --prod` = 0；overrides + 依赖升级 |
| F7（四轮） | pedantic/nursery 5,047 | 四 | 🟡 | T11 机械修 + 第七轮 T21/T22 后 **2,834**（JSON 原始口径）/ **1,401**（去重）；剩余多为语义相关项，暂不入 CI 门禁 |
| F8（四轮） | 供应链与许可证（837 包） | 四 | ✅ | 0 无许可证、0 分发阻断（GPL 仅本项目与 `exiftool-rs`），MPL-2.0 的 10 个包为只读依赖 |

### 3.5 结构与可维护性

| 编号 | 问题 | 首见 | 状态 | 当前取证 |
|---|---|---|---|---|
| M4 | clippy 324 告警 | 一 | ✅ | 0（`-D warnings` 进 CI） |
| M6 | `t_sqlite.rs` 巨型文件（588 KB / 24% 的 Rust 代码） | 一 | 🟡 | 14,401 → **12,002 行**；已拆出 `t_sqlite_paging.rs`（76 行）、`t_sqlite_query.rs`（1,265 行）、`t_sqlite/person.rs`（830 行）、`t_sqlite/album.rs`（759 行）；剩余 `impl AFile` ~5,027 行 |
| M8 | 前端无组件/交互测试 | 一 | 🟡 | vitest 5.1.2 + @vue/test-utils + jsdom，**9 文件 / 34 用例**进 CI 门禁（覆盖 87 个 `.vue` 中的 9 个） |
| L1 | 重复依赖版本 | 一 | ⛔ | **333 条 crate-version**（T12 基线，`cargo tree -d --prefix none` 去重口径，与 `scripts/cargo_tree_duplicates.baseline.txt` 一致）；`windows-sys` 等由 Tauri 工具链代际决定 |
| L3 | `t_*` 命名前缀不统一 | 一 | ⛔ | 未处理（纯可读性） |
| F3（四轮） | `windows-sys ×6`、`windows ×5` 上游连锁 | 四 | ⛔ | 只能等上游统一 MSRV，不建议手工 pin 强拆 |

### 3.6 测试与 CI

| 编号 | 问题 | 首见 | 状态 | 当前取证 |
|---|---|---|---|---|
| M5 | 3 个既有失败测试导致 CI 信号失真 | 一 | ✅ | 476 / 0 |
| F2（四轮） | 前端没有任何类型检查门禁（`strict` 只写不做） | 四 | ✅ | 三套全绿：`typecheck` / `typecheck:js` / `typecheck:vue` 均 0，覆盖 `.ts`/`.js`/`.vue` `<script>` 合计 41,887 行；见 R6 |
| — | 前端 15 个 `test:*` 脚本中 3 个常红（CRLF/平台假设） | 四（附带） | ✅ | 行尾归一化 + 补 `"mac"` 断言 + 补土耳其语键；已加入 CI |
| — | Rust 测试并行跑会有进程级脏状态 | 二起 | ✅ | `--test-threads=1` 且该步骤已从 `continue-on-error` 转门禁（但被作业级开关抵消，见 N1） |

### 3.7 已验证安全（非缺陷，留作覆盖面证据）

- 迁移链可重入：每步 `table_has_column` / `IF NOT EXISTS` / `DROP INDEX IF EXISTS`，20/22/23/25 在事务内推进 `user_version`。
- 缓存迁移日志：`create_new` 发布 pending、`sync` 后 rename；恢复时拒 symlink、校验 stage 为 UUID、tree 必须两段 `Normal` 组件；遍历 `follow_links(false)`。
- ffprobe/ffmpeg：`kill_on_drop` + 超时 + 有界 `probesize`/`analyzeduration`，release 下 stderr 不 pipe。
- 本机媒体服务：随机路由 token + Origin 白名单 + `SafePathBuf` + asset scope 双重校验。
- 原子写：配置（tmp + `sync_all` + rename + 目录 sync，Windows 重试）、侧车（staging `.tmp` + `SidecarLease`）。
- DB 迁移与在途连接互斥：先置迁移标记再等 `ACTIVE_CONNECTIONS` 归零。
- 下载完整性：Range 续传 + 完成校验 sha256 + 失败删 `.part`。
- 连接池路径绑定：只复用路径匹配的连接，切库不会读旧库。
- 目录遍历全部不跟随软链（`max_depth(1)` / `follow_links(false)` / `max_open(16)`）。

---

## 4. 仍未修复的问题（四轮遗留，本轮重新取证）

以下 10 项在本轮 HEAD 上**仍然存在**，逐条给出证据与当前量级。

### R1 🟡 M6：`t_sqlite.rs` 仍是 12,002 行的单文件（第三刀已落地）

- 现状（`b09c32e3` 实测）：[t_sqlite.rs](file:///C:/Users/Admin/Desktop/lap-dev/src-tauri/src/t_sqlite.rs) **12,002 行**，其中第一个 `#[cfg(test)]` 注解起于 **8,860 行**（`thread_local!`），第一个 `#[cfg(test)] mod` 起于 **9,556 行**（其后约 2,447 行测试；测试**插在**生产代码之间，不能按前缀算生产行数）。占 Rust 总量（70,641 行）**17.0%**；`t_utils.rs` 6,541、`t_cmds.rs` 6,263 次之。单块最大的是 `impl AFile`（**L2,110–L7,105，约 4,996 行**），`impl AThumb`（L7,137–L8,366，约 1,230 行）。
- 已拆分：`t_sqlite_paging.rs`（76 行，分页）、`t_sqlite_query.rs`（1,265 行，20 个只读查询 + `ACamera`/`ALens`/`ALocation`/`AGpsMapPoint` 四个 facet）、[t_sqlite/person.rs](file:///C:/Users/Admin/Desktop/lap-dev/src-tauri/src/t_sqlite/person.rs)（**830 行**：`Person`/`Face` 类型与 `impl`，T21 增加转换后多 5 行）、[t_sqlite/album.rs](file:///C:/Users/Admin/Desktop/lap-dev/src-tauri/src/t_sqlite/album.rs)（**759 行** = 9 行模块头 + `impl Album` 750 行，T23 搬出）。累计已搬出约 **2,930 行**（76+1,265+830+759）。
- 下一刀候选（按风险升序）：`impl AFile` 内的 `search_similar_images`/`cosine_similarity_blob`（L6,998–L7,105，约 108 行，可拆到独立 `impl AFile` 块）→ `impl AThumb`（L7,137–L8,366，约 1,230 行）→ `impl AFile` 其余部分（约 4,888 行，风险最高，须放到最后）。`impl Album` 已在第七轮 T23 搬完。
- 未修原因：`impl AFile` 单块 5,027 行、方法互相调用稠密，一次性拆的风险大于收益；每刀以 495 测试 + clippy 0 + unwrap 166 + cast 只降为门槛。

### R2 🟡 M8：组件测试覆盖 87 个 `.vue` 中的 9 个

- 现状（`b09c32e3`）：`src-vite/tests/components/` **9 个用例文件 / 34 个用例** —— `Content.vue` 空态、`FileInfo.vue` 字段可见性、`RefreshFileInfoDialog.vue` 批量刷新计数，第六轮的 `BackupDialog`/`RestoreDialog`/`FileDeleteDialog`，以及第七轮 T24 新增的 `EditCaptureMetadataDialog`（GPS 越界/半填拦截、坐标保存、Clear/Reset 载荷、日期偏移秒转换）、`TaggingDialog`（初始状态、增删标签、新建校验与 catalog 失败禁用）、`AlbumEdit`（新建相册、同名/嵌套路径拦截、排除项校验；`DedupPane` 挂载桩超 200 行按计划退化，见 §11）。
- 未覆盖的高风险组件：`ImageViewer`（2,509 行）、`Settings`（2,349 行）、`Montage`、`Sidebar` 筛选/计数、`DedupPane`。都是"挂载即拉全量 store + Tauri API"的重组件，jsdom 里挂载的桩成本高于用例收益；第七轮因此按计划覆盖三个校验密集弹窗，并对 `DedupPane` 执行退化条款（桩 >200 行改测 `AlbumEdit`）。
- 未修原因：完整 E2E（Playwright 全站/全流程）的打包与维护成本仍高于收益，未引入；但第六轮 T10 已引入 `playwright-core`（不下载浏览器，用系统 Edge）跑单个 `tagFilter.browser.test.mjs` 并设独立 CI job。

### R3 🟡 M3：FFI 解码只有畸形样本，没有真实语料；fuzz 目标已落地待 CI 首跑

- 现状：`t_heif.rs:345-370`、`t_libraw.rs:808-833` 的 `malformed_*_inputs_do_not_panic`，以及 JPEG 25/50/75/95% 截断样本（6 个用例）。
- 第七轮 T19/T20 已落地：`Lap` 拆出 `src/lib.rs` 与 `pub mod fuzz` 薄入口（`heif`/`libraw`/`jpeg`），新增 `src-tauri/fuzz/`（3 个 target：`heif_parse`、`libraw_parse`、`jpeg_truncate`）与 `.github/workflows/fuzz-nightly.yml`（ubuntu-latest + nightly + cargo-fuzz，每日 5 分钟/target）；`cargo metadata --offline --no-deps` 已校验 3 个 bin 目标。**Linux CI 首跑尚未执行**（本轮约束不 push），需手动 `workflow_dispatch` 验证编译与 15 分钟运行。
- 缺口：heif/libraw 没有真实相机语料回归集（fuzz 语料先由 nightly job 的 cache 累积）；首跑后需观察 7 天无崩溃再关闭 R3。

### R4 ⛔ L1/F3：依赖版本分裂（333 条 crate-version 基线）

- 现状（`c55d0d64` 实测）：`cargo tree -d --prefix none --format "{p}"` 去掉 `(*)` 与 `Lap` 行后 sort -u 得 **333 条 crate-version**，与 `scripts/cargo_tree_duplicates.baseline.txt` 逐行一致（T12，diff 为空）。`windows` 0.44/0.48/0.52/0.61/0.62、`windows-sys` ×6、`windows-core` ×3、`hashbrown` ×3、`getrandom` ×3、`base64` 0.13/0.22/0.23、`brotli` 8/9。早期「139 个顶层重复条目 / 136 条目 / 56 个重复包名」为未去重口径，不再作为数字使用，以基线文件为准。
- 判定：不是安全项，代价是编译时间与体积；来源是 Tauri 2.12 工具链与各系统 FFI crate 的代际差异，只能跟踪上游。

### R5 ⛔ RustSec：`quick-xml 0.37.5` 两条公告（同一上游）

- 公告：RUSTSEC-2026-0194（重复属性名检查的二次方时间）、RUSTSEC-2026-0195（`NsReader` 命名空间声明无界分配 → 内存耗尽）。
- 路径：`little_exif 0.6.23 → quick-xml 0.37.5`；crates.io 上 `little_exif` 已是最新，无修复版本。
- 缓解：XMP/EXIF 解析侧已有 `catch_unwind`（`t_image.rs:1039-1040`），单文件解析失败不会带崩进程。
- 跟踪动作：上游发版后 `cargo update -p little_exif`。

### R6 ✅ 前端类型门禁：三套全覆盖（`.ts` / `.js` / `.vue`），基线均归零

- 现状：`typecheck = tsc -p tsconfig.json`（`.ts`，strict）、`typecheck:js`（`tsconfig.jscheck.json`，`checkJs`）、`typecheck:vue`（`tsconfig.vue.json`，`vue-tsc --noEmit`）三条命令都进 CI 且都阻断。
- 实测规模：`.ts` 45 文件 / 5,921 行、`.js` 16 文件 / 3,996 行、`.vue` 87 个 SFC 的 `<script>` **31,970 行**（79 个 `lang="ts"` 30,126 行 + 8 个纯 JS 1,844 行），合计 **41,887 行全部被检查**（占前端 61,660 行的 68%；余下是模板与样式）。
- 结论：`strict: true` 现在对 `.ts` 生效，`.js` 走 `checkJs`（只关 `noImplicitAny`，`.ts` 仍由主配置把关），`.vue` 的 `<script>` 与模板表达式由 `vue-tsc` 覆盖。三套基线分别 **0 / 0 / 0**。
- 建议：加 `checkJs` + 把 `src/**/*.js` 纳入 `include`，或引入 `vue-tsc` 覆盖 `.vue` 的 `<script>` 块。
- **已出基线**（临时开 `checkJs` + `include` 加 `src/**/*.js` 一次实跑，配置未落库）：**696 个错误** —— `TS7006` 隐式 `any` 参数 **443**、`TS2307` 缺 `*.svg` 模块声明 **208**（`src/common/icons.js` 的图标 import）、`TS7031` 解构隐式 `any` 13、其余 32。结论：现在直接进门禁会红一片，先补一份 `*.svg` 声明（可消掉约 200 条）+ 按文件 `@ts-nocheck`/`@param` 分批收敛，才有资格谈阻断。
- **T5 已落地三步**：① 新增 `src/assets.d.ts`（`*.svg` 声明为 `DefineComponent`，`?raw`/`?url`/`*.jpg|webp|gif|avif|woff2|css` 声明为字符串，外加一个最小 `ImportMeta.glob`）→ **696 → 488**（208 条 TS2307 清零）；② 新增 `tsconfig.jscheck.json`（`checkJs` + 只关 `noImplicitAny`，`.ts` 仍由主 `tsconfig.json` 的 strict 把关）→ **488 → 12**；③ 顺手修掉 `utils.ts` 的 `never[]` 与两处声明后 → **9**，并把这 9 条装成棘轮：`src-vite/scripts/typecheck-js.mjs` + `TYPE_ERRORS_BASELINE.txt`（只降不升），CI 以 `Frontend JavaScript type check` 步骤阻断。
- **剩余 9 条（已清零）**：全部是「state 默认值把类型推断成 `null`/`never[]`」——`main.js:40` 的 `statusBarFields`、`configStore.js:318/319` 的 `externalApps`、`libraryStore.js:44/253` 的 `activateTick`、`uiStore.js:47/48/66/72` 的 `resize`/`inputStack`。修复方式是给默认值补 JSDoc（`StatusBarField[]`、`ExternalAppGroup`、`number[]`、`{ width, height } | null`）并把 `activateTick` 补进 JSDoc 结构，`TYPE_ERRORS_BASELINE.txt` 随之降到 **0**（§9 T5 ③ 完成）。
- **`.vue` 盲区（T16 ①–③ 已完成，归零）**：87 个 SFC **全部**有 `<script>` 块 —— 79 个 `lang="ts"`（**30,126 行**）、8 个纯 JS（**1,844 行**），合计 **31,970 行**；`vue-tsc` 原本未安装。已安装 `vue-tsc 3.4.1`，基线从 **278** 条收敛到 **0**，棘轮（`scripts/typecheck-vue.mjs` + `TYPE_ERRORS_VUE_BASELINE.txt`，现值为 0）与 CI 步骤 `Frontend SFC type check` 都在阻断。
- **278 条的根因不是 278 个 bug，而是 5 个类型塌陷点**：① **pinia 选项 store 的 getters/actions 整体消失**（`Store<"configStore", S, {}, {}>`）—— 根因是 `persist` 键的模块增强只在 import 过插件的 program 里生效，而 Vue 类型检查 program 从 SFC 起步、`main.js` 不在 `include`，于是 `defineStore` 重载静默退化成「只有 state」；补 `src/pinia-persist.d.ts`（`import 'pinia-plugin-persistedstate'`）后，所有 `config.setLanguage` / `imageSearchThresholds` 一类报错一次性消失（-22）；② `SIDEBAR.ALBUM` 是字面量 `1`，`config.main.sidebarIndex` 未标注 → 45 条 `TS2367`「'1' 与 N 无重叠」，标注 `Sidebar` 联合后清零；③ `uiStore.countUpdateRequest: null` 让消费端参数被推成 `never`（-29 条）；④ `const result/parts/filesToFetch = []` 推成 `never[]`（Settings/Tag/SelectionPanel/VirtualScroll/Content）；⑤ `NodeJS.Timeout` 在无 `@types/node` 的工程里不存在（8 条 `TS2503`），改为 `ReturnType<typeof setTimeout>`。
- **同时修掉的上游遗留缺陷**（不是类型洁癖，是把死代码接回真实语义）：`uiStore.isFullScreen` 在 `94c45c42` 把全屏本地化到 ImageViewer 时被删，但 `Home.vue`/`Content.vue` 的 7 处 `!uiStore.isFullScreen` 守卫仍在（恒为 `true`，等于从未生效）；`config.settings.grid.size` 不存在（应为 `sizePosition`，布局缓存键一直少一项）；`SettingsAbout.vue` 的 `v-if="autoUpdateEnabled"` 引用了一个从未定义的变量（自动检查更新的开关因此永久隐藏）；`resolveExternalAppTarget` 的判别联合把 4 个 `kind` 塞进一个成员，导致 `target.paths` 永远不是已知属性。
- **约束（已被测试固定下来，后续改动注意）**：`tests/tagTree.test.mjs`、`tests/fileInfoMetadata.test.mjs` 会**直接 eval 源码片段**（`new Function` / `compileToFunction`），所以 ⑴ 这两处被切片的脚本要有 TS 语法就必须显式 `ts.transpile`，⑵ 模板表达式里**不能写 TS 类型断言**（`as`），`$event.target` 的断言只能下沉到脚本函数里。

### R7 🟡 cast 降到 98 处（危险三类；T21/T22 已清生产热点）

- 现状（`b09c32e3` 重测，pedantic JSON 去重口径）：`cast_possible_truncation` **21**、`cast_sign_loss` **33**、`cast_possible_wrap` **44**（合计 **98**，CI 数量锁已同步到 21/33/44）。`cast_lossless`/`cast_precision_loss` 仍为信息性，不计门禁。
- 第七轮 T21 把 `t_utils.rs`(17)、`t_sqlite.rs`(14)、`t_sqlite/person.rs`(12)、`t_video.rs`(8)、`t_ai.rs`(6) 的 truncation 改成 `try_from`/饱和助手（`t_utils::f32_to_u32`/`f64_to_u64`/`f64_to_i64`），trunc 78→21，并顺带把同一批 `i64→u32` 转换上的 sign_loss 58→33；T22 再把 `t_sqlite.rs` 的 wrap 热点（inode 位型用 `cast_signed()`，长度/时间戳/计数用 `checked` 转换）清掉，wrap 72→44。
- 历史：第四轮 731 → 458（F1 三条链路）→ 第六轮 208（T6，生产 8 处 + 夹具 35 处）→ 第七轮 **98**。**下一档**只剩零散小文件（truncation 21 处分布在 `t_jpeg`/`metadata`/`t_face`/`t_libraw` 等）与剩余 sign/wrap 各 33/44，收益递减，暂不再单列任务。
- **已加 CI 数量锁**：`scripts/count_casts.py` + `CAST_BASELINE.txt`（**21/33/44**），默认按 lint+文件+行+消息去重；某类只要比基线多一条就让 `Dangerous cast baseline` 步骤红，只能降不能升。

### R8 🟡 pedantic/nursery 2,834 条（T11 机械修 + T21/T22 cast 收敛）

- 现状（`b09c32e3` 重测，`--all-targets` JSON 口径 **2,834** 条；按 code+文件+行+消息去重后 **1,401** 条——阶段 D 为 3,052 / 1,508，T21/T22 再降 110 条 cast 相关）。
- T11 做掉的：`uninlined_format_args` **681 条（去重）全部清零**；`map_unwrap_or`（104）与 `redundant_closure_for_method_calls`（101）的 machine-applicable 部分由 `cargo clippy --fix` 自动改掉。共 43 个文件、+885/−1,059 行，`cargo test` 495、clippy 0 不变。
- 仍然领先的（去重后）：`redundant_pub_crate` 185、`cast_precision_loss` 110、`cast_lossless` 108、`doc_markdown` 105、`needless_pass_by_value` 81（其中 `t_cmds.rs` 55）。
- 判定：剩余多为语义相关（去掉 `pub(crate)`、改传值等），不批量修；**尚未**把 pedantic 设为 CI 门禁（会先要求把 2,834 条改到 0，成本与收益不成比例）。

### R9 ⛔ L3：`t_*` 命名前缀不统一

- `t_ai.rs`、`t_face.rs` 有前缀，`metadata/*`、`t_startup.rs` 混用；纯可读性，未处理。

### R10 ⛔ N5：release 体积 75.68 MiB（unwind 的代价）

- 与第二轮 74.16 MiB 相比 +1.52 MiB / +2.0%（`cargo update` 的 patch 版本所致），非前端变化（前端不进可执行文件）。
- 判定：为消除静默闪退而接受；若在意体积可改回 abort + `catch_unwind` 边界，工作量大。
- T13 实测（§10）：现行 `opt-level="z"` + `strip=true`（等价 `symbols`）已是较小的配置；改成 `opt-level="s"` 产物反而 85,061,120 B（+7.2%），不改。

---

## 5. 本轮新发现（四轮均未覆盖，本轮新增 12 项）

### N1 🔵 CI 的「门禁」实际不阻断：作业级 `continue-on-error: true`（**已修复**）

- 证据（修复前）：[ci-tests.yml](file:///C:/Users/Admin/Desktop/lap-dev/.github/workflows/ci-tests.yml) 第 26 行 `continue-on-error: true` 写在 **job 级**。
- 后果：尽管 `Frontend typecheck`、`Frontend component tests`、`Rust clippy -D warnings`、`Rust tests`、`Production unwrap baseline` 都已按「门禁」设计（第四轮 §8.3/§8.9 的表述），作业级开关会让整次运行始终显示成功。红的结果只体现在日志里，不会阻止合并或发布。
- 修复：删除作业级开关；现在只有步骤级豁免，且 `Frontend unit tests` 这一步本身也已转成门禁（见 N2）。作业头注释与 Summary 文案同步改写。

### N2 🔵 前端 41/60 个测试文件从未被任何入口执行（**已修复：60/61 接线，539 用例全绿**）

- 证据：`src-vite/tests/` 当时共 60 个测试文件（本轮新增 `localeKeys.test.mjs` 后为 61）；修复前 `package.json` 的 16 个 `test:*` 脚本只引用 19 个文件，CI 只跑其中 10 个脚本。
- 本轮实测（逐个文件单独运行 41 个未接线文件）：**24 个通过、17 个失败**（此前记录的「5 个」是抽样结论，已更正）。
- 已修复的部分：
  - 新增 `test:all`：一次性运行 **59 个文件 / 537 个用例，全绿**，CI 中以 `Frontend unit tests` 步骤**阻断**执行；这样任何文件都不会再从聚合入口里悄悄掉出去（`localeKeys` 由 `test:locales` 覆盖，合计 60/61 文件）。
  - 修好 4 个纯宿主环境问题的文件：`albumRecovery`、`afAreaPersistence`、`libraryPanelVisibility`（源码切片前未归一化 CRLF，与第四轮 §8.8 同类）与 `montageLayout`（`src/common/montageLayout.ts` 的 `./layout` 改为 `./layout.ts`，并开启 `allowImportingTsExtensions`；`pnpm run typecheck` 与 `pnpm run build` 均通过）。
  - 后 13 个文件的逐类和解（本轮）：
    - 锚点漂移：`copyFilePaths`（`availability.ts` 切片内新增 `requiresLocalContent` 导出，改为剥离全部 `export`）、`tagFilter`（`activateTagPanel` 与 `isTagSelected` 之间新增 8 个 computed，切片尾锚点改为 `const selectedTagIds`）。
    - 沙箱缺依赖：`favoritesFilter`（`watch`/`browserFilters`/`hasActiveToolbarSearch`）、`folderTempView`（`activeTagBreadcrumbs`）、`imageNavigatorLifecycle`（`hasManualZoom`，另补 `isZoomFit` 字段到 viewport 断言——`getViewportState()` 现在会回传该字段用于恢复）。
    - 断言与现行为不一致的 7 个文件，逐个判定为「测试过时」或「产品回归」：
      - 测试过时（产品已改，源码未动）：`afAreaShortcut`（AF 快捷键由 `A` 改为 `Alt+A`，标签 `⌥A`/`Alt+A`，见 `shortcuts.ts:494`）；`folderDeletion`（`confirmTrashFailedFolderDelete` 已删除，失败弹窗只做确认关闭，不再提供「永久删除」二次入口）；`animatedHoverPreview`（云/不可用判定前移到 `canPreviewAnimatedImage` computed，定时器回调不再重复查询，`isCloudOnlyFile` 依赖从沙箱移除）；`rawDisplay`（`getPreviewUrl` 与 `shouldUseBackendPreview` 之间新增 `isPreviewOnlyDocument` 导出，同样改为剥离全部 `export`）；`offlineCatalog`（`getClipboardFilePaths` 迁到 `common/fileActions.ts`、云文件「下载后索引」菜单项已移除、dedup 专辑恢复新增 `markSimilarCandidatesChanged`、邻图预热不再在 JS 侧查云属性——该守卫在提交 `a11887e2` 中移到 Rust 资产协议 `open_local_content`/`require_local_content`，用实时文件属性判断）；`favoritesFilter`（favorites 已并入 `browserFilters.favorite`，`toggleFavoritesFilter`/`handleFileTypeSelect`/`fileTypeSelectedIndex` 全部移除，测试按新架构重写并新增「旧 `favoritesOnly` 迁移」与 `passesBrowserFilters` 组合断言）；`filterSelection`（`// watch for file list changes` 之后的 watch 体改为 `() => JSON.stringify({...})`，CRLF 导致多行锚点失配）；`sidebarCounts`（侧边栏统计现在同时清零 `browserFilters`，并新增 `searchScopeCountAndSum` 快捷路径与「Subjects 只统计视觉匹配」逻辑，补测）。
      - 产品回归（改源码）：`offlineCatalog` 的 `compare-selected-images` 在未传 `selectionHasCloudOnly` 时 `disabled` 求值为 `undefined`，与菜单其他项的类型不一致；已在 [fileMenu.ts](file:///C:/Users/Admin/Desktop/lap-dev/src-vite/src/common/fileMenu.ts#L126) 用 `Boolean(...)` 收敛为布尔。
    - 唯一未接线：`tagFilter.browser` 依赖 Playwright（`createRequire('playwright')`，仓库未安装），其覆盖的「原生 Escape 事件优先级」已由 `tagFilter.test.mjs` 的 `preview consumption and modal/fullscreen contexts take priority over tag Escape` 在 node 侧等价覆盖；保留文件供本地装了 Playwright 时手动执行。
- 影响：此前「有 60 个测试文件」在 CI 语义上不成立（只有 47 个真跑）；现在 60 个进门禁（`test:all` 59 + `test:locales` 1），`pnpm run test:all` 从 441 → 537 用例，只剩 `tagFilter.browser` 需要浏览器宿主。

### N3 🔵 18 个语言包里 17 个缺键，中文缺 3 个用户可见文案（**已修复中文缺口并加棘轮守卫**）

- 证据：以 `en.json`（1,428 个叶子键）为基准逐文件对比。修复前 `zh-CN` / `zh-TW` 各缺 3（`sidebar.show_sidebar`、`sidebar.hide_sidebar`、`toolbar.browser_filters.no_filter`），`ar` 缺 74，`tr` 缺 124，其余 14 个语言各缺 110。
- 修复：补齐 `zh-CN`（显示侧边栏 / 隐藏侧边栏 / 不筛选）与 `zh-TW`（顯示側邊欄 / 隱藏側邊欄 / 不篩選），两者现在与英文键集合完全一致；新增 `tests/localeKeys.test.mjs`（`pnpm run test:locales`，0.2 s）做两件事：① 中文必须完整；② 其余语言缺失数不得超过记录的基线（只能变好，不能变差）。
- 仍未做：其余 16 个语言的 1,700 余条文案未翻译（`fallbackLocale: 'en'` 保证不会出现裸键），需要人工翻译，不在自动修复范围。

### N4 🔵 打包配置没有 CSP（**已修复**：`7472030d`）

- 证据：[tauri.conf.json](file:///C:/Users/Admin/Desktop/lap-dev/src-tauri/tauri.conf.json) 的 `app.security` 只有 `capabilities` 与 `assetProtocol`，**没有 `csp` 键**；同时 `withGlobalTauri: true`。
- 影响：Tauri 不再注入任何内容安全策略，`script-src`/`connect-src` 全开。当前 XSS 面为 0（v-html/innerHTML/eval 均 0），所以这是「纵深防御缺失」而非可利用漏洞；但任何一次第三方渲染缺陷都会直接获得 `window.__TAURI__` 的全部能力。
- 建议：至少指定 `default-src 'self'; img-src 'self' asset: http://asset.localhost blob: data:; connect-src ipc: http://ipc.localhost`，再按实际需要放开。
- 修复：按「代码里实际出现的 scheme」逐条放开，而不是照抄建议值——`thumb`（`utils.ts:646`）、`preview`（`utils.ts:665`）与 `asset` 三条自定义协议（Windows 上是 `http://*.localhost` 形态）、回环媒流 `http://127.0.0.1:*`（`t_http` 随机端口，视频/原图都走它）、`blob:`/`data:`（直方图、`URL.createObjectURL`、缩略图 data URL）、三家地图瓦片域名（`mapProviders.js`）、`https://api.github.com`（更新检查）、`ipc:`（`invoke`）。`script-src` 只留 `'self'`（Tauri 注入的引导脚本由构建期 nonce/哈希放行），`style-src` 保留 `'unsafe-inline'` 因为 Vue 的 `:style` 与打印时动态插入的 `<style>` 需要；`frame-src` 为 `'none'`（打印走 `window.print()`，没有 iframe），`object-src 'none'`，`base-uri 'self'`。
- 同时关闭 `withGlobalTauri`（`src-vite/src` 全文无 `window.__TAURI__` 引用），少一个「一次渲染缺陷即可拿到全部命令」的原语。
- 开发态单独给 `devCsp`（`script-src` 加 `'unsafe-inline' 'unsafe-eval'`、`connect-src` 加 `ws://localhost:3580`），否则 Vite HMR 会被主 CSP 掐掉。
- 验证口径：`cargo clippy`/`cargo test` 通过说明 `tauri-build` 接受了该配置（配置与能力集在构建期解析），加上上面的 scheme 清单逐项对照；本报告不声称做过 GUI 目视验收。

### N5 🔵 capabilities 过度授权：4 个插件权限前端完全没用（**已修复**：`7472030d`，含一处口径更正）

- 证据：`src-tauri/capabilities/default.json` 授予 `fs:default`、`fs:scope`、`shell:default`、`process:default`、`process:allow-restart`。
- 实际使用（`src-vite/src` 全量 grep）：只有 `@tauri-apps/plugin-os`（1 处）与 `@tauri-apps/plugin-dialog`（1 处）；`plugin-fs`、`plugin-shell`、`plugin-process` 零导入（后端用的是 `std::process::Command`）。
- 影响：最小权限原则未落实；若将来出现 XSS，这些权限是可直接利用的原语。
- 建议：删掉未使用的插件初始化（`main.rs:388-392`）与对应权限，或先确认 `fs` 是否被 `assetProtocol` 之外的功能依赖。
- 口径更正：`process` **不是**零使用——`updater.ts:4` 从 `@tauri-apps/plugin-process` 导入 `relaunch()`，更新装完后靠它重启。所以这一项的实际处置是「删两个、收一个」而不是「删三个」。
- 修复：`tauri-plugin-fs`、`tauri-plugin-shell` 从 `Cargo.toml`、`main.rs` 的 `init()`、`capabilities/default.json`（`fs:default`、`fs:scope`、`shell:default`、`shell:allow-open`）与 `src-vite/package.json` 一并删除（`Cargo.lock` 少 151 行、`pnpm-lock` 少 2 个依赖）；`process:default` + `process:allow-restart` 收窄为只留 `process:allow-restart`（`allow-exit` 前端没用到）。
- 为什么不需要 shell 权限：打开外链走的是 Rust 命令 `open_external_url`（`common/api.js:509`），外部程序启动走 `std::process::Command`，都不经过插件 ACL。
- 验证：`cargo clippy --all-targets -D warnings` 通过（能力集缺失/多写会在 `tauri-build` 阶段报错），`cargo test` 476/0。

### N6 🔵 asset 协议 scope 覆盖整个用户目录（**已修复**：`7472030d`）

- 证据：`tauri.conf.json` `assetProtocol.scope` 含 `$HOME/**`、`$PICTURES/**`、`/Volumes/**`、`/media/**`、`/mnt/**`、`/run/media/**`。
- 影响：`asset://` 可读取范围内的任意文件（不限于图片库）。与 N4/N5 叠加后，一次渲染层缺陷即可把家目录内的任意文件读进 WebView。
- 建议：库目录是运行时注册的，可按「已注册相册根」动态加入 scope，去掉 `$HOME/**` 这类兜底。
- 修复：`assetProtocol.scope` 从 11 条 glob 收成 1 条 `$APPCACHE/**`。动态注册本来就有，只是被宽 glob 掩盖了：`t_utils::restore_album_scopes`（启动时按 `Album::get_all_albums()` 逐个注册，`main.rs:506`）与 `add_album`/`relink`/`rename` 三处 `authorize_directory_scope`（`t_cmds.rs:688`/`898`/`918`、`t_utils.rs:1173`）。保留 `$APPCACHE/**` 是因为两类「应用自产、但也要经 `asset` 播放」的文件在缓存里：转码后的 `video_cache/*.mp4`（`t_video.rs:1233`）与从动图抽出的 `motion/*.mp4`（`t_cmds.rs:4650`），它们同样受这个 scope 约束（`t_http.rs:47` 用 `scope.is_allowed` 做回环媒流的白名单）。
- 加固：`authorize_directory_scope` 现在同时注册 `canonicalize()` 之后的路径。原因是 `Scope::is_allowed` 先把请求路径规范化再匹配（`tauri/scope/fs.rs:420`），而 `allow_directory` 存的是调用方给的字符串——盘符大小写或软链接与磁盘真实形态不一致时，原来只靠 `$HOME/**` 兜过去。
- 残余风险：库根若是 `$HOME` 本身（用户把整个家目录加成相册），等价于回到旧行为；这是用户显式选择，不再有隐式兜底。

### N7 🔵 实验版二进制里带着上游自动更新通道与上游公钥（**已修复**：`5c4d98e8`）

- 证据：`tauri.conf.json` `plugins.updater.endpoints = https://github.com/julyx10/lap/releases/latest/download/latest.json`（上游仓库），`pubkey` 为上游 minisign 公钥；前端 `updater.ts:266-289` 在 `experiment` 通道改为「比 tag、手动下载」，但 `upstream` 通道仍走 `check()` + `install`。
- 影响：用户若在设置里选「上游正式版」，本实验分支会被上游 0.0.4/更高版本覆盖安装（签名可验通过），实验功能全部消失。
- 判定：可能是有意保留（分支定位写明「上游只会前进」），但当前 UI 没有说明后果。建议在通道切换处加一条显式提示，或在实验版构建中禁用 `installAvailableUpdate` 的上游分支。
- 修复：选择「加显式提示」而不是砍功能（上游通道是本分支定位里写明的能力，静默删掉等于产品缩水）。`en`/`zh-CN`/`zh-TW` 的 `channel_hint_upstream` 改写为「会就地安装官方版本，装完后当前实验版被覆盖、本实验版独有功能将不再存在」，并在 `SettingsAbout.vue:95` 用 `text-warning` 高亮（选中上游通道时即变红）。
- 为什么不开新键：`tests/localeKeys.test.mjs` 的棘轮是「每种语言的缺失键数不得超过基线」，新增英文键会让 16 种语言的差距 +1 而全部变红；改现有键的文案不影响键集合。

### N8 🔵 报告口径错误（已在本报告更正）

- 「`Command::new` 仅 5 处」（第四轮 §F6）与「外部进程调用 15 处」（第一轮 §1）互相矛盾。本轮实测：生产代码 16 处（含 macOS/Linux 分支与用户选定程序），`exiftool` 3 处全部为环境变量门控的测试代码。
- 「前端 59 个 node --test 文件」（第二轮 §2）实际是 60 个文件、其中只有 19 个接线（见 N2）。
- 影响：不影响结论方向，但会让后来者按错误前提评估工作量。

### N9 🔵 `PROJECT_STATUS.md` 已落后 30 个提交（**已修复**）

- 证据：文档头部写「最近更新：2026-12-15 00:15（HEAD `64d881d8`）」，而 `git log 64d881d8..HEAD` 已有 36 个提交；当前 HEAD `ff3be38d`。
- 影响：这是给「下一个接手的人」看的交接文档，过期会让接手者误判进度（例如它仍把 `t_sqlite.rs` 拆分列为未开始、把组件测试列为空）。
- 建议：把状态段落的数字改为引用本报告 §1 的基线表，避免两处各写一份。
- 修复：`PROJECT_STATUS.md` 头部改为「数字口径只保留一份」并指向本报告 §1/§8；§2 的「还剩长期项（`t_sqlite.rs` 拆分、生产 `unwrap` 清理、FFI 真实语料）」改成当前事实（`t_sqlite.rs` 已拆出分页与只读查询三块、60 个前端测试文件与组件测试已进门禁），不再重复写一份会过期的统计。

### N10 🔵 「垃圾文件」清单（本轮清理的对象）

| 路径 | 规模 | 性质 |
|---|---|---|
| `%SystemDrive%\ProgramData\Microsoft\Windows\Caches\`（4 层空目录） | 0 | 某次脚本未展开变量留下的空目录树 |
| `scripts/__pycache__/*.pyc`（2 个，cpython-311/312） | 8 KB | Python 字节码缓存 |
| `src-vite/tsc.log` | — | 一次性类型检查输出 |
| `.tools/*.log`（23 个） | 数 MB | 本地构建/测试/安装的临时日志 |
| `.verify/*.log`（9 个，`rel3.log` 144 KB） | ~0.2 MB | 审计过程中的临时日志 |

### N11 🔵 工具链版本未钉死（**已修复**：`030efa20`）

- CI 用 `pnpm/action-setup@v4 version: 9`、`node-version: 20`；本地实际 pnpm 10 / Node 24（`pnpm-lock.yaml` 为 `lockfileVersion 9.0`，两边都能读）。
- `package.json` 没有 `packageManager` 字段，也没有 `engines`，所以「本地能装、CI 装不上」这类问题只能靠运气避开。
- 建议：加 `"packageManager": "pnpm@10.x"` 并把 CI 改成 `corepack enable`。
- 修复：实测本机 corepack 激活的是 **pnpm 12.29.0**（不是先前记录的 10.x），故钉 `"packageManager": "pnpm@12.29.0"`，另加 `"engines": { "node": ">=20", "pnpm": ">=12" }`；CI 删掉 `pnpm/action-setup@v4 version: 9`，改为 `corepack enable` + 作业级 `COREPACK_ENABLE_DOWNLOAD_PROMPT: 0`。
- 顺带发现：CI 里原来钉的 pnpm 9 **根本装不上**——`src-vite/pnpm-workspace.yaml` 只有 `overrides` 没有 `packages`，pnpm 9 直接报 `ERR_PNPM_INVALID_WORKSPACE_CONFIGURATION`，pnpm 12 才容忍这种写法。也就是说 N1 的作业级开关不只是掩盖红灯，它掩盖的是「依赖安装就失败」。
- 已验证：`pnpm install --frozen-lockfile`（corepack → 12.29.0）通过；`pnpm-lock.yaml` 由同一版本重新生成。

### N12 🔵 CI 依赖 `HF_TOKEN` 才下载模型，失败被作业级开关吞掉（**已修复**：`030efa20`）

- 证据：`ci-tests.yml:73-77` `Download AI models` 用 `secrets.HF_TOKEN`；若 secret 缺失该步失败，但由于 N1 的作业级开关，运行仍显示绿色，后续测试跑在「无模型」状态。
- 建议：把模型下载改为「缓存命中则跳过，未命中且无 token 则显式 skip 并标注」，避免静默降级。
- 修复：`Cache AI models` 加了 `id: model-cache`，下载步骤改为 `if: steps.model-cache.outputs.cache-hit != 'true'`，缓存命中不再空跑一遍网络。
- 对建议的一处偏离（有意）：`scripts/download_models.ps1:38` 只在 `$env:HF_TOKEN` 存在时加 `Authorization` 头，**没有 token 也能下**（这些是公开权重），所以「无 token 就 skip」反而是把测试降级成「无模型跑」。现在的做法是：无 token 时 `::warning::` 明确写出「匿名下载、可能被限流、失败就是真失败」，下载失败直接让作业红（N1 修完后不再被吞），既不静默降级也不假装跳过。

---

## 6. 本次清理清单（合并报告后执行）

### 6.1 已合并并删除的分轮报告

| 文件 | 处置 | 恢复方式 |
|---|---|---|
| `AUDIT_REPORT_2.md` | 内容并入本报告后 `git rm` | `git show 521dd24b:AUDIT_REPORT_2.md` |
| `AUDIT_REPORT_3.md` | 同上 | `git show 521dd24b:AUDIT_REPORT_3.md` |
| `AUDIT_REPORT_4.md` | 同上 | `git show 521dd24b:AUDIT_REPORT_4.md` |
| `AUDIT_REPORT.md`（第一轮） | 被本文件整体取代（原文要点全部保留在 §3） | `git show 521dd24b:AUDIT_REPORT.md` |

### 6.2 删除的无用文件（已被 git 忽略，删除不影响版本库）

| 路径 | 原因 |
|---|---|
| `%SystemDrive%` 目录树 | 变量未展开产生的空目录 |
| `scripts/__pycache__/` | Python 字节码缓存 |
| `src-vite/tsc.log` | 一次性检查输出 |
| `.tools/*.log`（23 个） | 本地临时日志 |
| `.verify/*.log`（9 个） | 审计临时日志；**脚本与 eval json 保留**，文档里的复现命令仍然可用 |

### 6.3 明确保留（不是「无用文件」）

| 路径 | 规模 | 保留理由 |
|---|---|---|
| `src-tauri/target/` | 41 GB | 编译缓存，删除后需全量重编（含 LibRaw/libheif/libde265 子模块） |
| `dist/` | 0.7 GB | 0.0.4 便携包，发布清单里的回滚点 |
| `src-vite/node_modules/` | 327 MB | 依赖树 |
| `src-tauri/resources/` | 387 MB | 模型 / ffmpeg 侧车，构建与打包需要 |
| `.verify/*.py`、`.verify/*.json` | 0.2 MB | `PERFORMANCE_SCAN_FIX.md`、`FACE_ACCURACY.md` 引用的复现脚本与评测结果 |
| `docs/`、`i18n/`、`contrib/` | 8.1 MB | `README.md` 直接引用（语言切换、截图、AUR 说明） |

---

## 7. 复现命令（全部在本报告中使用过）

```powershell
# Rust 基线
. .tools\pcargo.ps1
cargo clippy --all-targets -- -D warnings
cargo test --lib -- --test-threads=1
python scripts/count_unwraps.py --check

# 依赖与供应链
cargo audit --no-fetch   # 本机无网时读本地 advisory 缓存（1,651 条公告；当前 2 vulnerabilities = R5）；完整拉取在 CI 的 dependency-watch.yml
cargo tree -d --prefix none --format "{p}" --color never   # 去掉 (*) 与 Lap 行后 sort -u = scripts/cargo_tree_duplicates.baseline.txt（333 条）
cargo update --dry-run

# lint 全量（口径：JSON 逐诊断 2,834 条；按 code+文件+行+消息去重后 1,401 条；阶段 D 为 3,052 / 1,508，T11 前为 4,843 / 2,428）
cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery

# cast 数量锁（危险三类不得比 CAST_BASELINE.txt 更高）
python scripts/count_casts.py clippy.json        # 已有 JSON 时直接喂
cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery | python scripts/count_casts.py --stdin

# 前端（本机 pnpm 需经 corepack：& 'C:\Program Files\nodejs\corepack.cmd' pnpm <script>）
cd src-vite
pnpm run typecheck
pnpm run typecheck:js    # 基线 0（696→0）
pnpm run typecheck:vue   # 基线 0（278→0）
pnpm run test:component  # 9 个文件 / 34 用例（CI 门禁）
pnpm run test:all        # 61 个文件 / 559 用例（CI 门禁）
pnpm run test:locales    # 2 用例 / 语言包键集合棘轮 37（CI 门禁）
pnpm run test:browser    # 1 用例（playwright-core + 系统 Edge；CI 独立 job browser-tests）
pnpm audit --prod
pnpm outdated

# 前端测试接线（本轮用于发现 41 个未接线文件）
$files = Get-ChildItem tests -File -Include *.test.mjs,*.test.ts |
  Where-Object { $_.Name -notmatch 'browser' } | ForEach-Object { 'tests/' + $_.Name }
node --experimental-vm-modules --test @files

# i18n 键集合对比（本轮用于发现 N3）
cd src-vite
node -e "const fs=require('fs'),d='src/locales';const flat=(o,p='',r={})=>{for(const[k,v]of Object.entries(o)){const q=p?p+'.'+k:k;v&&typeof v==='object'&&!Array.isArray(v)?flat(v,q,r):r[q]=1}return r};const en=flat(JSON.parse(fs.readFileSync(d+'/en.json','utf8')));for(const f of fs.readdirSync(d).filter(f=>f.endsWith('.json')&&f!=='en.json')){const t=flat(JSON.parse(fs.readFileSync(d+'/'+f,'utf8')));const miss=Object.keys(en).filter(k=>!(k in t));if(miss.length)console.log(f,'missing',miss.length)}"
```

---

## 8. 结论与建议优先级

**总判定：可发布（0 阻断项）。** 四轮审计的 Critical/High 全部闭环，测试 **495/0**，默认 lint 0，双端漏洞只剩一条上游公告，破坏性操作的路径校验与 panic 隔离都已落地。

第五轮（§1c）换到运行时视角复验：并发写入的 `busy_timeout`/WAL 配置齐全、迁移与 `user_version` 同事务、两条破坏性守卫覆盖全部 destructive 命令；新增 4 项低危（V1–V3 静默失败、V4 `console.log` 残留），不改变可发布判定。第五轮计划已执行到 `0aa249b4`（§9），第六轮阶段 A/B/C 已执行到 `cf094c47`（§10），阶段 D 的 T10–T13 已执行到 `98882040`（§10），仅 **T9（cargo-fuzz）阻塞**（§1d.2-3）；第六轮复审结论见 §1d（0 阻断），下一轮计划见 §11。

本轮把「CI 绿」变成可信信号：作业级 `continue-on-error` 已删除，`pnpm run test:all`（现 61 文件 / 559 用例）与 `pnpm run test:locales` 已作为阻断步骤接入，前端中文语言包补齐到与英文键集合一致。修复轮 `7472030d`→`030efa20` 再把 §5 剩余 7 项做掉：CSP、能力面收窄、asset scope、上游通道提示、`PROJECT_STATUS` 去重、工具链钉死（顺带修掉 pnpm 9 装不上 workspace 的隐藏故障）、模型下载不再静默。上游同步轮（`f6875ce0..781dfe31`）再按 §1b 复审一遍新增面：门禁因新测试文件漏接而复发的 N2、上游过期的布局断言、CRLF 引发的假失败全部修掉后才判定可发布。

建议动作（按收益/成本比排序）：

| 优先级 | 项 | 动作 | 成本 |
|---|---|---|---|
| ✅ 已完成 | V1–V4（五轮） | 4 处静默失败写 `WARN`（`t_log.rs`，2 MiB 轮转）、连接池高水位告警、61 处 `console.log` 拆分处理（28 删 / 33 升 `console.error`）+ `esbuild.pure` 兜底 —— §9 T1/T4/T14 | 小 |
| P1 | §1c.1 观察 | 迁移 31 的 FTS 重建改后台执行 + 进度事件 —— T3 已做「分块 + 回调、仍同步」，后台化需先有索引状态位（§10 T3） | 中 |
| ✅ 已完成 | N1 | 删除 `ci-tests.yml` 的作业级 `continue-on-error`，5 个门禁步骤真正阻断 | 1 行 |
| ✅ 已完成 | N3 | 补齐 `zh-CN`/`zh-TW` 缺的 3 个键，并加「中文必须完整、其余语言不得变差」的棘轮测试 | 小 |
| ✅ 已完成 | N2 | **72 / 72 文件全覆盖**（`test:all` 61 文件 / **559 用例** + `test:locales` 1 文件 / 2 用例 + `test:browser` 1 文件 / 1 用例（T10）+ `test:component` **9 文件 / 34 用例**）全部进 CI；13 个遗留文件全部和解；顺带修正 `fileMenu.ts` 的 `disabled` 布尔一致性。上游同步把新文件 `viewFocus.test.mjs` 漏在聚合入口外，已在复审中补回（§1b.4 S1） | 中 |
| ✅ 已完成 | N13 | 上游 11 个提交同步并复审新增面：迁移撞号改判 31、FTS5 扩到 12 列（否则 ≥3 字符搜不到城市/国家）、2 个新 IPC 命令的输入校验确认、`-D warnings` 与门禁回流全部修掉（§1b） | 中 |
| ✅ T10 | `tagFilter.browser` | 用 `playwright-core 1.66.0` + 系统 Edge 跑通单个浏览器用例，接入独立 CI job `browser-tests`（不进主门禁） | 小 |
| ✅ 已完成 | N4/N5/N6 | 加 CSP（并关 `withGlobalTauri`）；删掉未使用的 `fs`/`shell` 插件与权限、`process` 收窄为 `allow-restart`；asset scope 收成 `$APPCACHE/**` + 运行时相册根 | 中 |
| ✅ T5 ①②③ | R6 | `.js` 已进 `checkJs` 并装棘轮（696→9→**0**，`typecheck:js` CI 阻断）；`.ts` 的 strict 保持不动 | 中 |
| ✅ T16 ①②③④ | R6 的 `.vue` 盲区 | `vue-tsc` 覆盖 31,970 行 SFC `<script>`（原 0 覆盖），**278 → 0**，棘轮 + CI 阻断；顺带修掉 4 处上游遗留的死引用，见 §4 R6 与 §9 T16 | 大 |
| ✅ T6 → T21/T22 | R7 | cast 收敛：数量锁基线 121/58/72 → 第六轮 78/58/72 → 第七轮 **21/33/44**（总 208→98），CI 阻断；truncation 生产热点与 t_sqlite wrap 热点已清 | 中 |
| ✅ T7 → T24 | R2 | 组件用例 **3 → 6 → 9 文件 / 19 → 34 用例**：新增 `BackupDialog`、`RestoreDialog`、`FileDeleteDialog`，第七轮再补 `EditCaptureMetadataDialog`、`TaggingDialog`、`AlbumEdit`（`DedupPane` 桩超 200 行按计划退化） | 中 |
| ✅ 已完成 | N7 | 上游通道在通道切换处显式写出「会覆盖实验版」并用警示色显示 | 小 |
| ✅ 已完成 | N11/N12 | 钉死 `packageManager: pnpm@12.29.0` + `engines`，CI 改 corepack（顺带修掉 pnpm 9 装不上 workspace 的真实故障）；模型下载缓存命中即跳过，缺 token 显式 `::warning::` | 小 |
| ✅ 已完成 | N9 | 把 `PROJECT_STATUS.md` 的数字改为引用本报告 §1 | 小 |
| ✅ T23 | R1 | 第三刀：`impl Album`（750 行）搬出为 `t_sqlite/album.rs`（759 行含模块头），`t_sqlite.rs` **12,748 → 12,002**；剩余下一刀：`search_similar_images`/`cosine_similarity_blob` → `impl AThumb` → `impl AFile`（4,996 行） | 大 |
| ✅ T15 | 前端首包 | `Content.vue` 改动态 `import()`：`Home` chunk **480.56 → 42.42 KB**（gzip 143.47 → 13.68），Content 独立成 433.29 KB 懒加载块，入口 40.88 KB | 小 |
| 🟡 已落地待 CI 首跑 | R3 | T19 拆 lib + T20 三个 fuzz 目标与 `fuzz-nightly.yml`；首跑验证后补真实相机语料 | 大 |
| 跟踪 | R4/R5 | `windows-sys` 代际分裂、`little_exif → quick-xml` 上游公告 | 等上游 |
| ✅ T18 | 跟踪流程 | `dependency-watch.yml` 按 `KNOWN_ADVISORIES` 分栏（离线验证 known=2/new=0，假 ID new=1）；远程 `workflow_dispatch` 首跑待推送 | 小 |
| ✅ T19 → 🟡 T20 | R3 / T9 | `src/lib.rs` + thin `main.rs`；fuzz crate 3 targets + ubuntu nightly workflow（`cargo metadata` 校验通过，Linux CI 首跑待触发） | 大 |
| ✅ T21 / T22 | R7 | cast：truncation 78→**21**、sign 58→**33**、wrap 72→**44**（合计 98），基线同步下调 | 中 |
| ✅ T23 / T24 | R1 / R2 | `impl Album` 750 行 → `t_sqlite/album.rs`（`t_sqlite.rs` 12,002 行）；组件用例 9 文件 / 34 用例 | 中 |

---

## 9. 第五轮修复与优化计划（执行状态）

**执行状态（`0aa249b4` → `cf094c47`）**：阶段 1 的 T1/T4/T14、阶段 2 的 T5/T16 在第五轮完成；阶段 1 的 T2/T3 与阶段 2 的 T6/T7/T8 在第六轮阶段 A/B/C 完成（见 §10）；阶段 3 的 T15 在 `cf094c47` 完成、T10–T13 在第六轮阶段 D 完成（`8de64318`/`7f7c9dca`/`98882040`，T13 为测量实验）；**仅 T9（cargo-fuzz）阻塞**，解锁路径移交 §11 T19 → T20。

原则：**先补可观测性，再动性能与结构**。每一项都必须给出验收口径，且任何一项都不得让现有门禁变差（clippy 0 / `cargo test` ≥493 / unwrap ≤166 / cast 只降 / `test:all` ≥555 / 语言棘轮只降 / 类型棘轮保持 0）。

### 阶段 1：可观测性与首启体验（对应 §1c.3、§1b.5 残余风险）

| 编号 | 动作 | 落点 | 验收 |
|---|---|---|---|
| ✅ T1 | 4 处静默失败加日志，**不改变返回值语义** | 新增 `t_log.rs`；`t_sqlite.rs:4782`（metadata_pending）、`:9592`/`:9958`（人物头像）、`t_thumb_store.rs:208` | 已完成：4 处均写 `WARN`；`cargo test` **493**；unwrap 仍 166；cast 锁 121/58/72 未变 |
| ✅ T2 | `metadata_pending` 清理失败时保留标志（已随 T1 生效）+ 告警按 file_id 去重；**不加计数列** | `t_sqlite.rs`（`clear_metadata_pending`、`report_metadata_pending_backlog`） | 已完成（第六轮）：启动时 `COUNT(*) WHERE metadata_pending = 1` 打一条 `INFO`；同一 file_id 每进程最多一条 `WARN`（上限 1,024 条）；1 条用例锁「同 id 只告警一次 + 满了不再增长」 |
| ✅ T3 | 迁移 31 的 FTS 重建：**改成分块重建 + 进度回调，仍同步完成**（原计划的「后台执行」放弃） | `t_migration.rs`（`rebuild_search_index_with_progress`） | 已完成（第六轮）：按 `id` 区间每 5,000 行一次 `INSERT ... SELECT`，块间回调 `(done,total)` 打 `INFO`；1 条用例锁「进度单调 + 最后一块可被 trigram 命中」。放弃后台化的理由不变：索引未建完时搜索会静默返回空，必须先有「索引状态位」 |
| ✅ T4 | 连接池高水位告警：`pool.len() > 32` 时 warn 一次 | `t_sqlite.rs:10317-10323`、`:10416-10425` | 已完成：`POOL_HIGH_WATER=32` + `AtomicBool` 只报一次 |
| ✅ T14 | 61 处 `console.log`：28 处删除、33 处 `catch` 里的失败上报升级为 `console.error`；并加 `esbuild.pure` 兜底 | `src-vite/src/**`、`vite.config.js`、`tests/thumbnail-scheduler.test.mjs` | 已完成：产物 `console.log` = 0、`console.error` = 19；`test:all` 555/0 |

### 阶段 2：把门禁覆盖率抬上来（对应 §4 R1/R2/R6/R7）

| 编号 | 动作 | 落点 | 验收 |
|---|---|---|---|
| ✅ T5 ①②③ | R6 分三步：① 补 `*.svg` 等资源声明（208 条 TS2307 清零，696→488）；② `tsconfig.jscheck.json`（`checkJs`，只关 `noImplicitAny`）+ 棘轮脚本与 CI 步骤（488→12→9）；③ 收尾 9 条 state 默认值推断问题后门禁归零 | `src/assets.d.ts`、`tsconfig.jscheck.json`、`scripts/typecheck-js.mjs`、`TYPE_ERRORS_BASELINE.txt`、CI | 全部完成：基线 **0**（`statusBarFields`/`externalApps`/`activateTick`/`resize`/`inputStack` 均已补 JSDoc），CI 阻断 |
| ✅ T6 | R7 按文件收敛 `cast_possible_truncation`：`metadata/*` 的段长/块长编码器 + `t_embedded_jpeg`/`t_motion_photo`/`t_af_area`/`t_dedup` 的整数收窄 | `metadata/packets.rs`（`u16_len`/`u32_len`）、各调用点、`CAST_BASELINE.txt` | 已完成（第六轮）：121 → **78**，sign 58 / wrap 72 不动，`CAST_BASELINE.txt` 同步下调。**构成**：生产 8 处、测试夹具 35 处；下一档必须落在 `t_sqlite.rs`(26)/`t_utils.rs`(17) 的生产热点（§4 R7） |
| ✅ T7 | R2 补破坏性弹窗的交互用例：`BackupDialog.vue`、`RestoreDialog.vue`、`FileDeleteDialog.vue` | `src-vite/tests/components/*.test.js` + `test:component` | 已完成（第六轮）：3 → **6 文件 / 19 用例**；每个文件都锁「破坏性操作前必须确认」（`focusCancel` 默认焦点、无路径不落盘、已存在库一律 rename 不覆盖、非法 scope 不 emit）。**替代说明**：原计划的 `Settings.vue`/`ImageViewer.vue` 各 2.3k/2.5k 行，挂载即拉全量 store + Tauri API，桩成本高于收益，改为覆盖真正会发生误操作的三个弹窗；两者仍留在 R2 的未覆盖清单 |
| ✅ T8 | R1 第二刀：`Person`/`Face` 的类型与 `impl` 一起搬出 | 新 [t_sqlite/person.rs](file:///C:/Users/Admin/Desktop/lap-dev/src-tauri/src/t_sqlite/person.rs)（829 行）+ `mod person;` + `pub use person::{Face, Person, PersonPage, PersonPageRequest};` | 已完成（第六轮）：`t_sqlite.rs` **13,507 → 12,766 行**（搬出 781 行 impl + 35 行类型，新增 5 行模块声明）；495 测试通过、clippy 0、unwrap 166、cast 不变。**口径修正**：原估「生产行 11,080 → ≤10,300」基于"测试都在文件末尾"的错误假设，实际第一个 `#[cfg(test)] mod` 起于 9,620 行、测试是插在生产代码之间的，因此生产行数不可按前缀计算；`impl AFile`（5,030 行）仍是最高风险块，留给下一刀 |
| ✅ T16 ①②③④ | **R6 的 `.vue` 盲区**：引入 `vue-tsc` 覆盖 87 个 SFC 的 `<script>`（79 个 `lang="ts"` 30,126 行 + 8 个 JS 1,844 行 = **31,970 行**，是已受检代码的 3.1 倍）。四步全部完成：① `tsconfig.vue.json`（`--noEmit`，只关 `noImplicitAny`）；② 棘轮（`scripts/typecheck-vue.mjs` + `TYPE_ERRORS_VUE_BASELINE.txt`）+ CI 阻断；③ 按 `stores/` → `common/` → `views/` → `components/` 收敛；④ 模板与脚本合并计数（`vue-tsc` 不标注来源），模板专属诊断在 §4 R6 单列 | `src-vite/tsconfig.vue.json`、`scripts/typecheck-vue.mjs`、`TYPE_ERRORS_VUE_BASELINE.txt`、`package.json`、CI | **278 → 0**（本机全量 8.9 s）。根因只有 5 个塌陷点：pinia `persist` 增强缺失导致 store 的 getters/actions 整体消失、`sidebarIndex` 字面量 `1`（45 条 `TS2367`）、`countUpdateRequest: null` 推出 `never`、`[]` 推成 `never[]`、`NodeJS.Timeout` 不存在。**已付代价**：新增唯一一个构建期 devDependency `vue-tsc 3.4.1`（连带 `pnpm-lock`；`glob@13` 废弃与 `vite` peer 告警不影响构建） |

### 阶段 3：长期项（人力允许再做）

| 编号 | 动作 | 验收 |
|---|---|---|
| T9 | R3 `cargo-fuzz` 三个目标（HEIF / LibRaw / JPEG 截断），夜间跑 15 min | 连续 7 天无新崩溃；语料入库体积 <20 MB |
| T10 | T10 Playwright 接 `tagFilter.browser.test.mjs`（独立 CI job，不进主门禁） | 该用例在 CI 稳定通过 |
| T11 | R8 先机械修 `uninlined_format_args`（1,345 条，零语义风险） | pedantic 4,843 → ≤3,400，再评估是否入门禁 |
| T12 | R4/R5 周任务：`cargo audit` + `cargo tree -d` 快照，漂移即开 issue | 连续 4 周有快照，`quick-xml` 修复版出现即升级 |
| T13 | R10 体积实验：`strip="symbols"` + `opt-level="s"` 的产物对比（只测量） | 给出 75.68 MiB → ? 的实测数字，再决定是否切换 |
| T15 | 前端首包拆分：`Home` chunk 469.5 KB 已占 dist 3.56 MB 的 13%，把地图/编辑器类重依赖改成路由级动态 import | 首包 ≤300 KB；`test:all` 与 `build` 均绿 |

### 明确不做

- **R9**（`t_*` 命名前缀统一）：纯可读性，改动面 60+ 文件，收益不抵风险。
- **R10 改回 `panic=abort`**：会重新引入静默闪退，与 N 系列稳定化方向相反。
- **为 `e_*` 位置列加索引**：§1c.5 已证伪（不参与 WHERE），加了只是拖慢写入。
- **迁移 31 做增量 FTS 重建**：一次性的 406k 行重建换后续所有搜索正确，增量方案复杂度远高于收益。

### 排期建议

- **已完成（`0aa249b4`）**：阶段 1 一个提交（T1/T4/T14，同一主题：可观测性）；阶段 2 的 T5 与 T16 各自一个提交（`6e674be4` 出基线 → `3e3b1ab8` 中间档 → `0aa249b4` 归零），因为两者共享同一批 `.js`/`.vue` 类型塌陷点，拆成两份提交反而要重复修改。
- **未完成**：阶段 2 的 T6（cast）、T7（组件用例）、T8（第二刀）互不依赖，可各开一个提交；阶段 1 的 T2/T3 与阶段 3 全部转入 **§10**。
- 每阶段结束重跑 §7 的全部门禁，并把数字回填 §1。

---

## 10. 第六轮修复与优化计划（执行状态，`96112d85` → `98882040`）

**执行状态**：**阶段 A / B / C 全部完成**（T2、T3、T17、T7、T6、T8、T15）；**阶段 D 完成 T10–T13**（`8de64318` T11、`7f7c9dca` T10、`98882040` T12，T13 为测量实验），**T9（cargo-fuzz）阻塞**（原因见表内）。

**承接关系**：§9 的阶段 1（T1/T4/T14）与阶段 2 的 T5、T16 已闭环并进 CI；余下 **11 项**（T2、T3、T6、T7、T8、T9、T10、T11、T12、T13、T15）转入本轮，另加 **1 项本轮新识别**（T17：源码切片测试的护栏）。**编号一律沿用 §9**，便于与 §9 的执行状态表逐行对照；新项从 T17 起。

原则不变：**先闭环可观测性，再动结构与性能**。每项都给出落点与验收口径，且任何一项都不得让下面这些棘轮变差（**下表已是第六轮执行后的现值**）。

| 棘轮 | 现值 | 命令 |
|---|---|---|
| clippy 默认 lint | **0** | `cargo clippy --all-targets -- -D warnings` |
| 全量测试 | **495 passed / 0 failed / 11 ignored** | `cargo test --lib -- --test-threads=1` |
| 生产 `unwrap/expect/panic!` | **166**（未变） | `python scripts/count_unwraps.py --check` |
| 危险 cast（trunc / sign / wrap） | **78 / 58 / 72**（truncation 121→78） | `python scripts/count_casts.py <clippy.json>` |
| 前端 `.ts` | **0** | `pnpm run typecheck` |
| 前端 `.js`（`checkJs`） | **0**（696→0） | `pnpm run typecheck:js` |
| 前端 `.vue`（`vue-tsc`） | **0**（278→0） | `pnpm run typecheck:vue` |
| `test:all` | **559 用例 / 61 文件** | `pnpm run test:all` |
| `test:component` | **19 用例 / 6 文件** | `pnpm run test:component` |
| 语言包棘轮 | **37** | `pnpm run test:locales` |
| 前端 `Home` chunk | **42.42 KB**（gzip 13.68；原 480.56 KB） | `pnpm run build` |

> Rust 侧命令先 `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1`；前端一律 `& 'C:\Program Files\nodejs\corepack.cmd' pnpm <script>`（子命令写两次）。

### 阶段 A：正确性收尾（把「静默」彻底关掉）

| 编号 | 动作 | 落点 | 验收 |
|---|---|---|---|
| ✅ T2 | 承接 §9「暂缓」：**不加 schema 列**的降级方案。① 启动时 `SELECT COUNT(*) FROM afiles WHERE metadata_pending = 1`，>`0` 时写一条 `INFO`（含计数），让「积压」可见；② `clear_metadata_pending` 的失败告警改成**每 file_id 每进程最多一条**（进程内 `Mutex<Vec<i64>>` 上限 1,024 条，超过即停止记录），避免一个永久失败的文件每次刷库都刷日志 | `t_sqlite.rs`（`clear_metadata_pending`、`report_metadata_pending_backlog`）、新增 `t_log::lap_info!` | 已完成：`create_db_internal` 末尾报积压；同 id 只告警一次；用例 `metadata_pending_warning_tests` 锁「同 id 只一次 + 满了不增长」；`cargo test` 495；unwrap 仍 166 |
| ✅ T3 | 承接 §9「同步完成」：迁移 31 的 FTS 重建**分块 + 块间回调**。`rebuild_search_index` 从单条 `INSERT INTO afiles_fts(afiles_fts) VALUES('rebuild')` 改为按 `id` 区间每 5,000 行一次 `INSERT ... SELECT`，块间回调上报「已重建 / 总行数」；**仍同步完成**，不引入后台任务 | `t_migration.rs`（`rebuild_search_index_with_progress`、`SEARCH_INDEX_REBUILD_CHUNK`） | 已完成：12 列索引照旧命中；用例 `search_index_rebuild_tests` 断言进度从 `(0,5)` 单调到 `(5,5)`、最后一块可被 trigram 命中；回调签名用 `&dyn Fn(i64,i64)`，不依赖 `AppHandle`（原计划的 `&dyn Fn(&str,u32,u32)` 简化掉了阶段名与 `u32`） |

> T3 不改成后台执行的理由仍是 §9 那条：索引没建完时搜索会静默返回空，必须先有「索引状态位」才谈后台，而状态位要动 schema。分块 + 日志是当前成本最低的可观测性收益。

### 阶段 B：门禁收敛（每项单独一个提交，基线随档下调）

| 编号 | 动作 | 落点 | 验收 |
|---|---|---|---|
| ✅ T6 | R7 按文件收敛 `cast_possible_truncation`：实际落点是 `metadata/*` 的段长/块长编码器（`u16_len`/`u32_len` 两个饱和助手）与 `t_embedded_jpeg`/`t_motion_photo`/`t_af_area`/`t_dedup` 的整数收窄 | `metadata/packets.rs`、`metadata/embedded.rs`、`metadata/system.rs`、`metadata/xmp.rs`、`t_embedded_jpeg.rs`、`t_motion_photo.rs`、`t_af_area.rs`、`t_dedup.rs`、`CAST_BASELINE.txt` | 已完成：**truncation 121 → 78**（≤80 达标），sign 58 / wrap 72 不变，基线同步下调 78/58/72。**构成必须看清**：生产 8 处 + 测试夹具 35 处；`t_sqlite.rs`(26)/`t_utils.rs`(17) 这两个生产热点**本轮没动**，是下一档的起点（§4 R7） |
| ✅ T17 | 🔵 **本轮新识别**：`tests/tagTree.test.mjs`、`tests/fileInfoMetadata.test.mjs` 直接 eval 源码切片，本轮被 TS 语法卡了两次（切片里出现 `as` 断言、`ts.transpile` 遗漏）。加共享助手 `tests/helpers/sliceSource.mjs`：① `readSource` 统一读+CRLF 归一；② `sliceBetween` 统一 `ts.transpile`，锚点找不到时抛「文件名 + 锚点文本」；③ `compileTemplate` 在编译前拒绝模板里的 `as` 断言并指向脚本函数 | `src-vite/tests/helpers/sliceSource.mjs`、`tests/sliceSource.test.mjs`、两个既有测试、`package.json` 的 `test:all` | 已完成：两个测试全部改用助手且仍全绿；助手自身 4 条用例（转译、锚点报错、模板断言、CRLF）；`test:all` 555 → **559**，`sliceSource.test.mjs` 已接入聚合入口（61 个文件） |
| ✅ T7 | R2 补破坏性弹窗的交互用例 | `tests/components/backupDialog.test.js`、`restoreDialog.test.js`、`fileDeleteDialog.test.js` | 已完成：**3 → 6 文件 / 8 → 19 用例**；每个文件都锁「破坏性操作前必须确认」。**替代说明**：`Settings.vue`/`ImageViewer.vue` 各 2.3k/2.5k 行、挂载即拉全量 store + Tauri API，改为覆盖三个真正会发生误操作的弹窗；两者仍留在 R2 未覆盖清单 |

### 阶段 C：结构性拆分（改动面最大，放最后）

| 编号 | 动作 | 落点 | 验收 |
|---|---|---|---|
| ✅ T8 | R1 第二刀：把 `Person`/`PersonPage`/`PersonPageRequest`/`PersonPageRefreshSummary`/`Face` 的类型与 `impl Person`（含 `get_page`）、`impl Face` 一起搬到 `src/t_sqlite/person.rs`，`t_sqlite.rs` 里只留 `mod person;` + `pub use`，调用点全部不动 | 新 [t_sqlite/person.rs](file:///C:/Users/Admin/Desktop/lap-dev/src-tauri/src/t_sqlite/person.rs)、`t_sqlite.rs` | 已完成：**829 行新模块**，`t_sqlite.rs` **13,507 → 12,766 行**；`cargo test` 495、clippy 0、unwrap 166、cast 78/58/72 全部不变。**落点修正**：计划写的是新文件 `src/t_sqlite_person.rs`，实际做成 `t_sqlite/person.rs` 子模块——这样 `impl` 块能用 `use super::*` 直接拿到父模块的私有类型与助手，不必为 800 行开一长串 `pub(crate)` |
| ✅ T15 | 前端首包拆分：`Home` chunk **480.56 KB**，把体量最大的 `Content.vue`（12,929 行 / 499 KB 源码）改成 `defineAsyncComponent(() => import(...))` | `src-vite/src/views/Home.vue` | 已完成：`Home` **480.56 → 42.42 KB**（gzip 143.47 → 13.68），`Content` 独立成 433.29 KB 懒加载块，入口 `index` 40.88 KB；`build`、`test:all`（559）、`typecheck:vue`（0）全绿。**先否证过一条路**：只加 `manualChunks` 拆 vendor 时 `Home` 仅从 480.56 → 474.58 KB（vendor 反而多出 447.69 KB 的独立块），说明首包体积就是 `Content` 的代码本身，故改用动态 import |

### 阶段 D：长期项（T10–T13 已完成，T9 阻塞）

| 编号 | 动作 | 验收 |
|---|---|---|
| ⛔ T9（阻塞） | R3 `cargo-fuzz` 三个目标（HEIF / LibRaw / JPEG 截断），夜间跑 15 min，语料入库 | **本环境做不了**：① `cargo-fuzz` 未安装，且只有 stable 工具链（无 nightly）；② cargo-fuzz 官方只支持 Linux/macOS（Windows 上没有 libFuzzer 支持），若做必须另开 ubuntu runner；③ 更硬的阻塞是 `Lap` 只有二进制目标（`src/main.rs` 是唯一 crate 根，48 个 `mod`），fuzz target 无法把解析函数当库依赖。前置工作是先把 `t_heif`/`t_libraw`/`t_jpeg` 拆出一个 lib 目标（会动 main.rs 的模块路径），在没有 Linux 验证环境的情况下不该硬塞，留待有 Linux CI 时一并做 |
| ✅ T10 | Playwright 接 `tagFilter.browser.test.mjs`（独立 CI job，不进主门禁） | 已完成：新增 devDependency `playwright-core` 1.66.0（**不下载浏览器**，用系统 Edge `channel: 'msedge'`，`PLAYWRIGHT_MODULE`/`PLAYWRIGHT_CHANNEL` 仍可覆盖）；新增 `pnpm run test:browser`，本地实测 **1 passed**（3.1 s，headless Edge）；`ci-tests.yml` 增加独立 job `browser-tests`（windows-2022），**`test-windows` 主门禁的步骤数未变** |
| ✅ T11 | R8 先机械修 `uninlined_format_args`，再评估是否入 pedantic 门禁 | 已完成：`cargo clippy --fix -W uninlined_format_args` + 同法修 `map_unwrap_or`/`redundant_closure_for_method_calls` 的 machine-applicable 项；**pedantic 4,843 → 3,052**（JSON 原始口径，≤3,400 达标；去重后 2,428 → 1,508），`uninlined_format_args` 1,345 → 0；43 文件、+885/−1,059 行；clippy 默认 lint 仍 0、495 测试通过、cast 78/58/72 不变。**评估结论**：暂不入 pedantic 门禁（剩 3,052 条多为语义相关项）。踩坑：`t_config.rs`、`t_montage.rs`、`metadata/files.rs` 被 rustfix 写成 CRLF（工作区原本 CRLF/索引 LF），已用脚本转回 LF，diff 从 2,379/2,471 行收敛到 885/1,059 |
| ✅ T12 | R4/R5 周任务：`cargo audit` + `cargo tree -d` 快照，漂移即开 issue（本机网络拉不到 advisory-db，须在有网的机器或 CI 上跑） | 已完成：新增 `.github/workflows/dependency-watch.yml`（每周一 03:00 UTC + `workflow_dispatch`）：`cargo audit --json` 快照 + `cargo tree -d` 与仓库内 `scripts/cargo_tree_duplicates.baseline.txt`（**333 条**，去 `(*)` 标记/`Lap` 行后排序）比较；有新增重复依赖或 audit 非 0 即开/追加 issue（label `dependencies`），快照上传 artifact。本地 `cargo audit` 仍因 advisory-db 不可达而失败（与 §1 记录一致），因此 **CI 是唯一执行环境**，连续 4 周的观测期从首次运行开始算 |
| ✅ T13 | R10 体积实验：`strip="symbols"` + `opt-level="s"` 的产物对比（**只测量，不切换**） | 已完成：`opt-level="s"` 产出 **85,061,120 B**，比现行 `opt-level="z"` 的 **79,356,928 B** 大 5,704,192 B（**+7.2%**），**不切换**，`Cargo.toml` profile 保持原样；且 `strip = true` 本已等价 `strip = "symbols"`。详见下方表格 |

**T13 体积实验实测（2026-12-16，`cargo build --release --bin Lap`）**

| 配置（其余项相同：`lto=true`、`codegen-units=1`、`panic="unwind"`、`strip=true`） | 产物 | 大小 | 相对基线 |
|---|---|---|---|
| 现行 `opt-level="z"`（基线产物，0:47 构建） | `Lap.exe` | **79,356,928 B**（75.68 MiB） | — |
| `opt-level="s"`（环境变量 `CARGO_PROFILE_RELEASE_OPT_LEVEL=s` 覆盖，未改文件） | `Lap.exe` | **85,061,120 B**（81.12 MiB） | **+5,704,192 B / +7.2%**（构建 15m09s） |

结论：`"s"` 比 `"z"` 大 7.2%，**不切换**；实验后已把 `target/release/Lap.exe` 还原为基线产物，工作区没有 profile 改动。口径提醒：基线产物是在 T11 之前构建的（T11 只改 format 参数与少量闭包，对代码体积影响可忽略），所以差值基本全部来自 `opt-level`。

### 明确不做（沿用 §9 四条 + 本轮新增三条）

- **R9**（`t_*` 命名前缀统一）：纯可读性，改动面 60+ 文件，收益不抵风险。
- **R10 改回 `panic=abort`**：会重新引入静默闪退，与 N 系列稳定化方向相反。
- **为 `e_*` 位置列加索引**：§1c.5 已证伪（不参与 WHERE），加了只是拖慢写入。
- **迁移 31 做增量 FTS 重建**：一次性的重建换后续所有搜索正确，增量方案复杂度远高于收益。
- 🔵 **把 `.vue` 模板错误与脚本错误分开计数**：`vue-tsc` 不标注诊断来源，只能靠正则猜，猜错就会让棘轮产生假绿；合并计数已经够用。
- 🔵 **升级 `vue-tsc` 到下一大版本**：3.4.1 与当前 `typescript` 对齐且基线为 0，升版只会带来一批新诊断，没有对应的缺陷收益。
- 🔵 **把三套类型检查合并成一条 `typecheck:all`**：三条命令在 CI 里是三行，合并只会让失败定位变模糊；本地要一把跑完时用 `pnpm run typecheck && pnpm run typecheck:js && pnpm run typecheck:vue` 即可。

### 执行顺序与依赖（按依赖排，不按时间）——已按此顺序执行完毕

1. **T2 → T3**：都在「启动 / 迁移」侧，且 T2 的日志设施（`lap_info!`）正是 T3 回调日志的出口，先做 T2 省一次改动。✅
2. **T17 → T7**：T17 先把切片助手稳定下来，T7 新写的用例才不会重复踩 TS 语法坑。✅（顺序按计划；T7 最后改成了弹窗用例，见上）
3. **T6 分档**：truncation 每收敛一档一个提交，基线同步下调。✅（实际一档做完 43 处，因为落点集中在同一批编码器）
4. **T8**：会移动 `t_sqlite.rs` 的行号，必须排在 T6 的 `t_sqlite.rs` 档**之后**。✅（本轮 T6 没碰 `t_sqlite.rs`，顺序上无冲突）
5. **T15**：与 Rust 侧完全独立。✅（独立提交 `cf094c47`）
6. **T9/T10/T11/T12/T13**：T11 先做（纯机械、43 文件、零语义变化）→ T10 用重装依赖的浏览器包验证（本地 1 passed）→ T12 生成 tree 基线 + 周 workflow → T13 后台构建体积实验（15m09s）。**T9 阻塞**，见上。

每阶段结束重跑全部棘轮命令，把数字回填 §1 与 §2 时间线；Rust 侧每刀都用「495 测试 + clippy 0 + unwrap 166 + cast 只降」四项同时卡。

**提交切分（实际）**：阶段 A/B/C：`96112d85` 文档（第五轮回填 + §10 计划）→ `528c68ac` T2+T3 → `b12aa000` 前端 T17+T7 → `ae2b8286` T6 → `32d8d291`（`packets.rs` 换行回归 LF，见下）→ `bf3588c1` T8 → `cf094c47` T15。阶段 D：`8de64318` T11 → `7f7c9dca` T10 → `98882040` T12 → 文档提交（本轮；T13 仅实验与记录，无 profile 变更）。**本轮踩到的坑**：`metadata/packets.rs` 工作区是 CRLF、索引里是 LF，编辑后整文件 448 行显示为"全改"，单独用 `32d8d291` 修回 LF；其余 19 个改动文件经检查均为 LF，未复现。

---

## 11. 第七轮修复与优化计划（执行状态，2026-12-16，起点 `c55d0d64` → `b09c32e3`）

**执行结果（`c55d0d64` → `b09c32e3`，T18–T24 全部落地）**

| 编号 | 状态 | 实测 / 交付 | 未闭环原因 |
|---|---|---|---|
| T18 | ✅（离线）/ 🟡（远程首跑待验） | `dependency-watch.yml` 用 `KNOWN_ADVISORIES` 过滤：本机 `cargo audit --no-fetch --json` 真输出 known=2 / new=0，假 ID 验证 new=1；YAML 校验通过；`audit_failed` 分栏兜底 | 按约束不 push，远程 `workflow_dispatch` 首跑待推送后执行 |
| T19 | ✅ | 新增 `src/lib.rs`（878 行，`pub async fn run()` + `pub mod fuzz` 薄入口），`main.rs` 9 行；`Cargo.toml` 加 `[lib] name = "lap"`；CI/Rust 命令改 `cargo test --lib`；**495 passed / 0 failed / 11 ignored**，clippy 0、unwrap 166 | —（附：Windows lib 单测需要 manifest，`build.rs` 改走 `tauri_build::try_build` + `new_without_app_manifest()`，用 `app-manifest.xml` 给所有链接目标 `/MANIFEST:EMBED` + `/MANIFESTINPUT`；避免 comctl32 v5 缺 `TaskDialogIndirect` 导致的 `STATUS_ENTRYPOINT_NOT_FOUND`） |
| T20 | 🟡 代码/配置已落地，CI 首跑待验 | `src-tauri/fuzz/`（3 个 target：`heif_parse`/`libraw_parse`/`jpeg_truncate`，`libfuzzer-sys 0.4`，path 依赖 `lap`）+ `.github/workflows/fuzz-nightly.yml`（ubuntu-latest + nightly + cargo-fuzz，5 分钟/target，cache corpus，失败上传 artifacts）；`cargo metadata --offline --no-deps` 校验 3 个 bin；YAML 校验通过 | 本机 Windows 不支持 cargo-fuzz 且按约束不 push，Linux CI 编译与 15 分钟运行待 `workflow_dispatch` 触发 |
| T21 | ✅ | `t_utils.rs`(17)、`t_sqlite.rs`(14)、`t_sqlite/person.rs`(12)、`t_video.rs`(8)、`t_ai.rs`(6) 的 truncation 改 `try_from`/饱和助手（新增 `f32_to_u32`/`f64_to_u64`/`f64_to_i64`）；truncation **78→21**，顺带 sign_loss **58→33**，wrap 72 不动 | — |
| T22 | ✅ | `t_sqlite.rs` 的 wrap 热点（inode 位型用 `cast_signed()`，长度/计数/时间戳用 checked，orientation 用 `try_from`）改完；wrap **72→44**，sign 保持 33；`CAST_BASELINE.txt` 同步到 **21/33/44** | — |
| T23 | ✅ | `impl Album`（L288–L1,037，**750 行**）搬到 `src/t_sqlite/album.rs`（文件 759 行）；`t_sqlite.rs` **12,748→12,002 行**；495 测试、clippy 0、unwrap 166、cast 不变 | — |
| T24 | ✅ | 新增 `editCaptureMetadataDialog`（5 例）、`taggingDialog`（5 例）、`albumEdit`（5 例）；组件用例 **6→9 文件 / 19→34 用例**全绿；`typecheck:js`/`:vue` 仍 0；`DedupPane` 挂载桩超 200 行，按计划退化并写进用例注释 | `DedupPane` 本身仍未覆盖（R2 保留） |

**承接关系**：§10 阶段 D 的 T10–T13 已完成；§4 仍有 R1（下一刀 `search_similar_images`/`impl AThumb`/`impl AFile`）、R2（组件 9/87）、R3（真实语料 + T20 CI 首跑）、R4（依赖分裂）、R5（quick-xml 上游）、R7（cast 98，下一档收益递减）、R8（pedantic 2,834）开放；§1d 复审发现的 T12 首跑问题由 T18 离线修掉。**编号延续 T 系列。**

原则不变：**先修跟踪流程、再解锁长期项、最后才动生产代码热点**。每项给出落点与验收口径，且任何一项不得让现有棘轮变差（下表为起点现值）：

| 棘轮 | 现值 | 命令 |
|---|---|---|
| clippy 默认 lint | **0** | `cargo clippy --all-targets -- -D warnings` |
| 全量测试 | **495 passed / 0 failed / 11 ignored** | `cargo test --lib -- --test-threads=1` |
| 生产 `unwrap/expect/panic!` | **166** | `python scripts/count_unwraps.py --check` |
| 危险 cast（trunc / sign / wrap） | 起点 **78 / 58 / 72** → 终值 **21 / 33 / 44** | `python scripts/count_casts.py <clippy.json>` |
| 重复 crate 基线 | **333**（`scripts/cargo_tree_duplicates.baseline.txt`） | `cargo tree -d --prefix none --format "{p}"` |
| 前端 `.ts` / `.js` / `.vue` | **0 / 0 / 0** | `pnpm run typecheck` / `:js` / `:vue` |
| `test:all` | **559 用例 / 61 文件** | `pnpm run test:all` |
| `test:component` | 起点 **19 用例 / 6 文件** → 终值 **34 用例 / 9 文件** | `pnpm run test:component` |
| `test:locales` | **37** | `pnpm run test:locales` |
| `test:browser` | **1 用例 / 1 文件**（独立 job） | `pnpm run test:browser` |
| 前端 `Home` chunk | **42.42 KB** | `pnpm run build` |

> 口径：`pedantic+nursery`（原始 3,052 / 去重 1,508 → 终值 2,834 / 1,401）与 `cargo audit`（本地缓存下 2 条已跟踪公告）本轮仍**不设门禁**，只做观测与记录。

### 阶段 A：跟踪流程止血（对应 §1d.2-1）

| 编号 | 动作 | 落点 | 验收 |
|---|---|---|---|
| T18 | 修掉 `dependency-watch.yml` 首跑必开 issue 的问题：把 `cargo audit --json` 的 vulnerabilities 分成「已知跟踪（RUSTSEC-2026-0194/0195，R5）」与「其他」两段——workflow 内用 `jq` 按 ID 过滤，只有 `unknown_count > 0` 才触发 issue；`known_count` 写进步骤日志与 artifact。不改 `cargo audit` 本身的行为（本地 `--no-fetch` 仍如实报 2 条） | `.github/workflows/dependency-watch.yml` | ① 用本机 `cargo audit --no-fetch --json` 的真实输出离线验证过滤表达式：known=2、new=0；用一条假 ID 验证 new=1；② `workflow_dispatch` 手动首跑一次：不创建 issue、artifact 含 `audit.json`；③ `cargo tree` 比对仍为 drift=0 |

> 备选方案（不采用，原因写下）：在 `src-tauri/.cargo/audit.toml` 写 `ignore` 清单。仓库 `.gitignore` 第 5 行忽略了 `.cargo/`，需要加负向规则才不被忽略，且会把「已跟踪的 2 条」从输出里也藏掉；workflow 侧分栏更透明。

### 阶段 B：解锁 cargo-fuzz（对应 T9 / R3）

| 编号 | 动作 | 落点 | 验收 |
|---|---|---|---|
| T19 | **T9 前置**：把 48 个 `mod` 声明与共享部分从 `main.rs`（864 行）搬进新 `src/lib.rs`，`main.rs` 只留 Tauri builder 与 `lap::...` 引用；`Cargo.toml` 增加 `[lib] name = "lap"`（保留 `[[bin]] name = "Lap"`） | `src-tauri/src/lib.rs`（新）、`main.rs`、`Cargo.toml`、CI 测试命令、`scripts/count_unwraps.py`（如受影响） | 纯重构零行为变化：clippy 0、`cargo test --lib --bin Lap -- --test-threads=1` 仍 **495 passed / 0 failed / 11 ignored**、unwrap 166、cast 78/58/72、pedantic 不增（≤3,052）；`cargo build --bin Lap` 通过；CI 步骤同步改命令并阻断 |
| T20 | R3/T9：新增 `src-tauri/fuzz/`（`cargo-fuzz` crate，3 个 target：`heif_parse`、`libraw_parse`、`jpeg_truncate`），新增 `.github/workflows/fuzz-nightly.yml`（`ubuntu-latest` + nightly + `cargo-fuzz`，每日 15 min + `workflow_dispatch`，语料 artifact 缓存）；**本机 Windows 不做** | `src-tauri/fuzz/Cargo.toml`、`fuzz_targets/*.rs`、`.github/workflows/fuzz-nightly.yml` | 3 个 target 在 CI 上能编译并跑满 15 min 不崩溃；连续 7 天无新崩溃；语料 artifact <20 MB；主门禁 `test-windows` 步骤数不变 |

> 顺序不能反：没有 lib target，`fuzz_targets` 无法 `use lap::t_heif`。T19 在 Windows 本机即可验证（同 crate 重构 + 495 测试），T20 的编译/运行验证只能在 Linux CI 完成——验收口径分开写，不把「脚本写好了」算成「跑通了」。

### 阶段 C：生产热点收敛（对应 R7 / R1 / R2）

| 编号 | 动作 | 落点 | 验收 |
|---|---|---|---|
| T21 | R7 下一档：收敛 `cast_possible_truncation`（78），优先生产热点 `t_utils.rs`(17)、`t_sqlite.rs`+`t_sqlite/person.rs`(14+12=26)、`t_video.rs`(8)、`t_ai.rs`(6)；按长度/索引/坐标语义用 `try_from` 或饱和助手，测试夹具不凑数 | `t_utils.rs`、`t_sqlite.rs`、`t_sqlite/person.rs`、`t_video.rs`、`t_ai.rs`、`CAST_BASELINE.txt` | truncation **78 → ≤50**（至少 28 处为生产代码），sign 58 / wrap 72 不变，`CAST_BASELINE.txt` 同步下调；495 测试、clippy 0、unwrap 166 不变 |
| T22 | R7 收尾档：收敛 `cast_sign_loss`（58）与 `cast_possible_wrap`（72）热点：sign_loss 在 `t_sqlite/person.rs`(12)/`t_sqlite.rs`(11)/`t_utils.rs`(9)；wrap 在 `t_sqlite.rs`(28)/`t_cmds.rs`(8)/`t_utils.rs`(8)/`t_storage.rs`(7)/`t_dedup.rs`(6)；有明确负数/越界语义的用 `try_from`/饱和/改类型，无意义转换直接改类型 | 同上相关文件、`CAST_BASELINE.txt` | sign **≤40**、wrap **≤50**（或对某类语义上无法再降的写明理由，基线只降不升）；其余棘轮不变 |
| T23 | R1 第三刀：把 `impl Album`（L288–L1,037，实测 **750 行**）搬到 `src/t_sqlite/album.rs`（沿用 `person.rs` 的 `use super::*` 子模块模式），`t_sqlite.rs` 留 `mod album;` | `t_sqlite/album.rs`（新）、`t_sqlite.rs` | `t_sqlite.rs` **12,748 → 12,002 行**（≤12,010）；`cargo test` 495、clippy 0、unwrap 166、cast 不变；不改调用点 |
| T24 | R2 组件用例再扩 3 个高风险交互面：`EditCaptureMetadataDialog.vue`（日期模式/GPS 校验与 Clear/Cancel 顺序）、`DedupPane.vue`（保留/删除选择与确认）、`TaggingDialog.vue`（标签增删与非法输入）；若 `DedupPane` 挂载桩超过 200 行，退化为 `AlbumEdit.vue` 并在用例注释写明原因 | `src-vite/tests/components/*.test.js`、`test:component` | 组件用例 **6 → 9 文件 / 19 → ≥30 用例**全绿；`typecheck:vue` 仍 0；不引入新的运行时依赖 |

### 阶段 D：观察与文档（不设独立 T 号，随每轮执行）

- **T12 观测期**：T18 之后从首次 `workflow_dispatch` 成功运行起算，连续 4 周有快照；`quick-xml` 修复版出现即 `cargo update -p little_exif`，R5 关闭。
- **R4/R5 只跟踪**：依赖分裂与新公告由 T18 的 issue 通道暴露，不在本轮手工 pin。
- **报告口径随轮更新**：每次收尾提交前重跑 §1d.1 的门禁表并回填 §1；§1d.2-2 列出的 3 处滞后已在本轮文档提交修正。
- **R8 pedantic**：维持「不动、不入门禁」，只在每轮记录原始/去重两个数字。

### 明确不做（沿用 §9/§10 全部条目 + 本轮新增）

- **R9**（`t_*` 命名前缀统一）：纯可读性，改动面 60+ 文件，收益不抵风险。
- **R10 改回 `panic=abort` / 切换 `opt-level="s"`**：前者重新引入静默闪退；后者 T13 实测产物 **+7.2%**，已否决。
- **为 `e_*` 位置列加索引**：§1c.5 已证伪（不参与 WHERE），加了只是拖慢写入。
- **迁移 31 做增量 FTS 重建**：一次性重建换后续所有搜索正确，增量方案复杂度远高于收益。
- **把 `.vue` 模板错误与脚本错误分开计数 / 升级 `vue-tsc` / 合并成 `typecheck:all`**：理由见 §10「明确不做」。
- **把 pedantic 设为 CI 门禁**：剩 2,834 条（去重 1,401）多为语义相关项，改到 0 的成本与收益不成比例。
- **恢复完整 Playwright E2E**：只保留 T10 的单个浏览器用例（`playwright-core` + 系统 Edge），不接管全站流程。
- **在 Windows 上跑 cargo-fuzz**：cargo-fuzz 只支持 Linux/macOS，T20 固定用 `ubuntu-latest`。

### 执行顺序与依赖

1. **T18**（独立，最小改动先止血）：改 workflow + 离线验证 `jq` 过滤 + 手动首跑一次。
2. **T21 → T22**（互不依赖但都碰生产文件；先做收敛空间最大的 truncation，基线随档下调）。
3. **T23**（会移动 `t_sqlite.rs` 行号，必须排在 T21/T22 碰 `t_sqlite.rs` 之后；`person.rs` 不受影响）。
4. **T24**（前端独立，可在任意点做）。
5. **T19 → T20**（T19 是 Windows 可验证的同 crate 重构；T20 依赖 T19 且只能在 Linux CI 验证；不阻塞其他项）。

每阶段结束重跑全部棘轮命令，把数字回填 §1、§2，并检查 `PROJECT_STATUS.md` 的引用没有过期。

---

## 附录：与旧报告的对应关系

| 旧编号 | 本报告位置 |
|---|---|
| C1–C3、H1–H9、M1–M8、L1–L3 | §3.1–§3.6（全部按主题重排） |
| N1–N7（第二轮） | §3.3（N1/N1-2/N2/N3/N7 → ✅）、§4 R10（N5）、§3.1（N6/L2） |
| F0–F6（第三轮） | §3.2（F0）、§3.4（F1/F2/F7）、§3.1（F4）、§3.2（F3）、§3.6（F6） |
| F1–F8、G1–G7（第四轮） | §3.4（F1/F5/F6/F7/F8）、§4 R7（cast）、§3.2（G1–G3、G6）、§3.1（G4/G5）、§3.3（N5）、§3.7（G7） |
| 第四轮 §8.1–§8.10（收尾轮） | §3.1（C1/L2）、§3.3（N7）、§3.2（M1）、§3.4（M2）、§4 R3（M3）、§4 R1（M6）、§4 R2（M8）、§3.6（F2） |
