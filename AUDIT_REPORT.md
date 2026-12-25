# LAP Performance Experiment — 第八轮独立深度审计与合并报告

审计对象：`C:\Users\Admin\Desktop\lap-dev`（`main` 分支，代码提交 `68e85ee9`、文档提交见 §13.7–§13.10，版本号 `0.0.4`；第八轮原始取证基线为 `5c9eb89b`）
审计日期：2026-12-17（持续更新至 §13.10；§13.6 为计划，§13.7 为第十六轮执行记录，§13.8 为第十七轮复核与下一步计划，§13.9 为第十八轮执行记录，§13.10 为第十九轮复核与下一步计划）
审计方式：**不引用**项目库内旧的 memory / `PROJECT_STATUS.md` / 旧审计与计划文档作为事实依据；所有指标、代码结论、运行期证据均在审计与各轮修复中重新取证、重新实跑。
说明：本报告替换旧版 `AUDIT_REPORT.md` 作为当前唯一审计结论；旧版内容可从 git 历史（`5c9eb89b:AUDIT_REPORT.md`）取回。§1–§9.4 保留各轮取证快照与历史计划；§9.5–§13.10 为第九至十九轮执行记录与下一步计划。

**口径声明（本仓库涉及的所有真实图库）**：本机所有真实图库都是**测试用**的，**一律只作工程验证参照，不是基准**：只能用来测吞吐、峰值内存、稳定性、GPU/CPU 一致性与可复现性；**不得**从中得出识别率/精度/质量结论，**不得**据此调阈值或调参，也**不得**把它们当作「泛化基线」。原因：这些库的目录层级只是**代理标签**（一次拍摄可能有多人、同一人可能出现在多个拍摄集、存在多人合影），不是人工标注的真实身份。准确率口径**只能**来自**人工标注**的评测集（P0-1，仍空缺）；在它就绪之前，唯一可作门禁的数字是**确定性合成基准**。

---

## 0. 结论摘要

### 0.1 缩略图是否已经“从大量碎片图片改为数据库文件”

**在 `lap-dev`（含本轮所有开发改动的分支）中：新生成的缩略图已经是数据库文件（分片 SQLite），不再是“一图一文件”的碎片图片。** 但有三个必须明确的边界：

1. **新写入路径已切换**：`AThumb::insert` 先写 `t_thumb_store`（32 个分片 SQLite 文件 `thumb-00.db … thumb-1f.db`），写成功后 `athumbs.thumb_data` 存 `NULL`，目录库里只留元数据与 `thumb_key`。原 `write_thumb_cache_bytes`（写 `lap-thumbnail-cache/<lib>/<album>/<xx>/<hash>.jpg|webp|png`）在 `lap-dev` 已不存在。
2. **旧碎片文件已纳入启动迁移，但仅限被 `athumbs.thumb_key` 引用的文件**：`lap-dev` 仍保留对旧目录文件的**只读兼容**（`read_thumb_cache_bytes` / `hydrate_output_bytes_for_library`）；S10/N1 后启动维护先搬 `athumbs.thumb_data` 的内联 BLOB，再由 `migrate_legacy_thumbnail_fragments` 把被引用的旧碎片写入 shard 后删除（批量加载 `thumb_key→tier`、每 2,000 个进度日志、单文件持 `access()` 读锁），未被引用的孤儿仍留在旧目录，交给 `clean_unused_cache`。
3. **当前机器上的工作目录 `lap-main` 不是这套实现**：`lap-main`（v0.4.1 快照，无 `.git`、无 `t_thumb_store.rs`）仍在 `t_sqlite.rs:8420-8457` 通过 `write_thumb_cache_bytes` 写每张一个 `.jpg/.webp/.png` 文件。因此“软件”若指 `lap-dev` 构建物，结论为**是**；若指 `lap-main` 快照，结论为**否**。本报告的审计与后续修复对象是 `lap-dev`。

### 0.2 审计总评（更新至代码 HEAD `68e85ee9`，最新复核与计划见 §13.10）

当前门禁：clippy 0、Rust 单测 **525 passed / 0 failed / 11 ignored**（2026-12-16 复跑 30.74 s）、生产 unwrap 166≤166、危险 cast 98（21/33/44）与基线一致、`cargo audit --no-fetch` **0 vulnerabilities / 4 warnings**、重复 crate **329** = 基线；前端本轮未改源码，沿用上轮门禁（三套 typecheck 0、组件测试 9 文件 / 34 用例、`test:all` 559、`test:locales` 2、`test:browser` 1、build 通过、`pnpm audit --prod` 0）。

第八轮发现的缩略图切库问题（F1–F5、F10）已由 P0/P1/P2 修复关闭；第十轮 N3 移除了 `little_exif`，消除了 `quick-xml 0.37.5` 的 2 条高危公告（F7/R1）；第十一轮 M1–M3 补齐了元数据回退与边界测试、启动维护/旧碎片迁移/读锁测试，并把目标后台路径日志收敛到 `t_log`；M2.3 真实环境复测（隔离 profile/库副本）完成了自动 VACUUM、同目录多次扫描与缓存位置切换存储层验证，期间发现并修复两处真实缺陷（WAL 下 VACUUM 后主库不收缩、Windows 缓存位置切换旧 shard 连接池未释放），并补 1 个连接池路径用例（见 §10.6）。第十三轮（§12.5）一次性修复了剩余可由本地代码解决的缺陷：搜索索引判定去全局化与测试隔离（N7/Q8）、启动双扫描/重复缩略图调度（N9/Q13）、缩略图 key 同 size+同秒 mtime 碰撞（新 Q14，含旧库重复 key 迁移 v32）；第十四轮 U1（`607d89e0`，§13.5）完成了单测对真实日志/调试 profile 的彻底隔离。当前仍未关闭/待办：CI/发布远端未实跑（F8/R3/N4，M5 阻塞）、十万级旧碎片迁移耗时/持锁与真实 UI 缓存切换未实测（R5/N8 剩余项）、结构与测试债（F11/N5，M4 可选延后）、其余 `t_utils` 等未纳入 M3 范围的输出、审计 4 条 warning 跟踪（M6）；另外第十四轮复核新增/确认了测试进程仍会写入共享真实日志与调试 profile 临时 shard（Q16）、v32 清理后的旧碰撞 shard 行为孤儿（Q17）及修复后 release 3×1000 未重测（Q15），见 §13。**下一步计划与执行状态见 §10.3–§13。**

---

## 1. 审计对象差异与证据口径

| 项目 | `lap-dev`（审计对象） | `lap-main`（当前工作目录快照） |
|---|---|---|
| git | 有（第八轮基线 `5c9eb89b`；当前 HEAD `1e74a4cb`，main） | 无 `.git` |
| 版本 | `0.0.4` | `0.4.1` |
| Rust 文件 / 行数 | 67 / 73,141（当前 HEAD，第十三轮后） | 50 / 59,617（本次仅抽查缩略图相关） |
| 缩略图实现 | `t_thumb_store.rs` 分片 SQLite；旧碎片只读兼容 | 每张一个图片文件（`write_thumb_cache_bytes`） |
| memory/进度/审计 | `PROJECT_STATUS.md`、旧 `AUDIT_REPORT.md`（本轮不作为证据） | `AUDIT_REPORT_3.md`、`PERF_IMPROVEMENT_PLAN.md`（同样不作为证据） |

本轮所有 `file:line` 均指 `lap-dev` 仓库内相对路径；运行期证据来自本机 `%LOCALAPPDATA%\com.julyx10.lap` 与 `app-config.json` 中配置的缓存根，仅作旁证（见 §2.4 的时效说明）。

---

## 2. 缩略图存储专项确认

### 2.1 写入链（代码证据，第八轮快照；后续修复见 §8–§10）

- `src-tauri/src/t_thumb_store.rs`
  - 路径：`store_root()`（L41-50）= `t_cache_storage::root()/thumbstore`，自定义缓存目录不可用时回落 `t_config::get_app_cache_dir()/thumbstore`；`library_dir()`（L57-65）= `<root>/<library_id>`；
  - 分片：`SHARDS = 32`（L37），`shard_index = blake3(key)[0] & 31`（L67-74），文件 `thumb-{:02}.db`；
  - 表：`CREATE TABLE IF NOT EXISTS thumbs(key TEXT PRIMARY KEY, tier INTEGER NOT NULL, last_used INTEGER NOT NULL, data BLOB NOT NULL)` + `thumbs_lru` 索引（L89-98）；
  - 连接池 `POOL: OnceLock<Mutex<HashMap<PathBuf, Vec<Connection>>>>`，每片最多缓存 4 条空闲连接（L102-128）；`busy_timeout(5s)`（L80）；
  - `get/put/remove/trim_shard/used_bytes/clear`（L144-294），单测 3 个（L296-342）。
- `src-tauri/src/t_sqlite.rs`
  - `AThumb::insert`（L7683-7713）：先 `t_thumb_store::put(library_id, key, tier, data)`，成功后 `stored_blob = None`，再 `INSERT OR REPLACE INTO athumbs(...)`；只有 put 失败才把 BLOB 回写进目录库（内联兜底）。
  - `create_cache_backed_thumb_for_library`（L8028-8095）：注释明确“legacy per-file disk cache is no longer written”，直接走 `insert()`。
  - `fetch_for_library` / `fetch_many_for_library`（L7900-7991）：目录行 `thumb_data` 为空且 `error_code == 0` 时从 `t_thumb_store::get` 取像素；再走 `hydrate_output_bytes_for_library`（L7715-7737）读旧磁盘文件兜底。
  - 写入旧磁盘的 `write_thumb_cache_bytes` 在 `lap-dev` 已不存在（grep 仅剩 read/delete/relocate/cleanup 旧路径）。
- `src-tauri/src/lib.rs` L441-488：启动后台线程持 `FILE_REFRESH_LIBRARY_LOCK`，调用 `AFile::migrate_thumbs_to_store()` 把旧内联 BLOB 搬到 shard，并在 `moved > 0` 时执行 `vacuum_catalog()`。

### 2.2 运行期与磁盘旁证（本机实测，2026-12-16）

- `%LOCALAPPDATA%\com.julyx10.lap\thumbstore\default` 目录存在（创建于 2026-12-15）；`%LOCALAPPDATA%\com.julyx10.lap` 下没有 `lap-thumbnail-cache` 碎片目录。
- `app-config.json` 把 `thumbnail_cache_dir` 指到 `\\?\D:\hegre-archives\1111\lap-thumbnail-cache`；该目录下只有空的 `default/`，没有 `thumbstore/`。
- 目录库 `%LOCALAPPDATA%\com.julyx10.lap\libraries\default.db`（**纠正**：早前用 `mode=ro` 省略 `-wal` 重放，读出 0 行是假象；以下数字来自连同 `default.db-wal` 16 MB 一起复制到临时目录后打开的结果）：
  - 文件 1,950,478,336 B（约 1.95 GB），`page_size=4096`、`page_count=476,191`、`journal_mode=wal`、`auto_vacuum=0`、`user_version=30`；
  - 表 `afiles` 8,660 行、`athumbs` 8,654 行、`afolders` 162 行、`albums` 1 行；`athumbs.thumb_data` 非空 0 行、`thumb_key` 非空 8,654 行；
  - `freelist_count=466,818`（约 1.91 GB 空闲页，按 4096 字节/页）；
  - 该库最后修改时间 2026-12-15 01:27，早于当前 `lap-dev` 构建物（`Lap.exe` 2026-12-16 00:47）与迁移 31，因此它是旧构建留下的状态；但恰好证明“空闲页不会被回收”的问题（见 F2）。
- **VACUUM 实测**（N0）：把上述目录库复制到 `E:\lap-audit-vacuum.db` 后执行 `PRAGMA wal_checkpoint(TRUNCATE); VACUUM;`：文件从 **1,950,478,336 B → 37,593,088 B（约 35.8 MiB）**，`page_count` 476,191 → 9,178，`freelist_count` 466,818 → **0**；`afiles`/`athumbs` 行数保持 8,660/8,654，`user_version=30`、`auto_vacuum=0` 不变。
- `crash.log` 只有历史 ndarray 广播 panic 记录（本次未复现新崩溃）。

**注意**：当前本机两个可能缓存根（自定义根与 `%LOCALAPPDATA%\thumbstore`）都没有 shard/旧碎片文件，8,654 行 `athumbs` 只有 `thumb_key` 而无像素缓存，因此下次浏览/扫描会按 miss 重新生成；无法用本机现有样本证明“新导入后 shard 增长”，只能由代码、单测（含并发写与损坏自愈用例）确认新写入路径。

### 2.3 结论（给用户的直接答复）

- 缩略图像素主存储：**是数据库文件**——`<缩略图缓存根>/thumbstore/<library_id>/thumb-00.db … thumb-1f.db`（SQLite，32 分片，每片预算 96 MB，LRU 淘汰）。
- **不是**“所有旧碎片都会立刻消失”：旧 `lap-thumbnail-cache/<library_id>/<album_id>/<2字符>/<hash>.(jpg|webp|png)` 仍可只读兼容读取；S10 已加入启动后台迁移（`migrate_legacy_thumbnail_fragments`）把被引用的旧碎片写入 shard 后删除，未被 `athumbs.thumb_key` 引用的孤儿仍留在旧目录，交给 `clean_unused_cache`。

---

## 3. 本轮重新实测基线

### 3.1 Rust

| 指标 | 实测值 | 备注 |
|---|---|---|
| Rust 源文件 / 物理行 | 67 / 73,038 | 按 `src-tauri/src/**/*.rs` 逐文件换行数统计（M2.3 后）；最大 `t_sqlite.rs` 7,230 行（`impl AFile` 在 `t_sqlite/file.rs` 5,135 行）、`t_utils.rs` 6,541 行、`t_cmds.rs` 6,263 行 |
| `cargo test --lib -- --test-threads=1` | **522 passed / 0 failed / 11 ignored**（30.67 s） | M2.3 后全量重跑通过 |
| `cargo clippy --all-targets -- -D warnings` | **0** | 通过 |
| 生产 `unwrap/expect/panic!` | **166 ≤ 166** | `python scripts/count_unwraps.py --check` |
| 危险 cast（trunc/sign/wrap） | **21 / 33 / 44 = 98** | `scripts/count_casts.py`，与 `CAST_BASELINE.txt` 一致 |
| clippy pedantic+nursery | **2,834 原始 / 1,401 去重** | warning 级；主要 `redundant_pub_crate` 366、`cast_lossless` 280、`cast_precision_loss` 243、`doc_markdown` 229 |
| `cargo audit --no-fetch` | **0 vulnerabilities + 4 warnings**（N3 后） | 原 `quick-xml 0.37.5` × 2（RUSTSEC-2026-0194/0195）随 `little_exif` 移除消除；剩余 warning：chrono、paste、proc-macro-error、glib 0.18.5（Linux 目标） |
| 重复 crate 集合 | **329 条，与 `scripts/cargo_tree_duplicates.baseline.txt` 集合一致**（N3 后由 333 降至 329） | 移除 brotli 8.0.4、little_exif、quick-xml 0.37.5/0.42.0 重复项 |
| `#[tauri::command]` | 249 | — |
| `unsafe {` / `unsafe fn` 行匹配 | 66 | 仅作规模参考，未逐项人工复核 |
| Rust TODO/FIXME/HACK | **0** | — |
| 硬编码密钥扫描 | 0 命中 | `sk-…`/`AKIA…`/`ghp_…`/`PRIVATE KEY` |
| 日志调用（按调用行） | `lap_warn!` 7、`lap_info!` 2、`lap_error!` 0；`eprintln!` 155、`println!` 204 | 见 F9 |

### 3.2 前端

| 项 | 实测值 |
|---|---|
| `typecheck` / `typecheck:js` / `typecheck:vue` | 均 0 错误（基线 0 / 0 / 0） |
| `test:component` | 9 files / 34 tests passed（3.84 s） |
| `test:all` | 559 passed / 0 failed（61 个文件） |
| `test:locales` | 2 passed |
| `test:browser` | 1 passed（Edge headless，约 4.5 s） |
| `build` | 通过（2.29 s）；主要块：`Content` 433.29 kB、`Video` 289.14 kB、`utils` 231.88 kB、`leaflet` 151.29 kB、`StatusBar` 148.27 kB、`MoveTo` 114.18 kB、`Settings` 84.40 kB |
| `pnpm audit --prod` | No known vulnerabilities |
| 测试文件覆盖 | 顶层 63 个测试文件 = `test:all` 61 + `localeKeys` + `tagFilter.browser` + 组件 9 个，无文件漏出门禁 |
| 前端源码（`src/`） | 87 个 `.vue` / 56,159 行；16 个 `.js` / 4,483 行；48 个 `.ts` / 6,638 行 |
| XSS 面 | `v-html` 0、`innerHTML` 0、`eval(` 0、`new Function` 0、`document.write` 0 |
| `console.log` | 源码 0 命中；`dist/assets/*.js` 0 命中 |
| TODO | 真实 TODO 1 处：`src-vite/src/components/Image.vue:1945`（其余为西语 locale 中 “Todos” 等误命中） |

---

## 4. 本轮发现清单

> 状态图例：🔴 高（建议发布前修）/ 🟠 中 / 🟡 低。除特别说明外均为本轮独立发现，不依赖旧审计编号。

### F1 🔴 `needs_refresh` / `cache_file_present` 不认识 thumbstore → 每次重扫/刷新都强制重生成全部缩略图

- **证据**：`src-tauri/src/t_sqlite.rs:7752-7776` `fetch_record_on` 的 `has_blob` 只看 `COALESCE(length(thumb_data),0)>0`；`cache_file_present`（L7822-7842）只检查旧版磁盘文件；`needs_refresh`（L7865-7893）返回 `!cache_file_present(...)`。新架构下 `athumbs.thumb_data` 恒为 NULL（像素在 shard 中），旧文件也不存在，因此对任何 shard 命中的行：`has_blob=false` → `cache_file_present=false` → `needs_refresh=true`。
- **影响链**：
  - `t_utils.rs:5232-5270` `index_single_file`：`thumbnail_ready=false`，`force_regenerate=true`，每个已索引文件重扫时都重新入队缩略图任务；
  - `t_sqlite.rs:8207` `refresh_file_and_thumbnail` → `needs_refresh=true` → `get_or_create_thumb_locked(force=true)` 绕过缓存直接重生成；
  - `process_thumbnail_task`（`t_utils.rs:5320-5332`）每次对图片/RAW 又走一次 `refresh_file_and_thumbnail`；后续 `generate_embedding` 因已有 embeds 会快速返回，但解码/编码缩略图是实打实的 CPU 开销；
  - 进度与 `search_ready_immediately`/`processed_immediately` 也因此偏小；
  - 运行期 `scan-timing.log` 旁证：同一目录第二次扫描 `files=5 new=0 updated=5 ... tasks_scheduled=5`，没有收敛为 0 任务。
- **备注**：`get_thumb_if_available` 浏览路径不受此影响（直接 `fetch` 能从 shard 取到），所以界面看起来正常，问题只在扫描/刷新/导入路径，容易被漏掉。
- **修复方向**：给 `t_thumb_store` 增加 `contains(library_id, key, tier)`（或让 `fetch_record_on` 把 shard 命中计入 `has_bytes`）；`cache_file_present` 同时检查 shard；保持 `error_code != 0` 的现有语义；补回归测试（见 §5 S1）。

### F2 🔴 目录库 VACUUM 只在 `moved > 0` 时触发；空闲页可永久占住 GB 级空间

- **证据**：`src-tauri/src/lib.rs:469-488` 只有 `migrate_thumbs_to_store()` 返回 `moved > 0` 才调用 `vacuum_catalog()`；`Ok(report) if report.failed > 0` 分支只 `eprintln`。`t_sqlite.rs:6847-6915` 的 `migrate_thumbs_to_store` 只搬 `thumb_data IS NOT NULL` 的行。
- **运行期实测**：`default.db` 8,660 afiles / 8,654 athumbs（`thumb_data` 均为 NULL）却有 466,818 空闲页（约 1.91 GB），`auto_vacuum=0`，总大小 1.95 GB；这个库下次启动 `moved=0`，**永远不会自动 VACUUM**。UI 也没有可回收空间提示或手动 vacuum 命令（`vacuum_catalog` 仅被 `lib.rs` 这一处调用）。备份副本实测 VACUUM 后 1.95 GB → 35.8 MiB、freelist 归零（§2.2）。
- **影响**：仅“旧库迁移过一次但迁移后腾出的页/后来删除产生的页”就足以留下 GB 级垃圾；还可能持续拖慢备份、复制和 `get_library_info` 显示。
- **修复方向**：启动维护按 `freelist_count * page_size` 判定（例如 ≥128 MB 或空闲页占比 ≥20%）独立触发 VACUUM，而不是绑定 `moved > 0`；失败写 `t_log` 并在下次重试；可顺手显示可回收字节数；补测试（见 §5 S2）。

### F3 🔴 缓存位置迁移与库删除都漏掉 `thumbstore`；`CACHE_IO` 锁也管不住 shard 读写

- **证据**：
  - `t_cache_storage.rs:205-236` `album_trees` 只发现 `<library_id>/<数字 album_id>` 目录；`migration_file_count`（L255-275）只统计这些目录；`transfer_cancellable`（L451-585）只复制/清理这些树；`change()`（L700-795）提交 `thumbnail_cache_dir` 后 `ROOT_CACHE.commit` 生效，新根下 `thumbstore` 为空，旧根的 shard **既不迁移也不清理**。
  - `t_config.rs:819` 删除库时调用 `t_cache_storage::remove_library_cache(id)`，后者（L648-669）只 `remove_dir_all(root/<id>)`（自定义根 + 默认根），没有删除 `root/thumbstore/<id>`；`t_cache_storage.rs` 全文未出现 `thumbstore`。
  - `t_cache_storage.rs:124-128` `access()` 读锁注释说“Hold across path resolution and filesystem access. Migration cannot switch roots mid-operation”，但 `t_thumb_store.rs` 的读写/清理函数没有任何地方调用 `access()`；`change()` 的 `CACHE_IO.try_write()`（L706）无法阻止并发的 shard 读写，迁移期间仍可能在写入旧根或与新根切换 race。
  - `t_thumb_store.rs:279-294` `clear()` 先 `drop_pool_under` 再删主/`-wal`/`-shm` 是对的，但 `remove_library_cache` 并未调用它。
- **影响**：用户修改“缩略图缓存位置”后，所有已有缩略图会瞬间 miss 并重新生成（旧数据留在原盘占用空间）；删除库后 shard 文件永久残留；迁移/清缓存并发时可能写到旧根或产生 Windows 句柄删除失败。
- **修复方向**：见 §5 S3。

### F4 🟠 批量删除 / 清理未见文件 / 库删除都把 shard 行留在库里（遗忘即泄露）

- **证据**：
  - `t_sqlite.rs:3212-3236` `AFile::delete` 会 `t_thumb_store::remove`（单条）；但 `AFile::batch_delete`（L3238-3265）只删 `athumbs`/`afiles` 行，不删 shard；`t_cmds.rs:2375/3075/3598/4125` 的批量移动、导入回滚、批量删除、删除组提交全走 `batch_delete`。
  - `t_sqlite.rs:5282-5294` `delete_unseen_in_album` 直接 `DELETE FROM afiles ...`（无 shard 清理）。
  - `t_sqlite.rs:8320-8334` `AThumb::delete` 只删旧磁盘文件 + 目录行，不删 shard；`t_cmds.rs:3826` 用它清理 RAW 配对缩略图。
  - 库/文件夹级删除同理（`t_sqlite.rs:866/911/963` 只 `DELETE FROM afiles`）。
- **影响**：被删除照片的缩略图像素仍以 BLOB 形式留在 `thumb-*.db` 中，直到 shard 超预算 LRU 裁剪（单 shard 预算 96 MB，且见 F5 裁剪本身失效）或整库 `purge_thumbnail_cache()`；与 `AFile::delete` 注释“deleted photo must vanish from the grid immediately instead of leaving an orphan in the shard”的设计意图冲突，也有本地残留/隐私语义问题。
- **修复方向**：见 §5 S5。

### F5 🟠 shard 的 `auto_vacuum` 实际从未生效，LRU 删除不回收文件空间，且 `trim_shard` 可能反复全表聚合

- **证据**：`t_thumb_store.rs:84-88` 设置顺序为 `page_size` → `journal_mode=WAL` → `synchronous` → `auto_vacuum=INCREMENTAL`。本机用 SQLite 3.49.1 按同样顺序实测：新建库后 `PRAGMA auto_vacuum` 仍为 **0**；把 `auto_vacuum` 提到 `journal_mode` 之前才得到 2（INCREMENTAL）。原因是 `journal_mode=WAL` 会先初始化数据库头/首次写入，此后 `auto_vacuum` 改动在无 VACUUM 时不生效。
- **次生影响**：`trim_shard`（L224-260）末尾 `PRAGMA incremental_vacuum;` 在 `auto_vacuum=0` 下不释放页；`put`（L175-196）判断 `metadata(path).len() > 96 MB * 1.25` 后调用 `trim_shard`，但删除行后**主文件大小不会下降**（只在 `-wal` 里周转），所以超过 120 MB 之后每次 `put` 都会触发一次 `SELECT SUM(LENGTH(data))` 全表聚合（数据量已降到 96 MB 以下也不停止），与注释“只在超预算时做一次聚合”的性能目标相反。
- **修复方向**：见 §5 S4。

### F6 🟠 `thumbstore` 与缓存根回退的边界问题（静默内联回写 / 根漂移 / 统计不含 WAL）

- **证据**：
  - `t_sqlite.rs:7689-7696`：`put` 失败时 `stored_blob` 保留原 BLOB，把像素写回目录库，而不是报错/仅记日志；自定义盘不可用或 SQLITE_BUSY 时会让目录库重新膨胀，且用户无感知。
  - `t_thumb_store.rs:41-50` `store_root()`：`t_cache_storage::root()` 返回 Err（自定义目录不可用）时静默回落到 `%LOCALAPPDATA%/thumbstore`；之后该盘恢复，同一库的读取改回自定义根，回退期间写入的缩略图就变成永久 miss（且这期间 `clear`/`used_bytes` 只统计当前根，无法清掉回退根里的数据）。
  - `t_thumb_store.rs:263-275` `used_bytes` 只统计 `thumb-*.db` 主文件，不计 `-wal`/`-shm`；`t_cmds.rs:516` 用它报告缓存占用，可能明显低估。
  - `library_dir`（L57-65）把非 ASCII 字母数字都替换为 `_`，理论上有 ID 碰撞风险（当前库 ID 为 UUID 风格，风险低）。
- **修复方向**：见 §5 S5/S6。

### F7 ✅ 已关闭：移除 `little_exif`，`quick-xml 0.37.5` 公告消除（原：`quick-xml 0.37.5` 2 个高危公告经由 `little_exif 0.6.23`）

- **关闭（N3，见 §9.6）**：`little_exif` 已从 `Cargo.toml`/`Cargo.lock` 移除，`Cargo.lock` 仅保留 `quick-xml 0.42.0`；`cargo audit --no-fetch` vulnerabilities=0。元数据读取改用 kamadak-exif（支持 JPEG/WebP/PNG/HEIF/RAW），编辑输出的 JPEG/WebP EXIF 写入由项目内实现，新增 JPEG/WebP 往返测试。
- **原证据**：`src-tauri/Cargo.toml:46` 直接依赖 `quick-xml = "0.42.0"`，但 L62 `little_exif = "0.6.23"` 的传递依赖锁定 `quick-xml 0.37.5`，其 `src/xmp.rs:22` 使用 `quick_xml::Reader::from_reader`，最终 Cargo.lock 里并存 `quick-xml 0.37.5` 与 `0.42.0`。`cargo audit --no-fetch`（本机缓存 1,651 条公告）报：
  - `RUSTSEC-2026-0194`（high 7.5）duplicate attribute names 二次方时间；`little_exif` 的 `remove_exif_from_xmp` 读 XMP 时可达（PNG 写元数据/复制元数据路径经过它；`t_image.rs:1023-1076` 的 little_exif 路径在 JPEG/WebP 编辑输出中启用，PNG 的 XMP 清洗函数在 little_exif 内部 PNG 写入时调用）；
  - `RUSTSEC-2026-0195`（high 7.5）`NsReader` 无限命名空间分配；little_exif 用的是 `Reader` 不是 `NsReader`，按当前代码路径**不可达**，但同一公告源仍会出现在 audit 输出。
- **其余 audit warning**：`chrono 0.4.46` unmaintained（RUSTSEC-2026-0543，无修复版本）、`paste 1.0.15` unmaintained、`proc-macro-error 1.0.4` unmaintained、`glib 0.18.5` unsound（RUSTSEC-2024-0429，Linux 目标依赖；本分支只发 Windows，记录跟踪）。
- **现状**：CI 的 `ci-tests.yml` 不跑 `cargo audit`；`dependency-watch.yml` 把这两条列为 `KNOWN_ADVISORIES`，只对未知公告/审计失败/重复 crate 漂移开 issue。即这 2 条已被“接受但未修”，并非本轮新引入。
- **修复方向**：见 §5 S7。

### F8 🟠 CI/发布链一致性：pr-build/release 用 pnpm 9，而仓库锁定 pnpm 12.29.0；ffmpeg 下载无哈希校验

- **证据**：
  - `src-vite/package.json:6` `"packageManager": "pnpm@12.29.0"`；`pnpm-lock.yaml` 的 `importers` 有 `packageManagerDependencies.pnpm: 12.29.0`、`lockfileVersion: '9.0'`；`ci-tests.yml:43-44` 用 corepack（遵守 packageManager）。
  - `pr-build.yml:51-54` 与 `release.yml:39-41` 却显式 `pnpm/action-setup@v4 version: 9`；用 pnpm 9 读取 pnpm 12 写出的锁文件/字段存在解析差异或安装非预期版本的风险，且与本地门禁（pnpm 12）不在同一工具链上。
  - `scripts/download_ffmpeg_sidecar.ps1:57-58` 直接 `Invoke-WebRequest` 后即可使用，未像 `download_models.ps1:22-26` 那样校验 SHA-256；CI 发布链会下载并打包这些二进制。
  - `fuzz-nightly.yml:46` 缓存 key 用 `${{ github.run_id }}`（每次唯一）+ restore-keys，会导致每次都新建缓存条目（缓存只增不减）；且无失败时上传 corpus，下次靠 restore 前缀回退，行为可用但缓存管理可优化。
  - `dependency-watch.yml` 依赖在 runner 上 `cargo audit --json` 的 `audit.json`/`audit.err` 输出形式与 `jq` 解析；本轮仅本地静态阅读，未在 GitHub Actions 上实际运行验证（此前记录的“首跑待验证”仍成立）。
- **修复方向**：见 §5 S8。

### F9 🟡 运行期可观测性仍偏弱：日志设施使用面很小，维护/迁移失败只进 stderr

- **证据**：`t_log.rs` 提供 2 MiB 轮转 `lap.log`，但全仓只有 `lap_warn!` 7 处、`lap_info!` 2 处、`lap_error!` 0 处；同时仍有 `eprintln!` 155 行、`println!` 204 行。`lib.rs` 的迁移/VACUUM 失败（L476-486）、`AFile::delete_unseen_in_album` 失败、缓存迁移告警 `t_config.rs:819-821` 等仍走 `eprintln!`，release GUI 下不会进入 `lap.log`；`crash.log` 的 backtrace 符号化也只显示 `onig_*` 等无效栈帧（历史 panic 记录可读性差）。
- **影响**：F2/F3 这类后台维护失败在用户机上无法定位；配合 F1 的重复重生成也很难从日志发现。
- **修复方向**：见 §5 S9。

### F10 🟡 旧版碎片缓存没有迁移/清理闭环；模块注释与现状不一致

- **证据**：
  - `t_sqlite.rs:7303-7436` 的 `get_thumb_cache_path_for_key`、`read_thumb_cache_bytes`、`delete_thumb_cache_for_key`、`clean_unused_cache`、`relocate_thumb_cache_for_key` 仍在，且 `clean_unused_cache` 只清理引用的 legacy 文件；已迁入 shard 的旧行没有删除旧文件的路径（key 仍被 `athumbs` 引用时 `clean_unused_cache` 不会删它，哪怕它已经只在 shard 里）。
  - `t_thumb_store.rs:10` 顶部文档仍写 `%LOCALAPPDATA%\<app>\thumbstore\<library-id>\...`，但实际 `store_root()` 优先跟随 `thumbnail_cache_dir` 自定义根（L42-48），文档与运行行为不一致。
  - `migrate_thumbs_to_store` 只处理 `athumbs.thumb_data`，不处理旧磁盘文件；也没有测试。
- **影响**：从 `lap-main` 时代升级上来的用户，旧 `lap-thumbnail-cache/<lib>/<album>/...` 会长期占磁盘；用户以为“已全部改为数据库”时容易困惑。
- **修复方向**：见 §5 S10。

### F11 🟡 结构与测试债

- **结构**：`t_sqlite.rs` 仍 12,002 行（占 Rust 代码 17.0%），其中 `impl AFile` 约 4,996 行（L2110-7105）、`impl AThumb` 约 1,227 行（L7137-8363）尚未拆分；已有 `t_sqlite/{album,person}.rs` 说明拆分模式可行。
- **测试缺口（直接影响本轮 F1-F5 都漏检）**：
  - `t_thumb_store` 只有 3 个单元测试（分片、tier、并发写），**没有**与 `athumbs`/目录库/缓存位置/清理的集成测试；
  - `migrate_thumbs_to_store`、`purge_thumbnail_cache`、`vacuum_catalog` 在 `t_sqlite.rs` 里没有单测；
  - `t_cache_storage.rs` 的迁移测试全部基于旧 `default/1/ab/a.jpg` 形态，没有 `thumbstore` 目录场景；
  - 无“重扫不重生成缩略图”的回归测试。
- **修复方向**：见 §5 S9/S11。

### F12 🟡 其它（低优先级/记录项）

- **Linux-only 依赖告警**：`glib 0.18.5` unsound 来自 Tauri/GTK 传递依赖，Windows 分支实际不链接；随 `cargo update` 可再观察。
- **CSP**：`style-src 'self' 'unsafe-inline'` 仍开放内联样式（Vue/动态样式需要，非新问题）；无 `v-html`/`innerHTML`/`eval` 运行时面；本地回环媒体服务（`t_http.rs`）使用随机 128-bit 路径 token + `SafePathBuf` + asset scope + Origin 白名单，并已有 Range/403/416/OPTIONS 单测，未发现可绕过点。
- **破坏性路径校验**：`validate_destructive_target` 在 `t_cmds.rs` 多处调用（L1083/2115/2191/2192/2340/2341/3553/3556/4053/4067），与旧结论不同本轮只做了调用点核验，未穷举所有写接口。
- **下载/模型**：`download_models.ps1` 有 SHA-256 校验（L22-26）；ffmpeg 脚本缺校验（见 F8）。
- **本轮未验证项**：未在真实 15 万张库上重测导入吞吐（本机当前库为空）；未在 GitHub Actions 上实跑 `dependency-watch.yml`、`fuzz-nightly.yml`（fuzz 目标在 `src-tauri/fuzz/`，依赖 nightly/Linux 环境）；未审计第三方原生库（LibRaw/libjpeg-turbo/libheif/libde265）内部实现。

---

## 5. 下一步修复与优化详细步骤

> 约定：改代码在 `C:\Users\Admin\Desktop\lap-dev`；只做本地 commit，不 push；每步完成后必须跑列出的验收命令并保持全部门禁不退化。不要引入 AB 开关式“同时保留两条路径”的绕行，直接修正当前实现并在测试中锁住。

### P0（先做，缩略图与目录库正确性）

#### S1 让扫描/刷新识别 thumbstore 命中（修 F1）

1. **`src-tauri/src/t_thumb_store.rs`**
   - 增加 `pub fn contains(library_id: &str, key: &str, tier: u32) -> bool`：若 shard 文件不存在直接 false；通过 `with_shard` 执行 `SELECT 1 FROM thumbs WHERE key=?1 AND tier=?2 LIMIT 1`，命中为 true。
   - 建议同时增加 `pub fn remove_many(library_id: &str, items: &[(String, u32)])`（供 S5 批量清理；按 shard 分组，每组一次 `with_shard`）。
2. **`src-tauri/src/t_sqlite.rs`**
   - `cache_file_present(&self, file, library_id, has_blob)`（L7822-7842）：在 `has_blob` 检查后，若 `thumb_key`/`thumb_size` 存在，先查 `t_thumb_store::contains(library_id, key, tier)`；命中即返回 `Ok(true)`；否则再走旧磁盘文件检查。
   - 可顺手把 `fetch_record_on` 的返回 `bool`（has_blob）语义在注释中写清“仅内联 BLOB”，避免误用；或直接把 shard 命中并入返回值，二选一，不要两处重复查询。
   - 检查 `needs_refresh` 在 `error_code != 0` 时的行为不受影响（仍然返回 true，保证失败重试语义）。
3. **回归测试（Rust，加到 `t_sqlite.rs` 测试模块或专用测试文件）**
   - 使用现有 `TEST_DB_PATH` 机制/临时库：插入文件 + 写入 shard 缩略图（`insert()`），断言 `athumbs.thumb_data IS NULL`，`fetch` 能得到像素，且 `AThumb::needs_refresh` 返回 **false**；
   - `t_thumb_store::remove` 后或改 `thumb_mtime` / `thumb_size` 后返回 **true**；
   - 旧 `lap-thumbnail-cache` 文件命中场景仍返回 false（保留兼容）。
4. **验收命令**
   - `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1; cargo test --lib -- --test-threads=1`（目标：≥497 passed / 0 failed）；
   - `cargo clippy --all-targets -- -D warnings`（0）；
   - `python scripts/count_unwraps.py --check`（不升）；`python scripts/count_casts.py <pedantic.json>`（21/33/44 不升）；
   - 人工/脚本复跑两次同目录扫描，`scan-timing.log` 第二次 `tasks_scheduled` 不再为 5（应为 0 或仅剩余未完成任务）。

#### S2 目录库空闲空间回收（修 F2）

1. **`src-tauri/src/lib.rs`**（L441-488 启动维护）
   - 不再只以 `moved > 0` 决定 VACUUM：迁移结束后（无论 moved 是否为 0）调用一个检查函数（或直接在 `AFile::maintenance_after_migration()` 内）读取 `PRAGMA freelist_count` 与 `PRAGMA page_size`，当 `freelist_count * page_size >= 128 MiB`（阈值可常量化，例如 `VACUUM_MIN_FREE_BYTES`）或空闲页占比 ≥ 20% 且库空闲时调用 `vacuum_catalog()`；保留 `FILE_REFRESH_LIBRARY_LOCK` 互斥与现有“忙则下次启动再试”的重试策略。
   - 失败改用 `t_log::lap_warn!`/`lap_error` 落盘，并在下个启动周期重试（不阻塞窗口启动）。
   - 可选择在 `get_library_info` 返回新增字段 `reclaimableBytes`（前端未要求，先只做日志/后端字段，不动 UI 也行；若动 UI需同步 i18n 测试基线）。
2. **`src-tauri/src/t_sqlite.rs`**
   - 抽出 `pub fn catalog_freelist_bytes() -> Result<u64, String>`（`page_size`/`freelist_count` 查询），供启动维护与测试使用；`vacuum_catalog` 保持 `wal_checkpoint(TRUNCATE)` + `VACUUM`，并确认 VACUUM 后 `user_version`/表结构/FTS 索引保持。
   - `migrate_thumbs_to_store` 的 `failed` 情况输出细节（多少行/原因），避免只打一个数字。
3. **测试**
   - 临时库写入若干行后 `DELETE` 制造 freelist，断言 `catalog_freelist_bytes()` > 阈值判定成立；调用 `vacuum_catalog()` 后 freelist 降至 0 且原有表/触发器/用户数据仍可查。
   - 可选：模拟 `moved=0` 但 freelist 超阈值时维护函数仍触发 vacuum（把判定逻辑抽成纯函数便于单测）。
4. **验收**
   - 全 Rust 门禁绿；
   - ~~对当前机器 1.95 GB 空库做一次备份后手动验证~~ **N0 已完成**：备份副本 VACUUM 后 1.95 GB → 35.8 MiB、`freelist_count` 466,818 → 0（§2.2）。

#### S3 缓存位置迁移、库删除与并发锁覆盖 thumbstore（修 F3）

1. **`t_thumb_store.rs`**
   - 新增内部辅助 `pub(crate) fn drop_pool_under_root(root: &Path)` 或把 `drop_pool_under` 暴露给 `t_cache_storage`；
   - `clear_library_under(root: &Path, library_id: &str) -> Result<u64, String>`：在指定根下删除 `<root>/thumbstore/<library_id>/thumb-{00..31}.db{,-wal,-shm}`（先释放该路径池连接，兼容 Windows 句柄）；`clear(library_id)` 调用它；
   - 所有读写入口（`get/put/remove/clear/used_bytes/library_dir` 的根解析与文件访问区间）获取 `t_cache_storage::access()` 读锁；注意 `access()` 守卫生命周期不要跨 await/回调，避免与 `change()` 的 `try_write()` 形成死锁（`change()` 在持写锁期间只做配置/文件迁移，不调用 thumbstore 写接口）。
   - `store_root()` 在当前 `root()` 失败时：**记录 `t_log` 警告并返回 Err（不要静默回落）**，或者明确回落策略并让 `used_bytes/clear` 覆盖双根；建议至少先写日志并在 `used_bytes` 汇总双根，避免根漂移产生隐藏数据。
2. **`t_cache_storage.rs`**
   - `migration_file_count()`：除 `album_trees` 外统计 `<source>/thumbstore/<library_id>/thumb-*.db*` 文件数；
   - `change()`：把各库 `<source>/thumbstore/<library_id>` 纳入迁移计划。推荐做法：把 thumbstore 目录作为额外的迁移项写入现有 `MigrationJournal`（需要扩展 journal 校验，允许名字为 `thumbstore/<safe-library-id>` 的路径；或者复用现有两段式路径规则但 `.lap-thumbnail-migration-*` stage 里一并复制、rename 到 target，提交配置成功后再清理 source 的 thumbstore）；因为它是可丢弃缓存，最低限度也要在提交后清理旧根 thumbstore 并保证失败不破坏新根数据，但不能直接丢掉不迁移（否则用户“换位置”后全库缩略图 miss 重生成，体验等同清空缓存）。在迁移期间由 `CACHE_IO` 写锁与新加的 `t_thumb_store::access()` 读锁互斥。
   - `destination_has_content` 检查同时覆盖 `target/thumbstore`；
   - `remove_library_cache_from_roots`：对每个根除删除 `<root>/<library_id>` 外，调用 `t_thumb_store::clear_library_under(root, library_id)`；`t_config.rs:819` 的 warning 收集保持。
   - `remove_album_cache` 不需要动 shard（key 不含 album_id），但需确认 `relocate_thumb_cache_for_key` 仍只处理 legacy（注释写清）。
3. **测试（`t_cache_storage.rs` 测试模块新增）**
   - 构造 source 根：`default/1/ab/a.jpg` + `thumbstore/default/thumb-00.db`；调用 `transfer`/`change` 的测试版本，断言 target 下两者都在、source 旧文件清理、`migration_file_count` 包含 shard 文件、目标非空校验能看到 thumbstore；
   - `remove_library_cache_from_roots` 含 `thumbstore/default` 的场景：断言 shard 目录被删除；
   - 在 Windows 上验证池连接释放后删除不报 “file in use”。
4. **验收**
   - 全 Rust 门禁绿；新增测试全部通过；
   - 手工验证（若有临时目录脚本）：切换缓存目录后新 `thumbstore/default/thumb-XX.db` 存在、旧根 `thumbstore` 已清理、`migration_file_count` 数值与文件数一致。

#### S4 修复 shard `auto_vacuum` 与 LRU 裁剪（修 F5）

1. **`t_thumb_store.rs::open_shard`**
   - 改为顺序：`page_size=8192` → `auto_vacuum=INCREMENTAL` → `journal_mode=WAL` → `synchronous=NORMAL` → `cache_size=-16384`；不要用 `let _ =` 丢掉关键 pragma 结果，至少把失败写 `lap_warn`。
   - 对已存在的旧 shard（`PRAGMA auto_vacuum != 2`）：可在首次打开时判断并执行一次 `VACUUM`（在新建连接/无并发写时，成本取决于 shard 大小；注意若旧 shard 很大，一次性迁移耗时，可放到启动维护失败重试或限制单次）；或者在 `AFile` 维护流程里统一 `VACUUM` 旧 shard。做出明确选择并注释。
2. **`trim_shard`**
   - 保持“超预算才聚合”的语义不变，但修正后 `metadata(path).len()` 才会随 `incremental_vacuum` 下降；另外注意 `metadata(path)` 不包含 `-wal` 文件大小，建议用 `PRAGMA page_count * page_size`（主库页数）+ `-wal` 文件大小，或更简单：仅在 `used > budget`（通过一次 SUM 判断）时再删，避免在 96MB~120MB 区间每次 put 都 SUM；也可缓存“上次 trim 后的 size”在进程内。
   - 验证 `trim_shard` 删除后 `PRAGMA incremental_vacuum;` 让 `page_count` / 文件大小下降。
3. **测试**
   - 新建 shard 后断言 `PRAGMA auto_vacuum == 2`、`page_size == 8192`、`journal_mode == wal`；
   - 写入大量 blob 后调用 `trim_shard(conn, small_budget)` 断言剩余总字节 ≤ budget 且 `PRAGMA freelist_count` 下降/文件大小下降；
   - 重复 put 超过阈值时验证不会每次失败或无限膨胀（可只断言稳定性，不写脆弱性能阈值）。
4. **验收**：`cargo test --lib` 新增用例通过；clippy 0；现有 495 用例不退化。

#### S5 缩略图生命周期清理（修 F4 + F6 部分）

1. **批量删除/扫描清理**
   - `AFile::batch_delete`（L3238-3265）：在事务前批量查询 `SELECT file_id, thumb_key, thumb_size FROM athumbs WHERE file_id IN (...)`（按 900 个 ID 分块避免 SQLite 变量上限；或逐 id `prepare_cached` 收集），事务提交后调用 `t_thumb_store::remove_many(library_id, &items)`；
   - `AFile::delete_unseen_in_album`（L5282-5294）：在 DELETE 前用同一 `album_scan_predicate` 收集 `athumbs` 的 key/tier，提交后清理；注意事务内不要做文件 IO 太久；
   - 文件夹删除（`t_sqlite.rs:866/911/963` 所在函数）同样先收集再清理或统一走一个 helper；
   - `AThumb::delete`（L8320-8334）：增加 `t_thumb_store::remove(library_id, key, tier)`（用 `thumb_key` 与当前行 `thumb_size`；`fetch_thumb_key` 需要同时取 `thumb_size`，可改为 `fetch_thumb_identity` 返回 `(Option<String>, Option<i64>)`）；
   - 保持 `AFile::delete` 现有行为不变。
2. **库删除**
   - 随 S3 的 `remove_library_cache` 一起清理 `thumbstore/<library_id>`。
3. **测试**
   - 新增/扩展 Rust 测试：写入 shard → `batch_delete` → 断言 `t_thumb_store::get` 为 None；`delete_unseen_in_album` 场景同理；`AThumb::delete` 场景同理；`remove_library_cache` 场景断言目录消失。
4. **验收**：全 Rust 门禁绿；旧 495 用例保持；新增用例通过。

### P1（发布前应做）

#### S6 失败回退与统计语义（修 F6）

- `insert()` 的 `put` 失败：默认不再静默写回目录库；至少写 `lap_warn!` 并把 `stored_blob` 回退逻辑限制在"关键场景"（建议直接返回错误让调用方记录并保留旧缩略图缺失状态，避免目录库无声膨胀；若保留回退必须记日志并让 `migrate_thumbs_to_store` 下次回收）。
- `used_bytes` 计入 `-wal`/`-shm`（或明确报告口径）；`store_root` 回落时写日志并让清理/统计覆盖实际落盘根，或直接拒绝回退返回错误（与产品确认：自定义盘断开时是否仍可浏览/生成缩略图；无论选哪种，必须在 `lap.log` 可见）。
- 补对应单测：put 失败路径、used_bytes 含 wal。

#### S7 依赖安全（修 F7）

- 评估 `little_exif` 是否有新版本解除 `quick-xml = ^0.37` 约束（离线环境先查本地 registry/索引；有网时 `cargo update -p little_exif`）；若短期无版本：
  - 评估能否通过 `[patch.crates-io]` 将 `quick-xml` 统一到 0.42（需先验证 little_exif 的 `Reader/Writer` API 在 0.42 下的编译与测试；不要盲改）；
  - 若不能统一，在报告中明确 RUSTSEC-2026-0194 的可达路径（little_exif 的 PNG XMP `remove_exif_from_xmp`）与缓解（Lap 当前写元数据只对 JPEG/WebP 调用 `write_to_file`，PNG 路径仅当 `copy_metadata_to_output` 对 PNG 目标启用时触发；检查 `get_edit_output_format`/PNG 处理并用测试固定，或禁用 little_exif 的 PNG XMP 清洗分支/改用 kamadak-exif 路径）；
  - 保持 `dependency-watch.yml` 的 `KNOWN_ADVISORIES` 与报告一致，更新时同步注释。
- **验收**：`cargo audit --no-fetch` 要么 2 条消除，要么在报告中保留明确的可达性说明与缓解测试；`cargo tree -d` 集合仍与基线一致（若为 patch 引入了新重复版本，同步基线并记录）。

#### S8 CI/发布一致性（修 F8）

1. `pr-build.yml:51-54`、`release.yml:39-41`：改用 `corepack enable` + `packageManager`（与 `ci-tests.yml` 一致），删除 `version: 9`；本地用 Python/PowerShell 解析 YAML 校验语法。
2. `scripts/download_ffmpeg_sidecar.ps1`（以及 `.sh` 若对外有路径）：为固定 release 的两个文件增加 SHA-256 常量与校验（参考 `download_models.ps1`），并在 CI 中继续失败即阻断。
3. `fuzz-nightly.yml`：缓存 key 改为固定前缀（例如 `fuzz-corpus-${{ hashFiles('src-tauri/fuzz/targets/**', 'src-tauri/fuzz/Cargo.lock') }}` 或 `fuzz-corpus-v1`）+ restore-keys，避免每次 run_id 产生新缓存；确认 Linux 首跑（T20 以来未实跑）在可控成本内（3×300s + 依赖编译）。
4. `dependency-watch.yml`：保持离线静态校验；首次推送后在 GitHub 上手动 `workflow_dispatch` 跑一次并记录结果。
- **验收**：workflow 文件可被 YAML 解析；脚本校验失败用例本地可复现（临时改哈希应报错）；不在本轮强行在 CI 中跑重型新任务（除非已验证）。

#### S9 可观测性与测试补盲（修 F9、F11 测试部分）

1. 把后台维护/迁移/清理关键失败从 `eprintln!` 接入 `t_log`（至少 `lib.rs` 启动维护、缓存迁移 warning、库删除 cache 清理、thumbnail store 迁移、shard pragma/put 失败）；不要求一次性改完 155 处 `eprintln`，先覆盖这些后台无界面路径。
2. 补测试（与 S1–S5 合计建议新增 ≥8 个 Rust 用例，1 个 t_cache_storage 迁移用例组）：
   - shard 命中后 `needs_refresh=false`（F1）；
   - 二次扫描不会重新生成（可用 `AThumb::needs_refresh` + `get_or_create_thumb` 计数/缓存 mtime 验证，不需要起 Tauri 应用）；
   - `migrate_thumbs_to_store`（含成功迁移 + key 缺失/失败行保留不丢数据）；
   - `purge_thumbnail_cache`（shard 清零 + 目录行清空 + 之后 fetch 重新生成）；
   - VACUUM 阈值判定 + `vacuum_catalog` 后 freelist 归零（F2）；
   - `t_cache_storage` 迁移包含 thumbstore（F3）；
   - batch_delete/delete_unseen/AThumb::delete 清 shard（F4）。
3. 验收：`cargo test --lib -- --test-threads=1` 通过且总数上升、clippy 0、unwrap/cast 不升。

### P2（后续优化，不与 P0/P1 混做）

#### S10 旧碎片缓存迁移/清理策略（修 F10）

- 先定产品策略（二选一并在文档/设置里写清）：
  - **策略 A（推荐）**：新增一次性后台迁移：启动维护遍历 legacy `lap-thumbnail-cache/<library>/<album>/...` 中仍有 `athumbs` 引用且 shard 中不存在的缩略图，`put` 到 shard 后删除旧文件；未被引用的旧文件走现有 `clean_unused_cache`；迁移完成写入日志/进度。需要扩展 `thumb_key`/扩展名逻辑并小心 `CLEANUP_MIN_FILE_AGE`。
  - **策略 B**：明确 legacy 只读缓存保留并在设置→存储展示旧缓存占用 + “清理旧碎片缓存”按钮；不迁移，重建时可再生。
- 同步更新 `t_thumb_store.rs` 顶部模块注释（默认路径与自定义根两种情形）、`clean_unused_cache` 文档、`purge_thumbnail_cache` 说明。
- 验收：对应测试 + 旧文件删除不影响 shard 命中；文档一致性检查。

#### S11 结构拆分（修 F11 结构）

- 沿用已有 `t_sqlite/{album,person}.rs` 模式，优先把 `impl AFile`（L2110-7105，约 5,000 行）中内聚的职责拆成 `t_sqlite/file.rs`（或 scan/file ops 分文件），保持 `use super::*;` 与 `pub(super)` 暴露；`t_sqlite.rs` 目标降到 ~6,000–7,000 行（单文件 <10% 总量）。每拆一块跑全量 Rust 门禁，不改变行为。
- 验收：`cargo test --lib -- --test-threads=1` 仍 0 失败、clippy 0、unwrap/cast 基线不升；git diff 不混行为改动。
- **明确不做**：不把 UI 大改、不引入数据库 ORM、不重写 FTS/向量搜索、不做 macOS/Linux 打包、不改变 `athumbs` 对外 IPC 数据结构（除非 S1 需要语义说明）。

---

## 6. 本轮未采信/未验证事项

- 未采信项目内 `PROJECT_STATUS.md`、旧 `AUDIT_REPORT.md`、`AUDIT_REPORT_3.md`、`PERF_IMPROVEMENT_PLAN.md` 中的性能数字与“已修”结论；所有门禁与代码位置均本次重测/重读。历史实验脚本（`.verify/`）也未被当作证据引用。
- 未做真实大库导入基准（当前运行库为空），因此本报告不提供新的吞吐/延迟对比数字；S1 修复后需用真实/模拟库复测重扫耗时。
- GitHub Actions 远端未执行（`dependency-watch.yml`、`fuzz-nightly.yml`、`pr-build.yml`、`release.yml` 均只静态审阅）；如有网络/权限需要由维护者手动 dispatch 验证。
- 未对第三方向量/解码 C/C++ 依赖（LibRaw、libjpeg-turbo、libheif、libde265）做代码级审计，仅沿用“项目内置 submodule + 既有 FFI 畸形输入测试”的范围说明。

---

## 7. 附录：本轮复跑命令（2026-12-16）

```powershell
# Rust（dot-source 提供 VS/CMake/NASM/Ninja PATH 并切到 src-tauri）
. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1
cargo test --lib -- --test-threads=1
#   495 passed; 0 failed; 11 ignored; finished in 36.10s

cargo clippy --all-targets -- -D warnings
#   0 warnings

python ..\scripts\count_unwraps.py --check
#   ok: 166 <= 166

cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery > $env:TEMP\lap_pedantic.json
python ..\scripts\count_casts.py $env:TEMP\lap_pedantic.json
#   truncation 21 / sign_loss 33 / wrap 44 — 全部 = 基线；原始 warning 2,834 / 去重 1,401

cargo audit --no-fetch
#   N3 后：0 vulnerabilities；4 warnings (chrono, paste, proc-macro-error, glib 0.18.5)
#   （N3 前：2 vulnerabilities: RUSTSEC-2026-0194, RUSTSEC-2026-0195, quick-xml 0.37.5）

cargo tree -d --prefix none --format "{p}" --color never
#   去重后与 scripts/cargo_tree_duplicates.baseline.txt 集合一致（N3 后 329 条）
```

```powershell
# 前端（src-vite）
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck       # 0
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck:js    # javascript type errors: 0 (baseline 0)
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck:vue   # vue type errors: 0 (baseline 0)
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component  # 9 files / 34 tests passed
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:all        # 559 passed / 0 failed（61 files）
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:locales    # 2 passed
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:browser    # 1 passed
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run build           # 通过
& 'C:\Program Files\nodejs\corepack.cmd' pnpm audit --prod        # No known vulnerabilities
```

```python
# 运行期旁证（复制 default.db + -wal 到临时目录后以读写方式打开，避免漏掉 WAL）
import sqlite3
p = r"E:\lap-audit-vacuum.db"  # Copy-Item default.db* 后
con = sqlite3.connect(p)
cur = con.cursor()
print(cur.execute("PRAGMA page_count").fetchone(), cur.execute("PRAGMA page_size").fetchone())
print(cur.execute("PRAGMA freelist_count").fetchone(), cur.execute("PRAGMA auto_vacuum").fetchone())
print(cur.execute("SELECT COUNT(*) FROM afiles").fetchone(), cur.execute("SELECT COUNT(*) FROM athumbs").fetchone())
con.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchall()
con.execute("VACUUM"); con.commit()
# before: page_count=476191, page_size=4096, freelist_count=466818, auto_vacuum=0,
#         afiles=8660, athumbs=8654; 文件 1,950,478,336 B
# after : 37,593,088 B, page_count=9178, freelist_count=0
```

---

## 8. 本轮修复执行记录（2026-12-16，P0 + P1 + P2 已落地）

代码提交仅本地、未 push：

### 8.1 P0 `53a69725`

| 步骤 | 对应发现 | 落点 | 结果 |
|---|---|---|---|
| S1 | F1 | `t_thumb_store::{contains,get,put,remove}`、`t_sqlite::AThumb::cache_file_present` | shard 命中不再被判定为缺失；`insert` 的 shard 失败不再静默回写目录库 BLOB（同批完成 S6 主路径） |
| S2 | F2 | `lib.rs` 启动维护、`t_sqlite::{VACUUM_MIN_FREE_BYTES,catalog_freelist_bytes}` | 迁移后独立按 `freelist_count * page_size >= 128 MiB` 触发 VACUUM，失败进 `lap_warn/lap_info`，不再只依赖 `moved > 0` |
| S3 | F3 | `t_thumb_store::{close_pool_under_root,clear_library_under,safe_library_name}`、`t_cache_storage::{thumbstore_trees,library_trees,is_safe_migration_tree,change,remove_library_cache_from_roots}` | cache location 迁移/恢复/计数、remove_library_cache 全部覆盖 `thumbstore/<library>`；shard 读写统一走 `t_cache_storage::access()` 读锁，迁移前释放池连接 |
| S4 | F5 | `t_thumb_store::{open_shard,shard_disk_bytes,trim_shard}` | PRAGMA 顺序改为 `page_size → auto_vacuum → journal_mode → ...`；旧 shard 首次打开 VACUUM 转为 INCREMENTAL；容量判定计入 page_count+WAL/SHM |
| S5 | F4 | `t_sqlite::{AFile::batch_delete, AFile::delete_unseen_in_album, AFile::prune_missing_files, AFolder::{replace_moved_folder,replace_copied_folder,delete_folder}, AThumb::delete, update_moved_file_group_on}`、`t_thumb_store::remove_many` | 批量删除/清理未见/文件夹替换/RAW 配对删除均先收集 `(thumb_key, thumb_size)`，事务提交后按 shard 分组事务删除 |

新增 Rust 单测 9 个（`t_thumb_store` 5 个：pragma、旧 shard 转换、trim LRU、remove_many、used_bytes 含 WAL；`t_sqlite` 集成 3 个：shard 命中 + batch_delete 清理、内联 BLOB 迁移、freelist/VACUUM；`t_cache_storage` 1 个：thumbstore 迁移计数/复制/清理）。

### 8.2 P1 `aa5c6e80`

| 步骤 | 对应发现 | 落点 | 结果 |
|---|---|---|---|
| S6 | F6 | `t_thumb_store::{store_root,used_bytes}` | 自定义缓存根不可用不再静默回落（返回错误）；`used_bytes` 计入 `-wal/-shm`；新增 `used_bytes` 用例 |
| S7 | F7 | `t_image::{little_exif_write_destination_supported,copy_metadata_to_output}` + 新增单元测试 | little_exif 写元数据仅允许 JPEG/WebP 目标扩展名，PNG 等目标不会进入其 quick-xml 0.37 XMP 路径；`cargo audit` 仍会报告 quick-xml 公告（little_exif 依赖仍在 lock 中），后续需上游升级或替换（已在 N3 移除 little_exif，见 §9.6） |
| S8 | F8 | `.github/workflows/{pr-build,release,fuzz-nightly}.yml`、`scripts/download_ffmpeg_sidecar.ps1` | pr-build/release 改 corepack（与 pnpm 12.29.0 对齐）；fuzz corpus 改 restore + 内容哈希 save；ffmpeg 下载/复用均校验 SHA-256（x64 两条哈希来自现有已发布资源实测），arm64 未固定哈希时明确拒绝安装；YAML 本地解析通过、现有 x64 文件校验通过 |
| S9 | F9/F11 测试部分 | `lib.rs` 启动维护、`t_thumb_store` PRAGMA/put/remove 路径、`t_config.rs` 库缓存清理告警改入 `t_log` | 关键后台无界面失败路径进入 `lap.log` |

### 8.3 本轮门禁复跑（P0+P1 后）

```text
cargo test --lib -- --test-threads=1 → 505 passed / 0 failed / 11 ignored（30.01 s）；较上轮 +10
cargo clippy --all-targets -- -D warnings → 0
python scripts/count_unwraps.py --check → ok: 166 <= 166
python scripts/count_casts.py <pedantic.json> → trunc 21 / sign 33 / wrap 44（98，与基线一致）
GitHub Actions workflows YAML 解析 → 7 个文件全部通过
scripts/download_ffmpeg_sidecar.ps1 -Arch x64 → 现有两文件 SHA-256 校验通过（跳过下载）
前端未改 src-vite，上一轮全部门禁结果保持有效
```

### 8.4 P2（S10 策略 A + S11，与 P1 后同批提交）

| 步骤 | 对应发现 | 落点 | 结果 |
|---|---|---|---|
| S10 | F10 | `t_thumb_store::{migrate_legacy_fragments,LegacyFragmentMigration}`、`t_cache_storage::legacy_cache_roots`、`AFile::migrate_legacy_thumbnail_fragments`、`lib.rs` 启动维护 | 启动后台按当前配置根 + 默认 app cache 根扫描旧布局 `<root>/<library>/<i64 album>/<2字符>/<key>.<ext>`；存在的 `athumbs.thumb_key` 查得 tier 后写入 shard、删除旧碎片，并清理空目录；未引用碎片保留给 `clean_unused_cache`；迁移统计写入 `lap_info`，失败逐文件 `lap_warn`。新增旧碎片迁移用例（引用文件迁入并删除，孤儿文件保留）。 |
| S11 | F11 结构部分 | `src-tauri/src/t_sqlite/file.rs`（新）+ `t_sqlite.rs` 加 `mod file;` | 将 `impl AFile`（原 `t_sqlite.rs:2121-7241`，5,121 行）整体搬出到 `t_sqlite/file.rs`，只移动不改逻辑；23 个被同模块/兄弟模块调用的辅助方法改为 `pub(super)`。`t_sqlite.rs` 12,302 → 7,184 物理行（-41.6%），Rust 文件 66 → 67、物理总行 70,641 → 71,581（含本轮全部新增/测试）。 |

### 8.5 P2 后门禁复跑

```text
cargo test --lib -- --test-threads=1 → 506 passed / 0 failed / 11 ignored（29.54 s）
cargo clippy --all-targets -- -D warnings → 0
python scripts/count_unwraps.py --check → ok: 166 <= 166
python scripts/count_casts.py <pedantic.json> → trunc 21 / sign 33 / wrap 44（98，与基线一致）
```

### 8.6 备注

- 本机 `scripts/tests` 需要 bash（Windows 本机无 bash，未在本地运行；CI 的 ubuntu/macos job 会跑）。
- 本轮未改 `src-vite`，前端门禁沿用上轮结果；`cargo audit` 的 quick-xml 0.37.5 两条公告仍待 `little_exif` 上游升级/替换（S7 已阻断 Lap 当前写路径进入 PNG XMP 分支）。

---

## 9. 第八轮修复后状态与下一步修复计划（第九轮）

### 9.1 发现关闭状态

| 发现 | 状态 | 说明 / 残余 |
|---|---|---|
| F1 needs_refresh 不认识 thumbstore | ✅ 关闭 | S1（`contains` + `cache_file_present`），`53a69725`；待 N0 真实库复测 |
| F2 目录库空闲页不回收 | ✅ 关闭 | S2（freelist 阈值 + VACUUM + t_log），`53a69725`；待 N0 用备份库实测 |
| F3 缓存迁移/删库漏 thumbstore + 并发锁 | ✅ 关闭 | S3（迁移/恢复/计数/清理 + access 锁 + 关闭池），`53a69725`；残余见 N6 |
| F4 批量删除留 shard 行 | ✅ 关闭 | S5 + `remove_many`，`53a69725` |
| F5 shard auto_vacuum 顺序错误 | ✅ 关闭 | S4（pragma 顺序、旧 shard 转换、WAL/SHM 计入），`53a69725` |
| F6 静默回写/根漂移/WAL 统计 | 🟡 主路径修复 | `store_root` 不再回落、`insert` 失败返回错误、`used_bytes` 含 WAL；残余边界见 R2/N1 |
| F7 quick-xml 0.37.5 公告 | ✅ 关闭 | N3：移除 `little_exif`，改用 kamadak-exif + 项目内 JPEG/WebP EXIF 写入；`cargo audit` vulnerabilities=0；见 §9.6 |
| F8 CI/发布一致性 | 🟡 本地已改 | pnpm 统一 corepack、ffmpeg SHA-256、fuzz 缓存；远端首跑待验证，见 R3/N4 |
| F9 可观测性 | 🟡 关键路径已接入 | 启动维护/thumbstore/库缓存清理进 `t_log`；全仓其余 `eprintln` 未批量迁移 |
| F10 旧碎片缓存无迁移 | ✅ 关闭 | S10 策略 A（启动后台迁入 shard 后删除，孤儿保留），`7af798a8` |
| F11 结构与测试债 | 🟡 部分关闭 | `impl AFile` 搬出到 `t_sqlite/file.rs`（5,135 行），`t_sqlite.rs` 7,230 行；测试 522（M1–M3 补 10 个，M2.3 补 1 个）；进一步拆分见 §10.3 M4 |
| F12 其它低优先级 | 🟡 跟踪 | `glib 0.18.5`（Linux 目标）、`chrono/paste/proc-macro-error` unmaintained，仅记录 |

当前基线（M2.3 后，`2910aa95`）：Rust 67 文件 / 73,038 物理行；Rust 单测 **522 passed / 0 failed / 11 ignored**；clippy 0；生产 unwrap 166；危险 cast 98（21/33/44）；`cargo audit --no-fetch` 0 vulnerabilities / 4 warnings；重复 crate 329 与基线一致；前端门禁沿用上轮（三套 typecheck 0、组件 9 文件/34 用例、`test:all` 559、`test:locales` 2、`test:browser` 1、build 通过、`pnpm audit` 0）。

### 9.2 本轮修复自身引入/暴露的新问题与残余风险

- ~~**R1 🟠 依赖安全根因未清**：`little_exif 0.6.23 → quick-xml 0.37.5`，`cargo audit --no-fetch` 仍报 RUSTSEC-2026-0194/0195。S7 只限制了 Lap 调用 little_exif 写元数据的目标扩展名（JPEG/WebP），并未移除依赖。需要升级/替换 little_exif，或改为直接写 JPEG/WebP 元数据（`quick-xml 0.42.0` 已在 Cargo.toml）。升级前不要删除 `dependency-watch.yml` 的 `KNOWN_ADVISORIES`。~~ **✅ 已解决（N3，见 §9.6）**：移除 little_exif 依赖，改由 kamadak-exif + 项目内 JPEG/WebP EXIF 写入完成元数据复制；`cargo audit` vulnerabilities=0，`KNOWN_ADVISORIES` 已清空。
- **R2 🟠 S10/S6 边界**：
  1. 自定义缓存根不可用时，`t_cache_storage::root()` 返回 Err；`lib.rs` 仍会调用 `migrate_legacy_thumbnail_fragments()`，`legacy_cache_roots()` 会退到默认 app cache 根继续扫描，但每个命中 key 的 `t_thumb_store::put` 都因 `store_root` 返回 Err 而失败并逐文件 `lap_warn` → 可能产生日志风暴与无谓 IO。应在启动维护开始前先检查 `root()` 可用性，不可用则只记一条警告并跳过遗留迁移（以及依赖写入的维护）。
  2. `migrate_legacy_thumbnail_fragments` 在启动维护线程持 `FILE_REFRESH_LIBRARY_LOCK` 独占执行，逐文件 `SELECT thumb_size ... LIMIT 1` + `put()`；大型旧库（十万级碎片）可能长时间占用库锁并延迟扫描/导入。需要按真实旧库规模测量；若超过可接受时长，改为分批/可中断并在每批释放锁，或先建 `HashMap<key,tier>` 批量查询减少逐文件点查。
  3. `t_sqlite.rs:3123-3124` 注释仍写“inline-BLOB fallback”，但我们已在 S6 移除该回退；文档需同步，避免后续维护者恢复旧行为。
  4. `migrate_legacy_fragments` 的读文件/删旧文件不在 `CACHE_IO` 读锁内（只有 `put` 内部持锁）；若此时用户触发缓存位置迁移，个别旧文件可能被移动后本轮未迁入 shard（下次启动会继续处理，属缓存 miss 非数据丢失），需要加锁或在文档中明确可重入即可。
- **R3 🟠 CI/发布未在远端实跑**：`dependency-watch.yml`（已知/未知公告分栏）、`pr-build.yml`/`release.yml`（corepack pnpm 12）、`fuzz-nightly.yml`（restore/save 内容哈希缓存）都只做了本地静态/YAML 校验；`scripts/tests` 需 bash，本机 Windows 未运行。arm64 ffmpeg 尚未发布/无固定 SHA-256，脚本会明确拒绝未验证下载（当前 release 只构建 x64）。
- **R4 🟡 shard 损坏无自愈**：`open_shard` 若遇到损坏/不可读的 shard 文件，`with_shard` 返回 None → `get` 变成 miss（可重生成），但 `put` 返回 Err，`insert` 报错，导致该 key 对应缩略图持续生成失败，直到人工删除 shard 文件。可考虑 `open_shard` 在准备/读写错误时先隔离或删除损坏文件、重建一次并记录 `lap_warn`。
- **R5 🟡 前端/真实库性能尚未复测**：S1 修复后需要以真实或模拟库验证二次扫描不再重生成（当前只有单测逻辑覆盖 + 旧 `scan-timing.log` 现象证据）；S2 需要拿一份备份的 1.95 GB 空库验证 VACUUM 后体积下降；S3 需要在真实目录上验证切换位置后 shard 文件与新计数一致。
- **R6 🟡 结构继续收敛**：`t_sqlite/file.rs` 5,124 行（`impl AFile` 仍是一个大文件），`t_utils.rs` 6,541、`t_cmds.rs` 6,262；`t_thumb_store` 已 8 个测试 + 集成测试，但 `migrate_legacy_fragments` 的大目录/异常路径、损坏 shard 恢复、`change()` 中途取消/回滚包含 thumbstore 仍缺用例。
- **R7 🟡 测试残留**：`t_thumb_store::clear` 删除 shard 文件后保留 `<library>` 空目录；测试反复运行会在 debug 缓存根留下空目录，可在 `clear`/`clear_library_under` 末尾 `remove_dir` 空目录（或仅测试清理）。

### 9.3 下一步修复与优化详细步骤（按顺序）

#### N0 真实环境/备份库验证（先做，不改代码也可执行）

1. **目录库 VACUUM 验证**：备份 `%LOCALAPPDATA%\com.julyx10.lap\libraries\default.db`（当前 1.95 GB / freelist 474,702）→ 启动新构建或临时脚本触发 `migrate_thumbs_to_store` + `migrate_legacy_thumbnail_fragments` + freelist 判定 → 记录 `page_count`、`freelist_count`、文件大小与 `lap.log`。验收：VACUUM 后 `freelist_count` 归零、文件体积显著下降且原有表/索引可查询。
2. **二次扫描不重生成验证**：在临时目录放 ≥10 张测试图片（含 jpg/raw/webp 各 1）→ 首次扫描 → 记录第一批 `tasks_scheduled`、shard mtime/大小 → 第二次扫描同目录 → 断言 `scan-timing.log` 第二行 `tasks_scheduled=0`、shard 无新增写入、无重复生成日志（`lap.log`）。
3. **缓存位置迁移验证**：临时目录构造 `thumbstore/default/thumb-00.db` + 旧碎片 → 调 `change` → 确认新根 shard 存在、旧根清理、`migration_file_count` 包含 shard、迁移中取消可回滚。
4. **删除链验证**：批量删除/清理未见文件/删除库后，检查对应 `thumb_key` 不在 shard、库目录下 `thumbstore/<id>` 已删除。
5. 验收：把以上实测数字与日志摘录补进本报告（或维护者确认记录）。

#### N1 收紧 S10/S6 边界（R2/R7）

1. `lib.rs` 启动维护：先执行 `t_cache_storage::root()` 检查；若 Err，写一条 `lap_warn` 并跳过依赖 thumbstore 的迁移（内联 BLOB 迁移可继续，但 `put` 仍会失败，建议一并跳过并下轮重试）；不要逐文件刷日志。
2. `t_sqlite.rs`（`AFile::migrate_legacy_thumbnail_fragments` / `t_thumb_store::migrate_legacy_fragments`）：
   - 先探测是否存在旧布局目录，没有则直接返回；构造 `SELECT DISTINCT thumb_key, thumb_size` 的 `HashMap` 或分块查询，避免逐文件点查；
   - 大目录迁移增加进度日志（每 N 个文件 `lap_info`），并评估是否需要分批释放 `FILE_REFRESH_LIBRARY_LOCK`（按 N0 测量结果决定，不做投机改动）；
   - 处理源文件读/删与 `CACHE_IO` 迁移的竞态：至少在单个文件 read→put→remove 期间持 `access()` 读锁，或明确“下轮启动重试”可接受，并在函数注释写明；
   - 修正 `t_sqlite.rs:3123-3124` 过期注释（去“inline-BLOB fallback”表述）。
3. `t_thumb_store::clear` / `clear_library_under` 成功后尝试 `remove_dir` 空 library 目录，减少测试/运行残留（若目录被并发写入自动保留）。
4. 测试：新增“无旧目录时快速返回”、“`root()` 不可用时启动维护跳过且只日志一次”（可通过可注入 root/函数单测）、大目录迁移计数与孤儿保留用例。
5. 验收：`cargo test --lib -- --test-threads=1` 全绿且新增用例通过；clippy 0；unwrap/cast 不升。

#### N2 shard 损坏自愈（R4）

1. `t_thumb_store::open_shard`/`with_shard`：对 `Connection::open` 成功但 `pragma`/`CREATE TABLE`/查询返回 `SQLITE_CORRUPT`/`SQLITE_NOTADB` 的情况，删除该 shard 的 `.db/.db-wal/.db-shm`（先关闭连接）并重建一次；仍失败才返回错误。`lap_warn` 记录路径。
2. 测试：向 `thumb-NN.db` 写入随机字节后调用 `put/get`，断言能重建并往返成功；重复 2 次稳定。
3. 验收：clippy 0、新用例通过、`count_casts`/`unwrap` 基线不变。

#### N3 依赖安全清零（R1）✅ 已完成（见 §9.6）

1. 查询/升级 `little_exif` 到解除 `quick-xml < 0.38` 约束的版本（有网时 `cargo update -p little_exif`，检查 `Cargo.lock` 中 0.37.5 是否消失）；若上游未发布，评估：
   - 将 little_exif 的 XMP 部分替换为项目内 `quick-xml 0.42.0` 实现（或改用仅读 EXIF 的路径 + 现有 kamadak fallback）——只改 JPEG/WebP 元数据复制，补 JPEG/WebP 往返测试；
   - 或保持 S7 扩展名限制并把 `KNOWN_ADVISORIES` 注释与报告同步，明确风险接受期限。
2. `dependency-watch.yml` 同步：修复后移除对应 `KNOWN_ADVISORIES` 项；更新 `scripts/cargo_tree_duplicates.baseline.txt`（如依赖树变化）。
3. 验收：`cargo audit --no-fetch` 的 vulnerabilities 为 0；`cargo tree -d` 与基线一致；Rust 测试/前端门禁不退化；元数据复制相关测试通过（含新加的 JPEG/WebP 输出用例）。

#### N4 CI/发布链路实跑（R3）

1. 由维护者在可推送环境依次 `workflow_dispatch`：`dependency-watch.yml`、`fuzz-nightly.yml`、`pr-build.yml`；发布前用 `release.yml` 跑一次 draft/预演（确认 corepack 安装 pnpm 12.29.0 + `pnpm install --frozen-lockfile` + ffmpeg SHA-256 校验 + MSI/绿色包构建）。
2. 记录首跑结果到报告；若 `fuzz-nightly` 首次编译耗时长/缓存恢复失败，调整 timeout/缓存步骤；arm64 ffmpeg 发布后补两条 `$Hashes` 并重新验证脚本。
3. 验收：各 workflow 绿色或问题有记录并修复；`scripts/tests` 在 ubuntu/macos CI 通过。

#### N5 结构拆分第二段（可选，低风险机械移动）

1. 继续沿用 S11 方式，把 `src-tauri/src/t_sqlite/file.rs`（5,124 行）按职责拆为 `file/meta.rs`、`file/move.rs`、`file/search.rs` 等，父模块保留 `pub(crate)`/`pub(super)` 可见性；随后再评估 `t_utils.rs`、`t_cmds.rs`。
2. 约束：只移动不改逻辑，每拆一个文件跑全量 Rust 门禁；不同时做行为修改。
3. 验收：每步 `cargo test --lib` 506+ 全绿、clippy 0、unwrap/cast 基线不变；报告更新行数。

#### N6 缓存迁移补强与测试（R5/R6）

1. 在 `t_cache_storage` 测试补充：包含 thumbstore 的迁移取消/回滚、目标已含 thumbstore 的拒绝、journal 恢复接受 `thumbstore/<safe-id>` 的用例；在 `change` 迁移前对每个 shard 确认无池句柄并复制 `.db/.db-wal/.db-shm`（当前 `walk_files` 已覆盖 sidecar，补测试锁住）。
2. 如需跨进程安全：迁移前 `drop_pool_under_root` 之外加 SQLite 文件锁/单实例约束说明；否则在文档中注明“单实例运行”前提。
3. 验收：新增测试通过；不改变现有迁移 API/UI 行为。

### 9.4 明确不做

- 不新增功能、不改 UI 布局/交互；不引入 AB 开关或双写路径。
- 不做 macOS/Linux 打包、不签名、不推送远端（除非维护者明确指示）。
- 不在没有 N0 实测数据的情况下宣称导入吞吐/迁移耗时提升；不重写 FTS/搜索/向量检索；不重写 `athumbs` IPC 结构。
- ~~N3 未完成前不删除 `dependency-watch.yml` 的已知公告记录。~~ N3 已完成：`KNOWN_ADVISORIES` 已清空，后续任何新公告都会被依赖巡检报告。

### 9.5 第九轮执行记录（2026-12-16）

| 步骤 | 状态 | 本轮完成内容 |
|---|---|---|
| N0 | ✅ 部分完成（可本地验证项已做） | ① 备份目录库 VACUUM 实测：1.95 GB → 35.8 MiB（37,593,088 B），`page_count` 476,191 → 9,178，`freelist_count` 466,818 → 0，行数 8,660/8,654 不变；② shard 命中/二次扫描不重生成由新增单测（`needs_refresh=false` + `batch_delete` 清理）锁定；③ 缓存位置迁移/取消回滚由 `t_cache_storage` 新增测试锁定；④ 删除链由 `batch_delete` 与 `delete_unseen_in_album` 测试锁定。**未做**：真实 UI 启动下的 shard 增长/二次扫描日志实测（本机缓存目录无 shard 且不宜扰动真实库），以及真实 15 万张库吞吐复测。 |
| N1 | ✅ 完成 | ① `lib.rs` 启动维护先检查 `t_cache_storage::root()`，不可用只记一条 `lap_warn` 并跳过两项缩略图迁移（VACUUM 检查仍执行）；② `migrate_legacy_thumbnail_fragments` 改为一次性批量装载 `thumb_key → tier`（`HashMap`），消除逐文件点查；③ 迁移进度每 2,000 个文件写 `lap_info`；④ 单文件 read→put→remove 期间持 `access()` 读锁（`put_inner` 无递归读锁），与缓存位置迁移互斥；⑤ 修正 `t_sqlite.rs` 过期“inline-BLOB fallback”注释；⑥ `t_thumb_store::clear` 删除空 library 目录（`clear_library_under` 原已删除）。 |
| N2 | ✅ 完成 | `t_thumb_store` 新增 `with_shard_result`/`error_is_corruption`/`message_indicates_corruption`/`rebuild_corrupt_shard`：打开失败或查询返回 `DatabaseCorrupt`/`NotADatabase`/“malformed/corrupt/not a database”时，清空该 shard 的 `.db/-wal/-shm` 并重建重试一次并写 `lap_warn`；`put/get/contains/remove/remove_many` 均接入。新增用例：向 shard 写入假数据后 `put/get/contains` 成功。 |
| N3 | ✅ 完成（第十轮，见 §9.6） | 上游 `little_exif` 仍为 0.6.23 且未解除 `quick-xml ^0.37.5`；因此直接移除该依赖，改用 kamadak-exif（读取/编码 EXIF）与项目内 JPEG APP1 / WebP EXIF chunk 写入；新增 JPEG/WebP 往返与捕获参数回退测试；`cargo audit --no-fetch` vulnerabilities=0；同步清空 `KNOWN_ADVISORIES`、更新重复依赖基线与第三方声明。 |
| N4 | ⛔ 阻塞（需可推送/有权限环境） | 本地已做 YAML 解析与 ffmpeg 脚本现有文件哈希校验；无法代替远端 `workflow_dispatch`（`dependency-watch`、`fuzz-nightly`、`pr-build`、`release` 首跑）与 `scripts/tests`（需 bash）。待维护者推送后执行并回填结果。 |
| N5 | ⏭ 延后（可选） | 本轮未继续拆分 `t_sqlite/file.rs`（5,124 行）等；留作独立机械重构批次。 |
| N6 | ✅ 完成（测试部分） | `t_cache_storage` 新增：`destination_with_thumbstore_counts_as_content`、`cancelling_sharded_thumbstore_migration_rolls_back_both_trees`；`t_sqlite` 集成新增 `delete_unseen_in_album_removes_shard_rows`；S3 已有 thumbstore 迁移计数/复制/清理用例。文档侧明确“单实例运行/迁移前关闭池连接”前提（见上述 N1 锁）。

本轮 N1/N2/N6 后门禁（`cargo test --lib -- --test-threads=1`）：**510 passed / 0 failed / 11 ignored**；`cargo clippy --all-targets -- -D warnings` 0；`count_unwraps.py --check` 166 ≤ 166；`count_casts.py` 已复核 **21/33/44（危险 cast 98）**，与 `CAST_BASELINE.txt` 一致。前端未改源码。

### 9.6 第十轮执行记录：解除 little_exif 依赖阻塞（N3/R1/F7，2026-12-16）

| 项 | 结果 |
|---|---|
| 依赖树 | `src-tauri/Cargo.toml` 移除 `little_exif = "0.6.23"`；`Cargo.lock` 同步移除 little_exif 及其独有传递依赖（`quick-xml 0.37.5`、brotli 8.0.4 等），仅保留直接依赖 `quick-xml 0.42.0`。`cargo audit --no-fetch`：**0 vulnerabilities**，剩余 4 条 warning 不变（chrono、paste、proc-macro-error、glib 0.18.5，均非公告漏洞）。 |
| EXIF 读取（捕获参数回退） | `t_image::read_capture_settings_fallback` 替代 `read_capture_settings_with_little_exif`：扫描 JPEG APP1 中的 Exif/TIFF 数据块（支持 II/MM 字节序、递归 ExifIFD 指针 0x8769、循环/越界保护），按原格式提取 0x829a ExposureTime、0x829d FNumber、0x920a FocalLength、0x8827/0x8833 ISO；`t_sqlite/file.rs` 调用点与注释同步更新。 |
| EXIF 写入（编辑输出） | `copy_metadata_to_output` 统一走 `encode_editable_exif`：kamadak-exif `read_from_container` 读取（JPEG/WebP/PNG/HEIF/TIFF/RAW，失败再尝试 `read_raw`），沿用三遍裁剪逻辑（全部字段 → 去 MakerNote/UserComment → 仅关键摄影/GPS 标签），编码为 TIFF EXIF；`write_output_metadata` 按目标文件头分派：JPEG 写 APP1（`strip_jpeg_exif_segments` 先移除旧 Exif APP1，避免重复段），WebP 写 `EXIF` chunk（简单格式自动补 `VP8X` 并置 EXIF flag，保留 alpha 与既有 flags，更新 RIFF 大小，移除旧 EXIF chunk）。移除了 `little_exif_write_destination_supported`、`sanitize_edit_output_metadata` 及 PNG 目标特判（编辑入口原本只对 JPEG/WebP 调用元数据复制，现按目标内容签名识别格式）。 |
| 测试 | 新增 `t_image::edit_metadata_tests::{fallback_capture_settings_read_malformed_tolerant_tiff, metadata_copy_round_trips_through_jpeg_and_webp}`：锁定捕获参数解析（含截断 TIFF 不 panic）、JPEG→JPEG 复制、重复复制替换而非叠加 APP1、JPEG→WebP 复制且像素可正常解码、WebP→JPEG 源读取、Orientation 不复制；移除旧的 `little_exif_destination_tests`。 |
| 同步项 | `.github/workflows/dependency-watch.yml`：`KNOWN_ADVISORIES` 由两条 quick-xml 公告改为 `[]`，注释与 issue 文案同步；`scripts/cargo_tree_duplicates.baseline.txt`：333 → 329（移除 brotli 8.0.4、little_exif 0.6.23、quick-xml 0.37.5/0.42.0 重复项，与 `cargo tree -d` 实测一致）；`THIRD_PARTY_NOTICES.txt`：移除 little_exif 直接依赖条目并更新 quick-xml 版本。 |
| 门禁 | `cargo test --lib -- --test-threads=1`：**511 passed / 0 failed / 11 ignored**；`cargo clippy --all-targets -- -D warnings`：0；`count_unwraps.py --check`：166 ≤ 166；`count_casts.py`：**21/33/44（危险 cast 98）** 与基线一致；`cargo audit --no-fetch`：0 vulnerabilities；前端未改源码，沿用上轮门禁。 |

---

## 10. 第十轮后状态与下一步修复计划（第十一轮，2026-12-16）

### 10.1 当前状态总表（截至 HEAD `2910aa95`）

| 项 | 状态 | 当前说明 / 残余 |
|---|---|---|
| F1 重扫重生成缩略图 | ✅ 关闭 | S1 `contains` + `cache_file_present`；N0 补 `needs_refresh=false`/批量删除回归单测 |
| F2 目录库空闲页不回收 | ✅ 关闭 | S2 freelist 阈值 + `vacuum_catalog` + `t_log`；N0 备份库手动实测 1.95 GB → 35.8 MiB、freelist 466,818 → 0；M2.3 隔离副本真实启动自动触发实测 `1,950,478,336 → 462,848 B`（补 WAL 二次 checkpoint 后，见 §10.6） |
| F3 缓存迁移/删库漏 thumbstore + 并发锁 | ✅ 关闭 | S3 迁移/恢复/计数/清理 + `access` 锁 + 关闭池；N6 补目标内容判定与取消回滚用例 |
| F4 批量删除留 shard 行 | ✅ 关闭 | S5 + `remove_many`；N6 补 `delete_unseen_in_album_removes_shard_rows` |
| F5 shard `auto_vacuum`/LRU | ✅ 关闭 | S4 pragma 顺序、旧 shard 转换、WAL/SHM 计入 |
| F6 静默回写/根漂移/WAL 统计 | ✅ 关闭（残余已收口） | `store_root` 不回落、`insert` 失败返回错误、`used_bytes` 含 WAL；N1 处理 root 不可用跳过、过期注释、批量查询、进度日志、单文件读锁 |
| F7 quick-xml 0.37.5 公告 | ✅ 关闭 | N3（`07e3be63`）移除 `little_exif`；kamadak-exif + 项目内 JPEG/WebP EXIF 写入；audit 0 vulnerabilities |
| F8 CI/发布一致性 | 🟡 本地已改 | pnpm corepack、ffmpeg SHA-256、fuzz 缓存、`KNOWN_ADVISORIES=[]`；远端 workflow 首跑仍待验证（M5） |
| F9 可观测性 | 🟡 目标路径已迁 | 启动维护/thumbstore/库缓存清理已进 `t_log`；M3 将 `lib.rs`/`t_config.rs`/`t_sqlite.rs`/`t_sqlite/file.rs`/`t_storage.rs`/`t_image.rs` 后台失败路径迁入 `lap_warn!`；CLI/bench/test 输出与 `t_utils.rs` 等其余 `eprintln!/println!` 保留 |
| F10 旧碎片缓存无迁移 | ✅ 关闭 | S10 策略 A + N1 加固（root 检查、批量 tier、进度日志、读锁、空目录清理）；孤儿保留给 `clean_unused_cache` |
| F11 结构与测试债 | 🟡 部分关闭 | 测试 522；最大文件 `t_sqlite.rs` 7,230、`t_utils.rs` 6,541、`t_cmds.rs` 6,263、`t_sqlite/file.rs` 5,135；第二段拆分延后（M4） |
| F12 其它低优先级 | 🟡 跟踪 | 审计剩余 4 条 warning：chrono（直接依赖）、paste（rav1e/tokenizers 传递）、proc-macro-error、glib 0.18.5（Linux 目标）；见 M6 |
| R2 S10/S6 边界 | ✅ 主要关闭 | N1 已完成；M2 补启动维护跳过/无旧目录/多 tier/读锁单测；M2.3 在隔离 profile 完成同目录扫描与缓存切换存储层复测；十万级旧碎片迁移耗时/持锁仍未实测 |
| R3 CI 远端未实跑 | ⛔ 阻塞 | 需可推送/有权限环境，见 M5 |
| R4 shard 损坏自愈 | ✅ 关闭 | N2 `with_shard_result`/重建 + 损坏恢复用例 |
| R5 真实性能/库复测 | 🟡 部分 | M2.3 已完成隔离副本库启动自动 VACUUM、12 图同目录多次扫描、缓存位置切换存储层；N8 按用户调整用 `D:\hegre-archives` 随机三组各 1000 张完成 release 吞吐/内存实测（§11.5，`tasks_scheduled=0` 全部通过）；十万级旧碎片迁移耗时/持锁与真实 UI 缓存切换仍未实测 |
| R6 结构收敛/测试 | 🟡 部分 | N6 补齐迁移取消/内容判定/删除链测试；搜索索引可用性测试隔离待 N7（§11）；拆分与更大覆盖见 M4/M1 |
| R7 空目录残留 | ✅ 关闭 | N1 `clear` 末尾 `remove_dir` |
| N4/N5 | ⛔/⏭ | N4 阻塞（M5）；N5 延后（M4，可选） |

当前门禁（M2.3 后，`2910aa95`）：Rust **522 passed / 0 failed / 11 ignored**；clippy 0；unwrap 166≤166；cast 21/33/44（98）；audit 0 vulnerabilities / 4 warnings；重复依赖 329 与基线一致；前端沿用上轮（typecheck 0×3、组件 9 文件/34 用例、`test:all` 559、`test:locales` 2、`test:browser` 1、build 通过、`pnpm audit --prod` 0）。

### 10.2 第十轮后新增/剩余风险（M1–M3 / M2.3 执行状态见 §10.5–§10.6）

- **Q1 ✅ 已解决（M1）**：`encode_editable_exif` 改为 `read_exif_for_edit`：容器解析失败 → `read_raw` → JPEG permissive `read_exif_permissive` 回退；仍有 `Exif\0\0` 标记但全部失败时写一次 `lap_warn`；不再对损坏源静默丢失元数据。
- **Q2 ✅ 已补齐（M1）**：新增/扩充 5 个测试覆盖大端 TIFF、多 Exif APP1 段/损坏首段、128KB 多候选扫描、ExifIFD 回环、permissive 损坏源、JPEG APP2 保留与 EXIF 去重、WebP VP8X+XMP+ICCP+旧 EXIF 替换、RGBA alpha flag、>64KB EXIF Pass 2/Pass 3 裁剪。
- **Q3 🟡 本地测试与 M2.3（1–3 项）已完成（M2）**：新增 `maintenance_tests` 2 个、`t_thumb_store` 3 个、`t_cache_storage` 1 个用例；M2.3 已在隔离 profile/副本完成自动 VACUUM、同目录多次扫描与缓存位置切换存储层复测（见 §10.6），期间修复两处真实缺陷；15 万张已按用户调整改为 `D:\hegre-archives` 随机三组各 1000 张完成吞吐/内存实测（§11.5），十万级旧碎片迁移耗时/持锁与真实 UI 切换仍未实测。
- **Q4 ✅ 目标范围已完成（M3）**：`lib.rs`（保留 bench 输出）、`t_config.rs`、`t_sqlite.rs`、`t_sqlite/file.rs`、`t_storage.rs`、`t_image.rs` 后台失败路径迁入 `lap_warn!`；`t_utils.rs` 等其余输出与 CLI/bench/test 打印保留。
- **Q5 🟠 F8/R3 CI 远端未验证**：`KNOWN_ADVISORIES=[]`、329 条重复基线在 ubuntu-latest 上是否与 Windows 生成结果一致、`fuzz-nightly`/`pr-build`/`release` 首跑、arm64 ffmpeg 哈希未固定，均需推送后验证（M5）。
- **Q6 🟡 结构/测试债**：`t_sqlite/file.rs` 5,135 行仍是单文件；`t_sqlite.rs` 7,230、`t_utils.rs` 6,541、`t_cmds.rs` 6,263；总行数 73,038；拆分仍延后（M4 可选）。
- **Q7 🟡 审计 warning 跟踪**：`chrono`（直接依赖 unmaintained）、`paste`（`rav1e`/`tokenizers` 传递，替换成本高）、`proc-macro-error`、`glib 0.18.5`（Linux 目标）；没有漏洞公告，但需在依赖巡检中跟踪，不要当作已修（M6）。

### 10.3 下一步修复与优化详细步骤（第十一轮）

> 约定同前：只改 `C:\Users\Admin\Desktop\lap-dev`；本地 commit、不 push；保持 clippy 0、unwrap 166、cast 98（21/33/44）；不引入 AB 开关/双写路径；不伪造未实测的性能结论。

#### M1 元数据读写回退与边界测试（先做，Q1/Q2）✅ 已完成（见 §10.5）

1. **`src-tauri/src/t_image.rs` — permissive 源读取**
   - `encode_editable_exif`：当 JPEG/WEBP/PNG 源 `read_from_container` 失败时，JPEG 再走现有 permissive 链（`read_exif_from_bytes_permissive` / `read_exif_raw_with_recovery`；可复用 `read_exif_permissive` 的 APP1 扫描思路），成功则进入同一三遍编码；仍失败但文件可读时区分“无 EXIF（保持 `Ok(None)`）”与“解析失败（写一次 `lap_warn`/错误通道）”，不要静默吞掉损坏源。
   - `read_jpeg_exif_tiff`：128 KB 兜底扫描改为遍历所有 `Exif\0\0` 候选（首个 TIFF 头非法时继续找下一个），避免首段损坏导致漏读；保持所有越界/循环保护。
2. **`edit_metadata_tests` 补强（不依赖真实设备）**
   - `fallback_capture_settings`：大端 TIFF（`MM\0*`）、多 Exif APP1 段（首段截断/非法、次段有效）、ExifIFD 指针回环、SHORT/LONG 两种 ISO 存储。
   - JPEG 输出写入：已有 APP0/APP2/XMP 段保留；重复调用不叠加 Exif APP1；源带 Orientation/ImageWidth 不复制；损坏 EXIF 源经 permissive 回退仍保留 Make/Model。
   - WebP 输出写入：RGBA（alpha flag 保留）简单 WebP 转 VP8X；已有 VP8X + XMP/ICCP chunk 的 WebP 只替换 EXIF 且其它 chunk 原样保留；已有 EXIF chunk 替换；带 `VP8X` 的输入不重复插入 VP8X；解码校验像素尺寸不变。
   - 大 EXIF：构造超过 64 KB 的 UserComment/MakerNote 字段，验证 Pass 2/Pass 3 裁剪后仍能读回 Make/Model/DateTimeOriginal/曝光/GPS 关键字段且 APP1 长度合法。
3. **验收**
   - `cargo test --lib -- --test-threads=1` 全绿且新增用例通过；
   - `cargo clippy --all-targets -- -D warnings` 0；`count_unwraps.py --check` 166≤166；`count_casts.py` 21/33/44。

#### M2 N1/N0 边界测试与真实环境复测（Q3/R2/R5）✅ 本地单测与 M2.3（1–3 项）已完成；第 4 项已按用户调整用 3 次各 1000 张随机抽样完成（§11.5）

1. **启动维护测试**：把 `lib.rs` 启动维护的“缓存根可用性判断 + 跳过两项缩略图迁移 + VACUUM 检查继续”抽成可单测的小函数/注入参数（不做运行时开关），新增用例：`root()` 返回 Err 时两项缩略图迁移均不调用、只写一条日志、VACUUM 检查仍执行；无旧碎片目录时 `migrate_legacy_fragments` 快速返回且无写入。
2. **旧碎片迁移**：补多 tier、多文件、重复旧文件/孤儿的批量映射与删除断言（可复用现有 `legacy_fragment_migration_moves_referenced_files_and_keeps_orphans` 测试夹具），确认 `attempted` 计数与文件删除一致；若引入逐文件读锁，补并发读锁测试（迁移与 `clear`/位置迁移不交叉破坏）。
3. **真实环境（维护者本地，使用副本/临时 profile，不动真实库）**：
   - 复制 `default.db` + `-wal` 到临时目录/临时库配置，记录启动维护自动判断 freelist 并触发 VACUUM 的日志与前后 `page_count/freelist_count`；
   - 临时目录放 ≥10 张测试图（jpg/raw/webp），同目录扫描两次，记录第一次/第二次 `tasks_scheduled` 与 shard 文件 mtime/大小，验收第二次 `tasks_scheduled=0`；
   - 真实缓存位置切换：构造含旧碎片 + `thumbstore` 的源根，切换后新根 shard 存在、旧根清理、旧碎片已迁入 shard 或按策略保留；
   - 若条件允许，在 15 万张库副本上记录一次导入/二次扫描耗时与内存（无实测数据不写提升结论）。
4. **验收**：新增测试通过；门禁不退化；第 3 项把实测数字/日志摘要补入本报告 §10.4。

#### M3 可观测性收尾（F9/Q4）✅ 目标后台路径已完成（见 §10.5）

1. 盘点 `lib.rs`、`t_sqlite/file.rs` 维护/删除函数、`t_thumb_store.rs`、`t_cache_storage.rs`、`t_image.rs` 元数据复制路径中的 `eprintln!`；仅将后台无界面失败路径迁入 `t_log::lap_warn!/lap_info!`，批量逐条告警要合并/限流，避免日志风暴。
2. 保留 CLI/测试/开发调试输出不动；不顺手改 UI 文案。
3. 验收：目标函数内无 `eprintln!`；全量 Rust 门禁绿；`t_log` 相关行为有至少一个单测/手动日志摘录。

#### M4 结构拆分第二段（N5/F11/Q6，可选、低风险机械移动）

1. 沿用 S11 方式拆分 `t_sqlite/file.rs`（5,130 行）为 `file/{meta,move,search,maintenance}.rs` 等，父模块保留 `pub(super)`/`pub(crate)`；每拆一个文件跑全量 Rust 门禁。
2. 随后评估 `t_utils.rs`（6,541）/`t_cmds.rs`（6,263）/`t_image.rs`（2,811）是否继续拆；只移动不改逻辑，不与 M1/M3 行为修改混做。
3. 验收：测试数不下降；clippy 0；unwrap/cast 不升；报告更新最大文件行数。

#### M5 CI/发布远端验证（N4/F8/R3，需推送/权限环境，阻塞）

1. 维护者推送后依次 `workflow_dispatch`：`dependency-watch.yml`（确认 `KNOWN_ADVISORIES=[]` 下 0 漏洞时正常结束、无已知/未知分栏异常）、`pr-build.yml`、`fuzz-nightly.yml`；发布前用 `release.yml` 做 draft/预演（corepack pnpm 12.29.0 + frozen lockfile + ffmpeg SHA-256 校验 + MSI/绿色包）。
2. 特别核对 ubuntu-latest 上 `cargo tree -d` 输出的重复集合与 `scripts/cargo_tree_duplicates.baseline.txt`（329 条，本机 Windows 生成）是否一致；若有 Linux 目标特有重复项，按 CI 实际输出更新基线并在报告中记录。
3. 在 CI（ubuntu/macos，有 bash）跑 `scripts/tests`；记录首跑结果，失败项修复后回填本报告。
4. 验收：各 workflow 绿色或问题有记录并修复；`dependency-watch` 在 audit 0 漏洞时不再报 drift。

#### M6 审计 warning 跟踪（Q7，可选）

1. 评估 `chrono`（直接依赖 unmaintained）是否有维护中的替代/升级路径；`paste`（`rav1e`/`tokenizers` 传递）、`proc-macro-error`、`glib 0.18.5` 记录为上游跟踪项，不为此引入大版本替换或新依赖。
2. 验收：不改变现有功能；决策记录到本报告；`cargo audit --no-fetch` 仍为 0 vulnerabilities。

### 10.4 本计划验收命令与优先级

- **优先级**：M1（上一轮替换后的正确性回退风险）→ M2（N1/N0 剩余测试与真实复测）→ M3（日志收尾）→ M4（可选结构拆分）→ M5（需推送，阻塞）→ M6（可选跟踪）。
- **每次改动后必跑**：
  - `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1; cargo test --lib -- --test-threads=1`（当前基线 **522 passed / 0 failed / 11 ignored**，只增不减）；
  - `cargo clippy --all-targets -- -D warnings`（0）；
  - `python ..\scripts\count_unwraps.py --check`（166 ≤ 166）；
  - `cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery > $env:TEMP\lap_pedantic.json` + `python ..\scripts\count_casts.py $env:TEMP\lap_pedantic.json`（21/33/44，危险 cast 98）；
  - `cargo audit --no-fetch`（vulnerabilities=0）；`cargo tree -d --prefix none --format "{p}" --color never`（与 329 条基线一致）；
  - 涉及前端时补跑 typecheck×3 / `test:component` / `test:all` / `test:locales` / `test:browser` / `build`。
- **明确不做**：不新增功能/改 UI；不做 AB 开关式双路径；不重写 FTS/搜索/向量检索/`athumbs` IPC；不把未实跑的 CI 或未实测的性能写成已完成；不在没有备份/临时 profile 的情况下改动用户真实目录库。

### 10.5 第十一轮执行记录（M1–M3，代码提交 `abd061a1`，2026-12-16；M2.3 复测见 §10.6）

| 项 | 状态 | 实际改动与验证 |
|---|---|---|
| M1 元数据回退与测试 | ✅ | `t_image.rs` 新增 `read_exif_for_edit`：容器解析失败 → `read_raw` → JPEG `read_exif_permissive` 回退，仍有 `Exif\0\0` 但全部失败时 `lap_warn!`；`find_tiff_after_exif` 遍历所有 `Exif\0\0` 候选，跳过非法 TIFF 头继续找下一段；三遍裁剪失败日志改 `lap_warn!`。`edit_metadata_tests` 由 2 个扩到 7 个（新增 5 个）：大端 TIFF/多 Exif APP1 段/损坏首段/128KB 多候选/ExifIFD 回环、损坏容器 permissive 源读取、JPEG APP2 保留与重复复制 EXIF 去重、WebP VP8X+XMP+ICCP+旧 EXIF 替换与 RGBA alpha/flag、>64KB EXIF Pass 2（MakerNote）与 Pass 3（ImageDescription）裁剪。 |
| M2 启动维护/迁移测试 | ✅ 本地 + M2.3 1–3 项 | `lib.rs` 抽出 `run_catalog_maintenance`（无 Tauri 状态）：root 不可用跳过两项缩略图迁移且只记录一条 Warn、仍执行 freelist 检查；迁移失败提前返回的既有顺序保持不变。`maintenance_tests` 2 个用例验证跳过/计数/VACUUM 阈值/错误顺序；`t_thumb_store` 新增无旧目录快速返回与多 tier/非旧扩展名测试；`t_cache_storage` 新增迁移等待 `CACHE_IO` 读锁测试。**M2.3 真实 profile/隔离副本复测已补做（§10.6）**：自动 VACUUM、12 图同目录多次扫描、缓存位置切换存储层完成，并修复两处真实缺陷；15 万张吞吐未执行。 |
| M3 日志收敛 | ✅ 目标范围 | 迁入 `t_log` 的后台失败路径：`lib.rs`（设置/数据库/资产域/媒体服务/关窗/运行错误；保留 `bench_eprintln` 终端输出）、`t_config.rs`（配置恢复/回退）、`t_sqlite.rs`（目录缩略图迁移、数据库损坏/预检）、`t_sqlite/file.rs`（XMP 导入/元数据更新警告）、`t_storage.rs`（checkpoint/旧库清理）、`t_image.rs`（尺寸解析 panic、turbo 解码回退、缩略图 panic、元数据解析/过大）。CLI/bench/test 打印与 `t_utils.rs` 等其余 `eprintln!/println!` 未动（不做全仓机械替换）。 |
| M4/M5/M6 | ⏭/⛔/📋 | M4 可选结构拆分延后；M5 需推送/权限环境，阻塞；M6 审计 warning 继续跟踪（仍 0 vulnerabilities / 4 warnings）。 |
| 门禁 | ✅ | `cargo test --lib -- --test-threads=1`：**521 passed / 0 failed / 11 ignored**（30.95–31.66 s 两次全量，M1–M3 提交时）；`cargo clippy --all-targets -- -D warnings` 0；`count_unwraps.py --check` 166 ≤ 166；`count_casts.py` 21/33/44（危险 cast 98）；`cargo audit --no-fetch` 0 vulnerabilities；前端未改源码，沿用上轮门禁。M2.3 后全量重跑 **522 passed / 0 failed / 11 ignored**，见 §10.6。 |

### 10.6 M2.3 真实环境复测记录（提交 `2910aa95`，2026-12-16）

环境：`lap-dev` debug 构建（`target\debug\Lap.exe`），隔离 `%LOCALAPPDATA%\com.julyx10.lap.debug`（测试前备份，结束后按 52 文件 / 13,452,429 B 校验恢复）；用户真实 `%LOCALAPPDATA%\com.julyx10.lap` 的 `default.db`（1,950,478,336 B，mtime 12-15 01:27:21）与 `app-config.json` 未改动；无残留 `Lap.exe` 进程。

#### ① 启动维护自动 VACUUM（真实目录库副本）

- 隔离副本由真实库 `default.db + -wal + -shm` 只读复制；启动前：`page_size=4096`、`page_count=476,191`、`freelist_count=474,702`、`user_version=30`，`afiles/athumbs/afolders/albums` 均为 0 行（与旧资料中 8,660 行不一致，以本次实测为准）。
- 首次（修复前）启动日志：`[12-16 15:18:17.381] INFO Catalog holds 1859.7 MB of free pages; running VACUUM` → `15:18:17.395 Catalog VACUUM finished`；逻辑 `page_count` 476,191→113、`freelist_count`→0，但主文件仍为 1,950,478,336 B。原因：WAL 模式下 `VACUUM` 把新库写入 WAL，原 `vacuum_catalog` 缺少之后的 `PRAGMA wal_checkpoint(TRUNCATE)`，空间未落回主文件。
- 修复：`src-tauri/src/t_sqlite/file.rs` 的 `vacuum_catalog` 在 `VACUUM` 后补第二次 `PRAGMA wal_checkpoint(TRUNCATE)`；`src-tauri/src/t_sqlite.rs` 测试补 `size_after < size_before` 断言。
- 重建 debug 可执行文件后重跑副本启动维护日志：`[12-16 16:07:44.638] INFO search index rebuild 0/0 rows` → `16:07:44.861 Catalog holds 1859.7 MB of free pages; running VACUUM` → `16:07:44.885 Catalog VACUUM finished`。结束后 `default.db` **1,950,478,336 → 462,848 B**；`page_size=4096`、`page_count=113`、`freelist_count=0`、`user_version=31`、`afiles=0`、`athumbs=0`、`PRAGMA quick_check=ok`（`default.db-wal` 0 B）。

#### ② 同目录 ≥10 张图多次扫描

- 素材：`E:\lap-m23\photos` 12 张（jpg 8、webp 2、png 2），隔离 debug profile 空库扫描。
- 第一次扫描（15:30:32）：`files=12 new=12 updated=0 renamed=0 walk_total=27050ms catalog_ms=27033 catalog_per_file=2252750us tasks_scheduled=12`；缩略图完成 12 行 `athumbs`，`thumb_key` 12/12 非空、`thumb_data` 0/12 非空、`thumb_error` 0；写入 9 个 shard 共 12 行，`thumb-*.db/-shm/-wal` 合计 1,560,248 B（debug 构建耗时仅作该环境实测记录，不作为生产性能结论）。
- 第二次扫描（15:31:04，缩略图已就绪但 embedding 尚未全部完成）：`files=0 new=0 updated=0 tasks_scheduled=4`。来源：`should_process_synced_file = !has_thumbnail || (file_type 为 1/3 且 !has_embedding)`，4 张图的异步 embedding 未完成。
- 第三次扫描（15:32:18，12 个 `afiles.embeds` 均已完成 2048 维后）：`tasks_scheduled=0`；`athumbs` 12 行与扫描前一致，shard 行数 12 未变，shard `.db` 文件 mtime/大小未改写，仅 `-shm/-wal` 被打开触碰。验收结论：**异步 embedding 完成后的再次扫描 `tasks_scheduled=0`**（如实记录第二次为 4 的原因，不将“第二次即 0”作为结论）。

#### ③ 真实缓存位置切换（存储层端到端）

- 在隔离临时目录构造源根：旧碎片 `default/1/ab/oldkey.jpg` + `thumbstore/default`（`shardkey` 写入 shard），调用真实 `t_cache_storage::change(Some(dest_parent), false, ...)`（未走 UI 对话框点击）。
- 首次验证失败：目标根已得到碎片与 shard，但源根 `thumbstore/default` 残留旧 shard 文件（`thumb-01.db/-wal/-shm`）导致根清理失败。定位：Windows 下 `change()` 使用 canonicalize 后的 `\\?\C:\...` 根路径，而 shard 连接池 key 为配置路径 `C:\...`，`drop_pool_under` 的 `starts_with` 不匹配，旧 shard 连接未关闭、删除被占用句柄阻断。
- 修复：`src-tauri/src/t_thumb_store.rs` 新增 `absolute_canonical`/`normalize_for_pool`/Windows `finalize_pool_path`（去掉 `\\?\` / `\\?\UNC\` 前缀并小写化），`drop_pool_under` 比较归一化路径；新增永久测试 `close_pool_under_root_releases_connections_for_canonical_paths`。
- 修复后重跑同端到端验证通过：`result.custom=true`；目标根旧碎片存在、源根旧碎片删除、源根 `thumbstore/default` 无残留文件、新根 `t_thumb_store::get("default","shardkey",512)==b"shardbytes"`；随后 `legacy_cache_roots()` + `migrate_legacy_fragments` 返回 `files_migrated=1`，旧碎片迁入新根 shard，新根旧碎片删除（临时端到端测试验证后移除，避免 `ROOT_CACHE` 全局状态污染全量套件）。

#### ④ 15 万张吞吐/内存

- 未执行：未有 15 万张规模库副本与可用测量时间，不写入提升/退化结论。
- 补充（第十二轮）：用户明确不补 15 万张测试，改为用 `D:\hegre-archives` 随机三组各 1000 张图片做三次 release 测试，已完成并记录于 §11.5。

#### 门禁与清理

- `cargo test --lib -- --test-threads=1`：**522 passed / 0 failed / 11 ignored**（30.67 s）；`cargo clippy --all-targets -- -D warnings` 0；`count_unwraps.py --check` 166 ≤ 166；`count_casts.py` 21/33/44（危险 cast 98）；`cargo audit --no-fetch` 0 vulnerabilities / 4 warnings；`cargo tree -d` 去重后 329 与基线集合一致（去除根包 `Lap v0.0.4` 自身）。前端未改源码。
- 复测期间观察到测试隔离依赖：若调试 profile 库升级到含 `afiles_fts` 的 v31，`text_search_matches_creator_copyright_and_software` 的内存 fixture 会因全局 `search_index_available()` 命中外部库而报 `no such table: afiles_fts`；恢复原始 profile（v28，无 FTS 表）后全量通过。该现象非本次改动引入，建议后续让该测试夹具与全局搜索索引缓存解耦（已纳入 §11 N7，R6 跟踪）。
- 环境清理：debug profile 已从备份完整恢复（关键库文件与 shard 原样；随后全量单测按既有行为将 debug profile 的 `app-config.json` 重写为默认配置，不影响真实 profile）；`E:\lap-m23\real-copy`（1.95 GB）临时副本已删除；`debug-profile-backup` 已清掉库与 shard 等关键文件，剩余空测试目录因 E 盘 I/O 极慢保留；`photos`、日志与证据文本保留供复核。

---

## 11. 第十二轮审计更新与下一步修复计划（2026-12-16）

### 11.1 当前状态（代码提交 `2910aa95`；报告文档提交 `845492b7`）

- **门禁基线**：`cargo test --lib -- --test-threads=1` **522 passed / 0 failed / 11 ignored**（30.67 s）；clippy 0；生产 unwrap 166≤166；危险 cast **21/33/44（98）**；`cargo audit --no-fetch` **0 vulnerabilities / 4 warnings**；重复依赖去重后 **329** 与 `scripts/cargo_tree_duplicates.baseline.txt` 一致（不含根包 `Lap v0.0.4`）；前端未改源码，沿用上轮门禁（typecheck 0×3、组件 9 文件/34 用例、`test:all` 559、`test:locales` 2、`test:browser` 1、build 通过、`pnpm audit --prod` 0）。
- **代码规模**：Rust 67 文件 / **73,038** 物理行；最大 `t_sqlite.rs` 7,230、`t_utils.rs` 6,541、`t_cmds.rs` 6,263、`t_sqlite/file.rs` 5,135。
- **M2.3 已完成（§10.6）**：隔离副本真实启动自动 VACUUM（`1,950,478,336 → 462,848 B`）、12 张图同目录多次扫描（embedding 完成后 `tasks_scheduled=0`）、缓存位置切换存储层端到端（旧碎片迁入 shard、旧根清理）。发现并修复两处缺陷：WAL 下 VACUUM 缺二次 checkpoint（`2910aa95`）、Windows canonical `\\?\` 根路径与 shard 连接池 key 不匹配导致旧 shard 未释放（`2910aa95`）；新增永久测试 `close_pool_under_root_releases_connections_for_canonical_paths`。
- **N8 吞吐/内存已按用户调整完成（§11.5）**：`D:\hegre-archives` 随机 3 组各 1000 张、release 构建、隔离 profile；3 次首次扫描 `walk_total` 15.529/12.354/12.851 s、`catalog_ms` 14.853/11.858/12.362 s、`tasks_scheduled=1000`；缩略图完成 30.55–35.11 s、embedding 完成 71.82–84.81 s；再次强制扫描均 `tasks_scheduled=0`、shard `.db` 未改写；峰值工作集 2.71/4.96/4.36 GiB。
- **M2.3/N8 剩余未完成项**：真实 UI 对话框点击缓存位置切换未测（存储层已测）；十万级旧碎片迁移耗时/持锁未测；新增启动双扫描/强杀后 shard 行数差异观察（Q13/N9）。

### 11.2 本轮新增/升级风险

- **Q8 🟠 测试依赖外部 profile 的 FTS 表状态（新发现，未修）**：`AFile::search_index_available()`（`src-tauri/src/t_sqlite/file.rs:3343`）按当前目录库查 `sqlite_master` 并缓存；`t_sqlite::album_filter_tests::text_search_matches_creator_copyright_and_software` 在内存 fixture 上直接调用 `build_search_query_parts`，若调试 profile 的 `default.db` 已迁移到含 `afiles_fts` 的 v31，均会走 FTS 分支并报 `no such table: afiles_fts`。这是测试与全局状态耦合，不是本轮代码回归，但会让门禁结果依赖本机 profile。
- **Q9 🟡 真实性能与手工路径仍有缺口**：15 万张已按用户指示取消并改为 3×1000 张随机抽样完成（§11.5）；十万级旧碎片迁移耗时与库锁占用、真实 UI 缓存切换（含取消/恢复/不可用根路径）尚无实测数据；不能用单测或 debug 构建的 12 图数据代替生产结论。
- **Q10 🟡 结构债未动**：`t_sqlite.rs` 7,230 / `t_sqlite/file.rs` 5,135 / `t_utils.rs` 6,541 / `t_cmds.rs` 6,263，M4 第二段拆分仍可选延后。
- **Q11 ⛔ CI/发布远端仍阻塞**：本地未 push；`dependency-watch.yml`、`pr-build.yml`、`fuzz-nightly.yml`、`release.yml` 及 Linux/macOS `scripts/tests` 仍未实跑（M5）。
- **Q12 📋 审计 warning 跟踪**：`chrono`（直接依赖 unmaintained）、`paste`、`proc-macro-error`、`glib 0.18.5`（Linux 目标），0 vulnerabilities 但需持续跟踪（M6）。
- **Q13 🟠 启动双扫描/重复调度与强杀后 shard 一致性（N8 新观察，未修）**：三次测试首次启动同一进程内均出现两次 `[scan]`（第二次 `files=0` 但 `tasks_scheduled=1000`，原因是首批缩略图尚未完成时 `should_process_synced_file` 再次为 1000 张图排任务，疑似重复调度）；另 run3 强杀首轮进程后 `athumbs.thumb_key=1000` 但 shard 行数合计 999（`synchronous=NORMAL` + WAL 下强杀可能丢最后未 checkpoint 提交，或与重复任务在途有关）。正常关闭路径与重复任务来源需按 N9 复核，当前不直接改代码。

### 11.3 下一步修复与优化详细步骤（第十二轮）

> 约定同前：只改 `C:\Users\Admin\Desktop\lap-dev`；本地 commit、不 push；保持 clippy 0、unwrap 166、cast 98（21/33/44）；不引入 AB 开关/双写路径；不伪造未实测的性能结论；真实库/配置只在有备份的隔离 profile 或副本上验证。

#### N7 搜索索引判定去全局化与测试隔离（先做，Q8/R6，低风险）

1. **抽出纯查询构建函数**：在 `src-tauri/src/t_sqlite_query.rs` 将当前 `build_search_query_parts` 主体（从 `params.search_file_name` 判断是否使用 FTS 起）改为 `pub(crate) fn build_search_query_parts_with_index(params: &QueryParams, search_index: bool)`；原 `build_search_query_parts(params)` 仅调用 `AFile::search_index_available()` 后委托给新函数。生产 SQL 与参数顺序保持不变，缓存逻辑仍留在 `search_index_available`。
2. **固定测试**：`src-tauri/src/t_sqlite.rs` 的 `album_filter_tests::text_search_matches_creator_copyright_and_software` 显式以 `search_index=false` 调用纯函数，验证 LIKE 回退与 creator/copyright/software 等字段匹配；补充纯函数断言：`search_index=true` 时条件包含 `afiles_fts WHERE afiles_fts MATCH ?` 且参数为带引号查询词，`false` 时不出现 FTS 条件。
3. **验收**：
   - 全量单测不依赖调试 profile 的 `user_version`/是否存在 `afiles_fts`（干净 profile 与迁移到 v31 的 profile 均通过）；
   - 不改变生产检索结果与 FTS/LIKE 切换语义；
   - 跑齐 §11.4 门禁，测试数只增不减。

#### N8 真实环境复测补完（Q9/R5；吞吐项已按用户调整完成，其余需样本/手工）

1. **吞吐/内存（原 15 万张项，用户明确取消，改为 `D:\hegre-archives` 随机三组各 1000 张）— ✅ 已完成（§11.5）**：release 构建 + 隔离 profile，三次测试均完成首次扫描、缩略图/embedding 完成、强制二次扫描 `tasks_scheduled=0` 与 shard 校验；实测数字见 §11.5。不再补 15 万张测试。
2. **旧碎片迁移耗时/持锁（未执行）**：在隔离临时源根构造大量被引用的旧碎片（建议至少 10k，条件允许 100k）+ 对应 `athumbs` 行，触发启动维护并记录 `migrate_legacy_thumbnail_fragments` 总耗时、进度日志条数、持 `FILE_REFRESH_LIBRARY_LOCK` 期间是否延迟扫描/导入。只有实测证明持锁不可接受时，才另立方案评估分批/可中断释放锁；本轮不预先改批量逻辑。
3. **真实 UI 缓存位置切换（未执行）**：在隔离 profile 启动应用，通过设置页 Storage 交互完成“含旧碎片 + thumbstore 源根”的切换与恢复，并覆盖取消迁移、自定义根不可用提示；核对新根 shard 可读、旧根清理、旧碎片迁入 shard/按策略保留，保留日志与截图。若补永久端到端回归测试，必须隔离进程或可重置 `ROOT_CACHE` 全局状态，避免污染全量套件。
4. **验收**：把实测数字/日志摘要与未执行原因写入报告（§11.5 已记录吞吐；其余未实测项保持“未测”，不得用 debug 12 图或单测数据外推）。

#### N9 启动双扫描/重复缩略图调度与强杀 shard 一致性复核（Q13，中优先级，先查不改）

1. **复现首次启动双 `[scan]`**：在隔离 profile 用同一专辑/文件夹配置启动 release 构建，记录 `[scan]` 次数、前端 `loadContent`/`sync_album_folder_mtimes` 调用路径与时间线；确认是挂载/配置加载并发重复触发，还是 `should_process_synced_file` 在缩略图未完成时对同一批文件再次排任务。
2. **评估去重**：检查缩略图任务队列是否已有按 key 去重；若没有，评估在入队前按 `thumb_key` 去重或同轮合并的可行性与风险（先方案/不改代码；避免引入双写或 AB 开关）。
3. **强杀一致性**：同一 profile 首轮完成后分别优雅关闭与强杀进程，对比 `athumbs` 与 shard 行/键一致性；若优雅关闭也出现差异，再评估 WAL `synchronous=NORMAL`/checkpoint 策略，不直接改 FULL 以免性能退化。
4. **验收**：用隔离 profile 复现并记录结论；如需修复另立提交并跑齐 §11.4 门禁，测试数只增不减。

#### M4 结构拆分第二段（N5/F11/Q10，可选、低风险机械移动）

1. 按 §10.3 M4 约定拆分大文件（例如 `t_sqlite/file.rs` 5,135 行按 `meta/move/search/maintenance` 等边界拆子模块，必要时再拆 `t_sqlite.rs`）；只做机械移动，`pub(super)`/`pub(crate)` 与测试位置保持等价，不与 N7 的行为改动混做。
2. 每拆一个模块立即跑 §11.4 全量 Rust 门禁；更新报告中的最大文件行数与总行数。
3. 验收：测试数不下降；clippy 0；unwrap/cast 不上升；报告行数准确。

#### M5 CI/发布远端验证（Q11/F8/R3/N4，阻塞，需推送/权限）

1. 维护者推送后依次 `workflow_dispatch`：`dependency-watch.yml`（确认 `KNOWN_ADVISORIES=[]` 下 0 漏洞正常结束、无已知/未知分栏异常）、`pr-build.yml`、`fuzz-nightly.yml`；发布前用 `release.yml` 做 draft/预演（corepack pnpm、frozen lockfile、ffmpeg SHA-256 校验、MSI/绿色包）。
2. 核对 ubuntu-latest 的 `cargo tree -d` 去重集合是否与 329 条基线一致；若有 Linux 目标特有重复项，按 CI 实际输出更新基线并记录。在 CI（ubuntu/macos）执行 `scripts/tests` 并回填结果。
3. 验收：各 workflow 绿色或问题有记录并修复；`dependency-watch` 在 audit 0 漏洞时无误报 drift。

#### M6 审计 warning 跟踪（Q12，可选）

1. 评估 `chrono` 是否有维护中的替代/升级路径；`paste`、`proc-macro-error`、`glib 0.18.5` 记为上游跟踪项，不为此引入大版本替换或新依赖。
2. 验收：决策记录到报告；不改现有功能；`cargo audit --no-fetch` 仍为 0 vulnerabilities。

### 11.4 优先级、验收命令与边界

- **优先级**：N7（立即可做，修复门禁对 profile 的隐性依赖）→ N9（启动双扫描/强杀一致性复核，先查不改）→ N8 剩余项（旧碎片迁移/真实 UI 切换，条件允许手工）→ M4（可选结构拆分）→ M5（阻塞，需推送/权限）→ M6（跟踪）。N8 的吞吐/内存项已按用户调整完成（§11.5）。
- **每次改动后必跑**：
  - `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1; cargo test --lib -- --test-threads=1`（当前基线 **522 passed / 0 failed / 11 ignored**，只增不减）；
  - `cargo clippy --all-targets -- -D warnings`（0）；
  - `python ..\scripts\count_unwraps.py --check`（166 ≤ 166）；
  - `cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery > $env:TEMP\lap_pedantic.json` + `python ..\scripts\count_casts.py $env:TEMP\lap_pedantic.json`（21/33/44，危险 cast 98）；
  - `cargo audit --no-fetch`（0 vulnerabilities / 4 warnings）；`cargo tree -d --prefix none --format "{p}" --color never` 去重后与 329 条基线一致；
  - 涉及前端时补跑 typecheck×3 / `test:component` / `test:all` / `test:locales` / `test:browser` / `build`。
- **明确不做**：不新增功能/改 UI（N8 的 UI 切换只是手工验收，不改 UI 代码）；不做 AB 开关式双路径；不重写 FTS/搜索/向量检索/`athumbs` IPC；不把未实跑的 CI 或未实测的性能写成已完成；不在没有备份/临时 profile 的情况下改动用户真实目录库；不再补 15 万张测试（用户已调整为 3×1000 张随机抽样，见 §11.5）。

### 11.5 N8 吞吐/内存实测记录（用户调整：`D:\hegre-archives` 随机三组各 1000 张，2026-12-16）

- **环境与方法**：
  - 构建与隔离：`src-tauri\target\release\Lap.exe`（release 优化构建；临时将 `tauri.conf.json` 的 identifier 改为 `com.julyx10.lap.m24test` 以隔离 profile，测试后恢复 `com.julyx10.lap` 并重建）；隔离 profile 为 `%LOCALAPPDATA%\com.julyx10.lap.m24test`（每轮重建，测试结束删除）；日志通过环境变量 `LOCALAPPDATA` 定向到临时目录；用户真实 `%LOCALAPPDATA%\com.julyx10.lap\libraries\default.db`（1,950,478,336 B，mtime 12-15 01:27:21）与 `app-config.json` 未改动。
  - 样本：递归扫描 `D:\hegre-archives` 按图片扩展名识别到 137,927 个文件；用 `random.Random(20261216)` 随机抽取 3 组各 1000 张，复制到临时目录（不修改源目录）；三组体积 1,049,837,663 / 1,051,715,627 / 1,069,466,152 B，复制耗时 2.551 / 5.812 / 6.499 s。
  - 流程：每轮从空库首次扫描，等待 `athumbs=1000`、`thumb_key=1000`、`thumb_data IS NULL=1000`、`error_code=0`、`afiles.embeds=1000`（长度 2048）全部满足；结束进程后触碰测试目录 mtime（不增删文件）触发再次扫描，记录 `tasks_scheduled` 与 shard `.db` 原始文件 mtime/大小变化。

| 指标 | run 1 | run 2 | run 3 |
| 首次扫描 `[scan]` `walk_total` | 15,529 ms | 12,354 ms | 12,851 ms |
| 首次扫描 `catalog_ms` / `catalog_per_file` | 14,853 ms / 14,853 us | 11,858 ms / 11,858 us | 12,362 ms / 12,362 us |
| 首次 `tasks_scheduled` / `new` | 1000 / 1000 | 1000 / 1000 | 1000 / 1000 |
| 同启动自动第二次 `[scan]`（`files=0`） | walk 4,629 ms / catalog 4,091 ms；tasks=1000 | walk 4,479 ms / catalog 4,045 ms；tasks=1000 | walk 6,241 ms / catalog 5,397 ms；tasks=1000 |
| 缩略图 1000 行完成（从启动） | 32.878 s | 30.549 s | 35.105 s |
| embedding 1000 行完成（从启动） | 73.686 s | 71.820 s | 84.806 s |
| 首轮进程峰值工作集 | 2,773.6 MiB（2.71 GiB） | 5,076.7 MiB（4.96 GiB） | 4,459.9 MiB（4.36 GiB） |
| 强制二次扫描 `tasks_scheduled` | **0** | **0** | **0** |
| 二次扫描 `walk_total` / `catalog_ms` | 2,569 ms / 2,456 ms | 5,270 ms / 5,054 ms | 4,085 ms / 3,921 ms |
| 二次扫描启动到 `[scan]` 日志 / 峰值工作集 | 3.944 s / 380.4 MiB | 7.282 s / 377.8 MiB | 5.749 s / 378.2 MiB |
| shard 文件数 / 行数（首轮后检查前） | 32 / 1000 | 32 / 1000 | 32 / 999（见观察） |
| shard `.db` 合计（SQLite 检查/checkpoint 后） | 32,235,520 B（30.74 MiB） | 32,358,400 B（30.86 MiB） | 31,752,192 B（30.28 MiB） |
| shard 原始文件合计（db+shm+wal，检查前） | 75,296,824 B | 75,436,496 B | 74,836,728 B |

- **结果**：
  - 三次首次扫描均得到 `afiles=1000`、`athumbs=1000`、`thumb_key` 1000/1000 非空、`thumb_data` 0/1000 非空、`thumb_error_nonzero=0`；shard 32 个全部生成，1000 张图分布在各 shard（每 shard 约 23–41 行）；检查/checkpoint 后 1000 行缩略图合计约 30.3–30.9 MiB（含每 shard 8192 B 头部开销，平均约 31 KiB/行）。
  - 三次强制二次扫描均为 `files=0 new=0 updated=0 renamed=0 tasks_scheduled=0`，`catalog files=1000`、`athumbs=1000`、`embeds=1000` 保持不变；三次 `second_changed_shard_db_raw=[]`（shard `.db` 原始 mtime/大小未被改写）。
  - 首次扫描目录遍历/目录库写入速率：`walk_total` 平均 13.578 s（64–81 files/s），`catalog_ms` 平均 13.024 s（约 67–84 files/s）；这些是 release 构建在临时副本盘上的单机实测，不外推 15 万张或生产环境。debug 构建 12 图数据（约 2.25 s/文件）仍仅作调试记录，不能与本次数值比较。
- **观察与限制（已登记 Q13/N9）**：
  - 三次首次启动都在同一进程内自动出现两次 `[scan]`：第二次 `files=0` 但 `tasks_scheduled=1000`（缩略图未完成时再次调度 1000 个任务），疑似重复调度；需 N9 复核前端触发/任务去重。
  - run3 首轮结束后 `athumbs.thumb_key=1000` 但 shard 行数合计 999；测试以强杀进程结束，可能因 WAL `synchronous=NORMAL` 丢失最后一条未 checkpoint 的 shard 写入（或重复任务在途），不能据此断言数据损坏；优雅关闭路径按 N9 复核。
  - 峰值工作集 2.71–4.96 GiB 波动较大（三组均含图片解码/缩略图/embedding，样本分辨率未控制），仅记录实测范围/中位数 4.36 GiB，不把单次数值当作稳定常量。
  - 本次只完成 N8 的吞吐/内存项；旧碎片迁移耗时/持锁、真实 UI 缓存位置切换仍未执行；未写提升百分比结论。
- **证据留存**：`%LOCALAPPDATA%\Temp\lap-m24\results_run{1,2,3}.json`、`samples.json`、`progress_run*.txt`、`logs\run*_scan{1,2}\com.julyx10.lap\{lap.log,scan-timing.log}` 与临时脚本 `run_trial.py`；隔离 profile 与临时扫描目录已删除，真实 profile 未改动。
- **补充（第十四轮最终构建真机更新）**：本小节三组 `3×1000` 数据仍为修复前 release 基线，未被替换或外推；最终正式 release 的安装后真机 UI `1×1000` 实测（扫描+缩略图约 17.93 s、扫描状态结束约 43.64 s）见 §13.5.3。

---

## 12. 第十三轮审计更新与下一步修复计划（2026-12-16）

### 12.1 当前状态总览（代码提交 `1e74a4cb`；本轮执行记录见 §12.5）

- **门禁基线（第十三轮后）**：`cargo test --lib -- --test-threads=1` **524 passed / 0 failed / 11 ignored**（新增 key 唯一性与迁移 32 两个测试）；clippy 0；unwrap 166≤166；危险 cast 21/33/44（98）；`cargo audit --no-fetch` 0 vulnerabilities / 4 warnings；重复依赖去重 329 = 基线；Rust 67 文件 / 73,141 行；前端沿用上轮门禁（未改源码）。
- **已闭环**：F1–F5/F10（缩略图切库）、F7/R1（移除 `little_exif` 消除 `quick-xml` 2 条高危）、M1–M3（元数据/边界测试/启动维护日志）、M2.3 真实环境 1–3 项（自动 VACUUM、同目录多次扫描、缓存切换存储层，并修复 WAL checkpoint 与 Windows 连接池路径两处缺陷）、N8 吞吐/内存项（按用户调整：`D:\hegre-archives` 随机三组各 1000 张、release、隔离 profile；见 §11.5）、N7/Q8、N9/Q13 与 Q14 缩略图 key 碰撞（第十三轮，见 §12.5）。
- **仍未闭环（非本轮代码可修/条件不允许）**：Q9/N8 剩余项（旧碎片迁移耗时/持锁、真实 UI 缓存切换未测）；Q10/M4 结构债（可选机械拆分）；Q11/M5 CI/发布远端阻塞；Q12/M6 4 条 audit warning 跟踪。
- **本轮已完成全部可由本地代码解决的已知缺陷修复与门禁验证**；细节、证据与剩余边界见 §12.5。

### 12.2 下一步任务优先级与状态

| 编号 | 优先级 | 当前状态 | 目标 |
| --- | --- | --- | --- |
| T1（N7/Q8） | **P0 先做** | ✅ 已修复（`1e74a4cb`） | 消除 `build_search_query_parts` 对全局 `search_index_available()` 的依赖，测试显式覆盖 FTS/LIKE 分支，门禁不再受本机 debug profile 版本影响 |
| T2（N9/Q13 + Q14） | **P1 紧随 T1** | ✅ 已修复并隔离验证（`1e74a4cb`） | 修复前台单文件夹同步未持久化 `afolders.modified_at` 导致启动后台二次扫描/重复调度 1000 个任务；修复 `build_thumb_key` 同 size+同秒 mtime 碰撞（v3 + `file_id`）并迁移清理旧库重复 key；强杀/优雅关闭行数差异由碰撞根因解释，隔离强杀场景 `4/4` 一致 |
| T3（N8 剩余/Q9） | P2 可选/需手工 | 未执行（非代码缺陷） | 旧碎片迁移耗时/持锁、真实 UI 缓存位置切换；本轮不改 UI、不补 15 万张测试 |
| T4（M4/Q10） | P3 可选 | 延后 | 继续机械拆分 `t_sqlite/file.rs`（5,135 行）/`t_sqlite.rs`（7,256 行）等，单独成步 |
| T5（M5/Q11） | 阻塞 | 需推送/权限 | 远端 `dependency-watch.yml`、`pr-build.yml`、`fuzz-nightly.yml`、`release.yml` 及 Linux/macOS `scripts/tests` 实跑 |
| T6（M6/Q12） | 跟踪 | 继续跟踪（0 vuln / 4 warnings） | `chrono`、`paste`、`proc-macro-error`、`glib 0.18.5` 的跟踪/替代评估 |

### 12.3 第十三轮详细修复步骤

> 约束：只改 `C:\Users\Admin\Desktop\lap-dev`；本地 commit 不 push；不新增功能/不改 UI；不做 AB 开关/双写；不重写 FTS/搜索/向量/`athumbs` IPC；真实库与真实配置不在无备份/非隔离条件下操作。

#### T1（P0，对应 N7/Q8）：搜索索引判定去全局化与测试隔离

1. **代码改动**：`src-tauri/src/t_sqlite_query.rs` 将 `build_search_query_parts` 主体（以 `params.search_file_name` 决定 FTS/LIKE 分支的部分）抽为 `pub(crate) fn build_search_query_parts_with_index(params: &QueryParams, search_index: bool)`；原 `build_search_query_parts(params)` 只负责 `let search_index = AFile::search_index_available();` 后委托新函数，生产 SQL 文本与绑定参数顺序保持完全不变；`search_index_available` 缓存逻辑不改。
2. **测试改动**：`src-tauri/src/t_sqlite.rs` 的 `album_filter_tests::text_search_matches_creator_copyright_and_software` 显式以 `search_index=false` 调用纯函数验证 LIKE 回退（creator/copyright/software 等）；新增纯函数断言：`search_index=true` 生成 `afiles_fts WHERE afiles_fts MATCH ?` 条件且查询词带引号，`false` 不含 FTS 条件。不新增依赖、不改公开命令签名。
3. **验收**：`cargo test --lib -- --test-threads=1` 全量通过（测试数 ≥ 522，不减少）；在 debug profile 的 `user_version=28` 与迁移到 v31（含 `afiles_fts`）两种状态下该测试均通过；跑齐 §11.4 门禁命令；完成后在报告追加第十三轮执行记录（§12.5），记录提交 hash。

#### T2（P1，对应 N9/Q13）：启动双扫描/重复任务与强杀 shard 一致性

1. **静态定位 + 隔离复现双 `[scan]`**：
   - 已知现象（§11.5）：release 首次启动同一进程内先出现 `[scan] files=1000 new=1000 ... tasks_scheduled=1000`，约 4.5–6.2 s 后再出现 `[scan] files=0 ... tasks_scheduled=1000`；两次均在同一次 `Content.vue` 运行期间，第二次发生在缩略图 1000 行尚未全部完成时。
   - 检查 `src-vite/src/components/Content.vue` 的 `loadContent`/`loadFolderContent`（约 L9391–L9485）触发路径：确认是否存在两次并发调用、`pendingFolderSyncs.has(syncKey)` 分支、`lastSyncedAlbumFolder` 重置或父组件 watcher 导致重复进入；必要时在隔离 profile 用临时日志（不提交源码日志）记录调用栈/时间线。
   - 检查后端 `t_utils.rs` 的 `should_process_synced_file` 与缩略图任务入队处（`t_cmds.rs` / `t_utils.rs`）是否在任务尚未完成时重复 `tasks_scheduled`；确认是否已有按 `thumb_key` 的 pending 去重。
2. **最小修复（先设计后改）**：若确认是前端重复触发，修调用方避免重复调用 `sync_album_folder_mtimes`；若确认是队列缺少在途去重，在入队处按待处理 `thumb_key` 去重/合并（不改变已完成缩略图判定、不引入双写/AB）。修复须带回归测试（前端若有对应测试则补；后端在 `t_utils`/`t_thumb_store` 补单测）并跑门禁；否则只记录根因与结论，不做防御性改动。
3. **强杀一致性复核**：隔离 profile 完成一次 1000 张首轮后分别（a）通过窗口正常关闭事件退出、（b）`taskkill /PID /T /F` 强杀，比较 `athumbs` 中 `thumb_key` 集合与各 shard `thumbs.key` 集合、行数；重复至少 3 次。若仅强杀丢失最后未 checkpoint 的 shard 写入，记录为已知边界（不改 `synchronous=NORMAL` 以免吞吐退化）；若优雅关闭也丢失，另立最小修复方案并先测吞吐影响。
4. **验收**：在 §12.5 记录复现次数、根因、是否修复与证据（隔离 profile/日志/JSON）；若改代码，`cargo test --lib` ≥ 522 passed、clippy 0、unwrap 166、cast 98 保持不变；不改变 N8 的 3×1000 吞吐结果基线。

#### T3（P2，对应 N8 剩余/Q9，条件允许/用户确认后执行）

1. **旧碎片迁移耗时/持锁**：在隔离临时源根构造被 `athumbs` 引用的旧碎片（建议 10k，条件允许 100k）+ `athumbs` 行，以 release 构建触发启动维护，记录 `migrate_legacy_thumbnail_fragments` 总耗时、进度日志条数、`FILE_REFRESH_LIBRARY_LOCK` 持锁期间扫描/导入延迟；只有实测不可接受时另立分批/可中断方案，不预先改批量逻辑。
2. **真实 UI 缓存位置切换**：隔离 profile 启动应用，在设置页 Storage 完成“旧碎片 + thumbstore 源根”的切换与恢复，覆盖取消迁移、目标根不可用提示；核对新根 shard 可读、旧根清理、旧碎片迁入 shard；记录日志/截图。若补永久端到端测试，必须隔离 `ROOT_CACHE` 全局状态/使用独立进程，避免污染全量单测。
3. **验收**：把数字/日志/未执行原因写入 §12.5；未测项保持“未测”，不用单测或 debug 12 图数据外推；不再补 15 万张测试（用户已明确）。

#### T4（P3，M4/Q10，可选）：结构拆分第二段

1. 按 §10.3 M4 与 §11.3 M4，把 `t_sqlite/file.rs`（5,135 行）按 `meta/move/search/maintenance` 等边界拆为子模块，必要时再拆 `t_sqlite.rs`（7,230 行）；只做机械移动，保持 `pub(super)`/`pub(crate)` 与测试等价，不与 T1/T2 的功能改动同提交。
2. 每完成一个模块跑一遍 §11.4 全量门禁并更新报告行数。
3. 验收：测试数不下降、clippy 0、unwrap 166、cast 98、总行数统计更新。

#### T5（阻塞，M5/Q11）：CI/发布远端验证

1. 维护者推送后依次 `workflow_dispatch`：`dependency-watch.yml`（确认 0 漏洞时正常结束、已知/未知分栏无误报）、`pr-build.yml`、`fuzz-nightly.yml`；发布前 `release.yml` draft 预演（corepack pnpm、frozen lockfile、ffmpeg SHA-256 校验、MSI/绿色包）。
2. 核对 ubuntu-latest `cargo tree -d` 去重集合与 329 条基线；在 ubuntu/macos 执行 `scripts/tests` 并回填结果；若 Linux 目标出现特有重复项，按实际输出更新基线并记录。
3. 验收：workflow 绿色或问题有记录并修复；依赖漂移无误报。

#### T6（跟踪，M6/Q12）：审计 warning

1. 评估 `chrono` 维护状态/升级替代路径；`paste`、`proc-macro-error`、`glib 0.18.5` 记录为上游跟踪；不引入大版本替换或新依赖。
2. 验收：决策写入 §12.5；`cargo audit --no-fetch` 保持 0 vulnerabilities / 4 warnings；功能不变。

### 12.4 验收命令与执行边界

- **每次代码改动后必跑**（当前基线 524 passed / 0 failed / 11 ignored）：
  - `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1; cargo test --lib -- --test-threads=1`（≥ 524，只增不减）；
  - `cargo clippy --all-targets -- -D warnings`（0）；
  - `python ..\scripts\count_unwraps.py --check`（166 ≤ 166）；
  - `cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery > $env:TEMP\lap_pedantic.json` + `python ..\scripts\count_casts.py $env:TEMP\lap_pedantic.json`（21/33/44，危险 cast 98）；
  - `cargo audit --no-fetch`（0 vulnerabilities / 4 warnings）；`cargo tree -d --prefix none --format "{p}" --color never` 去重后与 329 条基线一致；
  - 如触及前端：补跑 typecheck×3 / `test:component` / `test:all` / `test:locales` / `test:browser` / `build`。
- **执行边界**：每次只做一个可验证的小步并本地 commit（不 push）；不伪造未实测数据；不在无备份/隔离 profile 下碰真实 `default.db`、`app-config.json`；不使用 AB 开关；不修改测试计数基线向下；T1/T2 的结论与提交 hash 已回填到本节下方 `§12.5 第十三轮执行记录`。

### 12.5 第十三轮执行记录（代码提交 `1e74a4cb`，2026-12-16）

#### 12.5.1 修复项与根因

| 项 | 状态 | 根因与改动 | 验证与证据 |
| --- | --- | --- | --- |
| T1 N7/Q8 搜索索引判定去全局化 | ✅ 已修复 | `t_sqlite_query.rs` 新增纯函数 `build_search_query_parts_with_index(params, search_index)`；生产包装 `build_search_query_parts(params)` 仍委托 `Self::search_index_available()`，SQL 文本与绑定参数顺序不变；`t_sqlite.rs::album_filter_tests::text_search_matches_creator_copyright_and_software` 显式以 `search_index=false` 验证 LIKE 回退（creator/copyright/software 等），并断言 `search_index=true` 生成 `afiles_fts WHERE afiles_fts MATCH ?` 且绑定 1 个查询词、LIKE 分支不含 `afiles_fts` | 定向测试通过；全量测试在调试 profile 迁移到含 `afiles_fts` 的 v32 状态与无 FTS 的最小 fixture 下均通过，门禁不再依赖本机外部 profile |
| T2 N9/Q13 启动双扫描/重复缩略图调度 | ✅ 已修复 | `Content.vue` 前台单文件夹 `sync_album_folder_mtimes` 传入 `folder_id=Some`，`sync_single_folder` 中 `refresh_tree=false`；此前 `FolderSubfolderState::update_after_scan(...)` 仅在 `refresh_tree` 为真时执行，前台同步成功后 `afolders.modified_at` 仍为旧值，启动后台 `start_folder_mtime_sync` → `sync_dirty_folders_by_mtime` 仍判定该文件夹 dirty 并立即二次扫描；此时首批缩略图未完成，`should_process_synced_file` 再次为 1000 张图排任务。改为任何成功且 `failed_file_count == 0` 的同步都持久化 `modified_at`/`has_subfolders`；`refresh_tree && failed_file_count > 0` 仍走原错误返回 | 隔离 `.debug` profile（4 文件，含同 size+mtime 双副本，`LOCALAPPDATA` 隔离日志目录）实跑 `verify_result.json`：`scan_occurrences=1`，仅 1 条 `[scan] folder=... tasks_scheduled=4`、1 条 `[catalog]`、1 条 `[scan-final]` |
| T2/Q14 新发现：缩略图 key 碰撞（run3 shard=999 真正根因） | ✅ 已修复 | 不是强杀丢失 WAL 尾写入：`AThumb::build_thumb_key` 原 v2 只哈希 `library_id + source_size + thumbnail_size + orientation + source_mtime(秒) + raw options`，不含 `file_id`；不同图片若字节数相同且同秒 mtime/orientation 相同会得到同一个 key，`athumbs.thumb_key` 重复且 shard 相互覆盖。改为 `lap-thumb-v3` 并在哈希中加入 `file_id`（同一库内重命名/移动时 `file_id` 稳定；源编辑仍由 size/mtime/orientation/RAW companion 元数据触发刷新） | 新增单测 `raw_display_cache_tests::thumb_keys_are_unique_for_distinct_files_with_same_size_and_mtime`；隔离 `.debug` profile 4 文件（两个完全同 size+mtime 的副本）：`afiles=4, athumbs=4, thumb_key_nonnull=4, distinct_thumb_key=4, thumb_data_nonnull=0, thumb_error_nonzero=0, shard_total_rows=4, shard_distinct_keys=4, missing_in_shards=[], extra_in_shards=[]` |
| 旧库碰撞 key 失效迁移（v32） | ✅ 已修复 | 新增迁移 32：仅删除 `athumbs` 中重复 `thumb_key` 的歧义行（同一 key 被多行共享），保留唯一 key 行与 NULL 行；被删除文件在下一次扫描/读取时按 v3 key 重新生成；无 `athumbs` 表的最小 fixture 安全跳过；事务提交并推进 `user_version=32` | 新增 `album_filter_migration_tests::duplicate_legacy_thumb_keys_are_dropped_and_unique_rows_kept`：重复行删除、唯一行与 NULL 行保留、`user_version=32`、再次迁移幂等；并更新既有迁移版本断言 31→32 |
| T3 N8 剩余/Q9 | ⏳ 未执行（非本地代码缺陷/需手工） | 十万级旧碎片迁移耗时与持锁、真实 UI 缓存位置切换对话框未实测；本轮不改 UI、未补 15 万张测试（遵循用户此前调整） | §11.5 的 `3×1000` release 吞吐/内存数据是修复前代码基线，未在本轮重新构建 release 复测；修复逻辑移除重复扫描并仅在 key 哈希中加入 `file_id`，不新增磁盘 I/O 路径；本轮不把未复测的数字改写为新构建结论 |
| T4 M4/Q10 结构拆分 | ⏳ 延后（可选） | 机械拆分大文件未执行，留待独立重构批次 | 当前最大文件：`t_sqlite.rs` 7,256、`t_utils.rs` 6,544、`t_cmds.rs` 6,263、`t_sqlite/file.rs` 5,135；Rust 67 文件 / 73,141 行 |
| T5 M5/Q11 CI/发布远端 | ⛔ 阻塞 | 本地未 push，需可推送/有权限环境执行 `dependency-watch.yml`、`pr-build.yml`、`fuzz-nightly.yml`、`release.yml` 及 Linux/macOS `scripts/tests` | 无远端运行结果，不冒充已通过 |
| T6 M6/Q12 审计 warning | 📋 继续跟踪 | `chrono` 0.4.46（unmaintained，无修复升级）、`paste` 1.0.15（传递依赖）、`proc-macro-error` 1.0.4、`glib` 0.18.5（Linux 目标，需上游升级）；本轮不引入大版本替换 | `cargo audit --no-fetch` 保持 0 vulnerabilities / 4 warnings |

#### 12.5.2 全量门禁（代码提交 `1e74a4cb` 实跑）

- `cargo test --lib -- --test-threads=1`：**524 passed / 0 failed / 11 ignored**（31.71 s；相对上轮 +2 个测试：key 唯一性、迁移 32）。
- `cargo clippy --all-targets -- -D warnings`：**0 warnings**。
- `python ..\scripts\count_unwraps.py --check`：**166 ≤ 166**（未增长）。
- pedantic cast：**21 / 33 / 44（危险 cast 98）**，与基线一致。
- `cargo audit --no-fetch`：**0 vulnerabilities / 4 warnings**。
- `cargo tree -d` 去重集合：当前 **329** = `scripts/cargo_tree_duplicates.baseline.txt` **329**，无新增/缺失。
- 前端未改源码，未重跑前端门禁；沿用上轮结果。

#### 12.5.3 隔离、恢复与清理

- 真实用户目录库 `%LOCALAPPDATA%\com.julyx10.lap\libraries\default.db`（1,950,478,336 B，mtime 2026-12-15 01:27:21）与 `%LOCALAPPDATA%\com.julyx10.lap\app-config.json` 未改动；临时验证使用调试 profile 并在验证前备份、验证后按备份恢复（59 个文件 / 13,799,404 B）。注：复核发现全量单测会向共享 `lap.log`/`scan-timing.log` 追加日志并可能触碰调试 profile 的测试 shard（见 §13.2 Q16），不涉及真实目录库与配置文件。
- 隔离验证产物与临时脚本位于 `%TEMP%\lap-fix-verify`（`verify_result.json` 等），验证结束后已清理；不进入仓库。
- 本轮只做本地 commit（`1e74a4cb` 代码、随后报告文档提交），未 push；不做 AB 开关/双写/回退兼容层；不新增功能、不改 UI。

---

## 13. 第十四轮审计更新与下一步修复计划（2026-12-16）

### 13.1 当前状态总览（代码提交 `7f3ed7c4`；上一文档提交 `a1e297d0`）

- **门禁基线**：`cargo test --lib -- --test-threads=1` **525 passed / 0 failed / 11 ignored**；clippy 0；unwrap 166≤166；危险 cast 21/33/44（98）；`cargo audit --no-fetch` 0 vulnerabilities / 4 warnings；重复依赖去重 329 = 基线；Rust 67 文件 / 73,202 行；前端未改源码，沿用上轮门禁。
- **第十三轮已关闭**：N7/Q8 搜索索引判定去全局化与测试隔离（`1e74a4cb`）；N9/Q13 前台同步未持久化 `modified_at` 导致的启动双扫描/重复缩略图调度；Q14 缩略图 key 同 size+同秒 mtime 碰撞（v3 + `file_id`）与迁移 32 旧库重复 key 清理。
- **第十四轮 U1 已完成**（`607d89e0`）：`t_config`/`t_log`/`t_scan_timing` 在测试构建下改用进程级临时 runtime 根，单测不再写入真实 `%LOCALAPPDATA%\com.julyx10.lap` 日志或 `.debug` profile；真实 profile 与调试 profile 测试前后 SHA-256 快照零变化（见 §13.5）。
- **正式构建与真机验收已完成**（§13.5.3）：最终代码正式 identifier release 构建、MSI 安装包与便携 ZIP 生成并校验；真机完成安装/卸载、添加 100 张与 1000 张图库、8 个页面切换、缩略图与扫描速度、重启持久化、便携包运行；原始真实 profile 已完整恢复。
- **Q21 双击缩略图无法打开原图已修复**（`7f3ed7c4`，详见 §13.5.4）：根因为 CSP `img-src` 缺少 loopback 地址；已修复并新增回归测试，MSI/便携包已重建覆盖。**用户本机 Program Files 旧安装仍需用新包升级后方可生效。**
- **剩余项**：U2 的 `3×1000` CLI 复测与强杀/优雅关闭对比仍待补（本轮仅真机 UI `1×1000` + 优雅关闭一致性，见 §13.5.3）、U3 旧碎片迁移耗时/真实 UI 缓存切换（Q9）、U4 结构重构（可选）、U5 远端 CI（阻塞）、U6 审计 warning（跟踪）、Q17 迁移 32 孤儿 shard 记录项、Q18 本地 `cargo tauri build` beforeBuildCommand 路径问题、Q19 MSI 默认 perMachine 提权要求、Q20 设置页切换延迟待复核、Q22 产物未签名。
- **当前代码提交只在本地、未 push**；未完成项不冒充已执行，下一步见 §13.3/§13.5/§13.6。

### 13.2 本轮复核新增/升级的风险

| 编号 | 级别 | 发现与影响 | 证据/现状 | 处置 |
| --- | --- | --- | --- | --- |
| Q15 | 🟡 | 修复后 release 吞吐/内存未复测 | §11.5 的 `3×1000` 数据来自修复前 release（`17:29` 构建）；当前代码包含前台 `modified_at` 持久化、`lap-thumb-v3` + `file_id`、迁移 32，尚未重建 release 复测；旧数字不能冒充最终代码性能结论 | 纳入 U2；先完成 U1 测试隔离，再在隔离 profile 下复测并更新数据 |
| Q16 | ✅ 已修复（`607d89e0`） | 全量单测曾触碰共享真实日志/调试 profile，测试隔离不彻底 | 第十二/十三轮已修复 `text_search_matches_creator_copyright_and_software` 对 FTS 状态的依赖；复核观察到全量 `cargo test` 期间真实 `%LOCALAPPDATA%\com.julyx10.lap\scan-timing.log`、`lap.log` 追加了测试内容（如 `folder=photos files=5`），`.debug` profile 的 `thumbstore\default\thumb-*.db-wal` 大小变化；随后调试 profile 已按备份恢复（59 文件 / 13,799,404 B），真实 `libraries\default.db` 与 `app-config.json` 未改动。U1 已在测试构建下将 app data/cache/log 根重定向到进程级临时目录，测试前后真实 profile 与 `.debug` profile 文件哈希零变化（§13.5） | U1 已关闭；不影响生产缩略图/搜索结果 |
| Q17 | 🟢 | 迁移 32 删除重复 `thumb_key` 行后，旧碰撞 key 在 shard 中的行成为未引用孤儿 | 按代码路径推断：迁移 32 只 `DELETE FROM athumbs`，不直接删 `thumbstore` 中旧 key 行；v3 key 不会与之碰撞，不影响显示正确性，孤儿需等 `clean_unused_cache` 或后续维护清理；未单独实测其空间占用 | 记录项，暂不立项；仅当后续空间反馈需要时再评估自动清理 |
| Q18 | ✅ 已修复（`7376d9e6`，见 §13.7） | 本地 `cargo tauri build --bundles msi` 在 `beforeBuildCommand` 阶段失败 | 执行 `pnpm --dir ../src-vite build` 时报 `canonicalizing the --dir argument: ../src-vite`（找不到路径），未能通过单命令完成打包；本轮改为在 `src-vite` 手动 `pnpm build`（1.71 s 成功）后执行 `cargo build --release` 与 `cargo tauri bundle --bundles msi` 完成正式构建 | 已用 Tauri 对象形式 `beforeBuildCommand` 修复并在本机单命令成功构建（§13.7）；远端 `release.yml` 是否复现仍待 U13/U5 验证 |
| Q19 | 🟢 已决策（`6d8a5746`，见 §13.7） | MSI 默认按 per-machine 安装，普通未提权会话需要管理员权限 | 未提权 `msiexec /i ... /qn` 返回 1603（日志 Error 1925 insufficient privileges to install for all users）；用 `ALLUSERS=2 MSIINSTALLPERUSER=1 INSTALLDIR=%LOCALAPPDATA%\Programs\Lap004` 成功完成真实安装/卸载验证 | 保留 per-machine，README 明确需管理员权限并指向便携包；详细取舍见 §13.7 |
| Q20 | ✅ 已关闭（误报，见 §13.7） | 设置页切换出现延迟异常，待复核 | 100 张图库期间实测：资料库/相册/智能相册/标签/日历/地点/相机切换均 112–177 ms；设置页首次点击后 >3.3 s 才显示，后续一次轮询 >10.9 s 才完成，期间无 JS 异常；其余页面正常 | 实测为监控脚本只轮询主页面，而设置是独立 WebView 窗口（`/settings`）：点击后 277 ms 出现 target，内容 3–4 ms ready；无需代码修复 |
| Q21 | ✅ 已修复（`7f3ed7c4`） | 真机安装版双击缩略图无法打开原图，Quick View 显示“加载照片失败。文件不存在或已损坏。” | 隔离调试构建复现：Quick View 弹层可打开，但原图 `<img>` 加载失败；直接 `fetch` 原图 loopback URL 返回 200（image/jpeg，1,055,207 B），证明媒体服务器/路径/授权均正常。根因：`tauri.conf.json` 的 `csp`/`devCsp` 中 `img-src` 缺少 `http://127.0.0.1:*`，而原图由 loopback 媒体服务提供，被 WebView CSP 拦截；缩略图使用 `data:` URL 不受影响，因此网格正常而双击原图失败。修复：为 `img-src` 补 `http://127.0.0.1:*` 并新增 CSP 回归测试；详细验证见 §13.5.4 | 已修复并重建 MSI/便携包；用户需用新 MSI/便携包更新本机安装 |
| Q22 | 🟡 跟踪（方案见 §13.7） | 发布产物未做 Authenticode 代码签名 | `Get-AuthenticodeSignature target/release/Lap.exe` 为 `NotSigned`；本机无签名证书，新 MSI/便携包同样未签名；公开分发可能触发 SmartScreen 或企业环境策略拦截 | 本地验收可用；公开分发前需准备证书/CI 签名凭据并在发布流程完成签名验证（与 U5/U8 关联） |

### 13.3 下一步修复计划（按优先级）

| 编号 | 优先级 | 对应风险 | 工作内容 | 验收标准 |
| --- | --- | --- | --- | --- |
| U1 | **P1 先做** | Q16 测试隔离 | 追踪 `t_log`/`t_config`/`t_thumb_store` 在单测中的共享路径来源；增加仅测试可用的临时 app-data/log 根覆盖或在测试夹具中显式隔离，确保测试不再写入真实 `%LOCALAPPDATA%\com.julyx10.lap` 日志与 `.debug` profile shard；不改变生产路径与 IPC | 全量 `cargo test --lib -- --test-threads=1` 前后对比真实 `lap.log`/`scan-timing.log` 与 `.debug` profile 文件哈希无变化；测试数 ≥524；clippy 0、unwrap 166、cast 98、tree 329；不改生产行为、不引入 AB 开关 |
| U2 | **P1 随后** | Q15 修复后 release 复测 | 在 U1 后用当前最终代码重建 release（保持 identifier 不变、不触碰真实 profile），使用隔离 profile 按 `D:\hegre-archives` 随机三组各 1000 张（固定并记录 seed）重跑首次扫描/缩略图/embedding/二次扫描与峰值内存；同时补做优雅关闭与强杀后的 key/shard 一致性对比（至少 1 组，必要时加小样本 4 文件复现），更新 §11.5 与 §13.5 | 记录构建时间、seed、walk/catalog/thumbs/embedding/峰值内存、`tasks_scheduled`、shard 行/键一致性；与 §11.5 对比并如实报告差异；若吞吐明显退化，先定位新增开销再继续；不补 15 万张测试 |
| U3 | P2 条件允许/手工 | Q9/N8 剩余验证 | 在隔离临时源根构造被 `athumbs` 引用的旧碎片（建议 10k，资源允许再 100k）并以 release 构建触发启动维护，记录 `migrate_legacy_thumbnail_fragments` 耗时、进度日志条数、`FILE_REFRESH_LIBRARY_LOCK` 持锁期间扫描/导入延迟；另在隔离 profile 完成设置页 Storage 缓存位置切换/恢复（取消迁移、目标根不可用提示、新根 shard 可读、旧根清理）；不改 UI 代码 | 耗时/锁占用/日志/截图或未执行原因写入 §13.5；未测项保持“未测”，不用单测或 debug 小样本外推生产结论 |
| U4 | P3 可选 | Q10/M4 结构债 | 机械拆分 `t_sqlite/file.rs`（5,135 行）按 meta/move/search/maintenance 等边界为子模块，保持 `pub(super)`/`pub(crate)` 与测试位置等价；每完成一个模块跑一次全量门禁；必要时再拆 `t_sqlite.rs`（7,256）、`t_utils.rs`（6,544）、`t_cmds.rs`（6,263） | 测试数只增不减（≥524）、clippy 0、unwrap 166、cast 98、行为不变；总行数/文件统计更新；不与功能修复混提交 |
| U5 | ⛔ 阻塞 | Q11/M5 CI 与发布远端 | 维护者完成 push 后依次 `workflow_dispatch`：`dependency-watch.yml`、`pr-build.yml`、`fuzz-nightly.yml`，发布前 `release.yml` draft 预演（corepack pnpm、frozen lockfile、ffmpeg SHA-256、MSI/绿色包）；核对 ubuntu-latest `cargo tree -d` 去重集合与 329 条基线；在 ubuntu/macOS 执行 `scripts/tests` 并回填 | workflow 绿色或问题有记录并修复；Linux 特有重复项按实际输出更新基线并记录；无远端结果前不宣称通过 |
| U6 | 📋 跟踪 | Q12/M6 审计 warning | 继续跟踪 `chrono`（unmaintained、无修复升级）、`paste`（传递依赖）、`proc-macro-error`、`glib 0.18.5`（Linux 目标）；评估 chrono 维护状态/替代路径但不做无决策的大版本替换或新增依赖 | `cargo audit --no-fetch` 保持 0 vulnerabilities / 4 warnings；决策写入 §13.5；功能不变 |

**Q17（migration 32 孤儿 shard 行）**：不单独立项，先沿用现有 `clean_unused_cache` 路径；仅当后续实测显示明显空间占用或用户反馈时，再评估在启动维护中复用该清理逻辑，不在没有数据前预改。

### 13.4 执行顺序、验收命令与边界

- **建议顺序**：U1（唯一建议立即做的代码项）→ U2（release 复测，依赖 U1 隔离环境）→ U3（手工/样本验证）→ U4（可选重构）→ U5（维护者推送后）→ U6（持续跟踪）。
- **每次代码改动后必跑**（当前基线 524 passed / 0 failed / 11 ignored）：
  - `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1; cargo test --lib -- --test-threads=1`（≥ 524，只增不减）；
  - `cargo clippy --all-targets -- -D warnings`（0）；
  - `python ..\scripts\count_unwraps.py --check`（166 ≤ 166）；
  - `cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery > $env:TEMP\lap_pedantic.json` + `python ..\scripts\count_casts.py $env:TEMP\lap_pedantic.json`（21/33/44，危险 cast 98）；
  - `cargo audit --no-fetch`（0 vulnerabilities / 4 warnings）；`cargo tree -d --prefix none --format "{p}" --color never` 去重后与 329 条基线一致；
  - 如触及前端：补跑 typecheck×3 / `test:component` / `test:all` / `test:locales` / `test:browser` / `build`。
- **执行边界**：只改 `C:\Users\Admin\Desktop\lap-dev`，本地 commit、不 push；不新增功能/不改 UI；不做 AB 开关/双写/回退兼容层；不重写 FTS/搜索/向量/`athumbs` IPC；不在无备份/非隔离 profile 下碰真实 `libraries\default.db`、`app-config.json`；不伪造未实测数据；不补 15 万张测试（用户已调整为 3×1000 随机样本）；U1–U6 的提交 hash、实测数字与未执行原因在执行后回填到本节下方 `§13.5 第十四轮执行记录`。

### 13.5 第十四轮执行记录（代码提交 `607d89e0`，2026-12-16）

#### 13.5.1 U1 ✅ 测试隔离收口

| 项 | 状态 | 改动 | 验证 |
| --- | --- | --- | --- |
| 测试日志根隔离 | ✅ | `t_log.rs`、`t_scan_timing.rs` 的 `log_path()` 在 `#[cfg(test)]` 下改用 `t_config::test_runtime_root().join(...)`；非测试构建保持原 `%LOCALAPPDATA%\com.julyx10.lap\...` 路径不变 | 全量 `cargo test --lib` 后真实 `lap.log`/`scan-timing.log` 未被追加 |
| 测试 app data/cache 根隔离 | ✅ | `t_config.rs` 新增 `#[cfg(test)] test_runtime_root()`（`%TEMP%\lap-test-runtime-<pid>-<uuid>` 进程级临时目录）；测试构建且 `APP_IDENTIFIER` 未设置时，`get_app_data_dir()` → `<test_root>/profile`，`get_app_cache_dir()` → `<test_root>/cache`；生产构建与显式 `set_app_identifier` 的隔离测试路径不变 | `.debug` profile 不再被 t_thumb_store/AThumb 等测试写入；`t_sqlite`/`t_thumb_store`/`t_cache_storage` 等全量单测通过 |

**测试前后文件哈希对比**（Python 递归计算 size + SHA-256）：
- 真实 profile `%LOCALAPPDATA%\com.julyx10.lap`（排除浏览器缓存目录 `EBWebView`，覆盖 `app-config.json`、`libraries\default.db`、日志等 11 个文件）：**changed=[]、added=[]、removed=[]**。
- 调试 profile `%LOCALAPPDATA%\com.julyx10.lap.debug`（59 个文件）：**changed=[]、added=[]、removed=[]**。
- 测试产生的临时 runtime 目录位于 `%TEMP%\lap-test-runtime-<pid>-<uuid>`，验证后已清理，不进入仓库。

**U1 门禁（提交 `607d89e0` 实跑）**：
- `cargo test --lib -- --test-threads=1`：**524 passed / 0 failed / 11 ignored**（31.58 s）。
- `cargo clippy --all-targets -- -D warnings`：**0 warnings**。
- unwrap：**166 ≤ 166**；pedantic cast：**21 / 33 / 44（危险 cast 98）**，均与基线一致。
- `cargo audit --no-fetch`：**0 vulnerabilities / 4 warnings**；`cargo tree -d` 去重：**329 = 329**。
- 未改前端源码，未重跑前端门禁。

#### 13.5.2 其余计划项状态

| 编号 | 状态 | 说明 |
| --- | --- | --- |
| U2（Q15 release 3×1000 复测 + 强弱杀一致性） | 🟡 部分完成 | 最终正式 release 已重建并完成真机 UI `1×1000` 实测（扫描+缩略图 17.93 s、状态结束 43.64 s、1000/1000 shard 一致）与优雅关闭（WM_CLOSE exit 0）；尚未重跑 `3×1000` CLI 套件及正式构建下的强杀/优雅关闭对比；§11.5 三组仍为修复前基线（见 §13.5.3） |
| U3（Q9 旧碎片迁移/真实 UI 缓存切换） | ⏳ 未执行 | 需手工/隔离 profile 与资源样本，未改 UI，不用单测外推 |
| U4（Q10/M4 结构拆分） | ⏸ 可选延后 | 未做机械拆分，留待独立重构批次 |
| U5（Q11/M5 远端 CI） | ⛔ 阻塞 | 需 push 权限与远端 runner，未 push |
| U6（Q12/M6 audit warning） | 📋 跟踪 | 仍为 `chrono`/`paste`/`proc-macro-error`/`glib` 四条的 0 vulnerabilities / 4 warnings，无新增大版本替换 |
| Q17（迁移 32 孤儿 shard） | 📋 记录 | 继续沿用 `clean_unused_cache` 路径，未预先改动 |

#### 13.5.3 正式 release、安装包/便携包与真机端到端验收（2026-12-16）

**一、最终正式构建产物（正式 identifier `com.julyx10.lap`，`tauri.conf.json` 已恢复且工作区干净）**

> **更新提示（§13.5.4）**：本小节产物在真机发现“双击缩略图无法打开原图”后已因 CSP 修复重新构建并覆盖，最新大小、时间与 SHA-256 见 §13.5.4；本表保留原验收时记录以说明历史过程。

| 产物 | 路径 | 大小 | 构建/生成时间 | SHA-256 |
| --- | --- | --- | --- | --- |
| Release 可执行文件 | `src-tauri/target/release/Lap.exe` | 78,039,040 B | 2026-12-16 19:42:28（bundle 补丁后） | `907959C5C368066B2B56A65766053015E96AFD90D888DD9D246FD0188C960400` |
| Windows MSI 安装包 | `src-tauri/target/release/bundle/msi/LAP Performance Experiment_0.0.4_x64_en-US.msi` | 250,335,232 B（238.74 MiB） | 2026-12-16 19:42:26 | `DADA16B1C3A2E011795C8C330B431D86B1BBFE259B34F3CD8F22681206A97F46` |
| 便携目录 | `dist/LAP Performance Experiment 0.0.4 (portable)/` | 含 `Lap.exe`、`models/`、`ffmpeg/`、`ort/`、`licenses/`、`README-PORTABLE.txt` | 2026-12-16 19:42:48 | — |
| 便携 ZIP 包 | `dist/LAP-Performance-Experiment-0.0.4-win-x64-portable.zip` | 250,144,092 B | 2026-12-16 19:43:08 | `F4C750CE676D8120DF6B4442A8C30A3C7E65D82930F04568D1CBFE22E26366D9` |

- **构建过程**：前端 `pnpm build`（vite 8.4.3）852 模块构建成功 1.71 s；`cargo build --release` 19:38:35 完成（7m20s）；`cargo tauri bundle --bundles msi` 生成 MSI；`scripts/test_windows_msi_runtime.ps1` 校验通过（MSI VC++ runtime check verified: 14.40.33810.0）；`scripts/make_portable_windows.ps1` 生成便携目录与 ZIP。ZIP `testzip()` 通过（12 个条目），解压后包含 `Lap.exe`（78,039,040 B）、models 6 个文件、ffmpeg 2 个文件、ort 1 个文件及许可证/README。
- **Q18（本地打包入口问题）**：直接执行 `cargo tauri build --bundles msi` 时在 `beforeBuildCommand` 阶段报 `canonicalizing the --dir argument: ../src-vite`（系统找不到路径）；本轮按“先在 `src-vite` 手动 `pnpm build` → `cargo build --release` → `cargo tauri bundle --bundles msi`”成功构建，未修改配置；远端 `release.yml` 是否复现留待 U5 验证。
- **签名状态**：`Lap.exe` Authenticode 为 `NotSigned`（本机无签名证书）；公开分发前需配置代码签名，否则 SmartScreen 可能拦截。
- **环境准备**：`cargo tauri` 使用 `cargo-tauri 2.12.0`；`pnpm` 使用项目 `.tools\pnpm.CMD` corepack 包装器；前端源码未改。

**二、真机安全边界与操作方式**

- 真实用户 profile `%LOCALAPPDATA%\com.julyx10.lap` 在每次全新 profile 测试前通过同盘重命名备份为 `%LOCALAPPDATA%\com.julyx10.lap.u2-backup`，测试结束后删除测试 profile 并恢复备份；两次恢复均验证 `libraries\default.db` 为 **1,950,478,336 B、mtime 2026-12-15 01:27:21**，备份目录已清除、无残留 Lap 进程。
- 真机桌面处于锁屏状态，无法用桌面坐标点击；本轮通过 WebView2 远程调试（对实际安装/解压的 `Lap.exe` 运行真实窗口）操作真实 UI DOM、用 Win32 消息操作系统原生“Select a folder”文件夹选择器，并用页面截图与 DOM 文本核验；不是 mock，也不是单测替身。
- 测试使用的临时照片目录 `%LOCALAPPDATA%\Temp\lap-real-test\photos`（100 张，110,297,925 B）与 `...\lap-real-test-1000\photos`（1000 张，1,049,837,663 B）来自 `samples.json` 的 `run1` 样本；测试结束已删除。

**三、安装、卸载与首次使用（真实 MSI + 全新 profile）**

- **安装**：未提权执行默认 per-machine MSI 失败（`msiexec` 包装返回 1603，日志 `Error 1925: You do not have sufficient privileges to complete this installation for all users`，见 Q19）；改用 `ALLUSERS=2 MSIINSTALLPERUSER=1 INSTALLDIR=%LOCALAPPDATA%\Programs\Lap004` 静默安装成功（exit 0），安装目录包含 `Lap.exe`、`models/`、`ffmpeg/`、`ort/`、`licenses/` 与卸载快捷方式。
- **首次启动**：全新 profile 下正常显示中文欢迎页（`Lap / 所有文件 / 从新建相册开始 / 新建相册`），无预置图库。
- **新增 100 张图库**：点击“新建相册” → 常规/排除项/文件夹对话框 → 原生选择器选中临时 `photos` 目录（显示 `100 个文件 (105.19 MB)`）→ 保持“添加后立即扫描”勾选 → 确定。相册创建并自动扫描，最终 `afiles=100`、`athumbs=100`、`thumb_key` 非空 100 且 distinct 100、`thumb_data` 非空 0、shard 合计 100 行/100 个不同 key、`missing_in_shards=[]`、`extra_in_shards=[]`；UI 显示 `100` 项并加载可见缩略图 65/65 张。
- **重启持久化**：首次运行用 `WM_CLOSE` 优雅关闭（exit code 0，约 0.2 s 退出）；再次启动同一安装版，原相册 `photos` 与 100 条文件/缩略图保留，`last_scan_time=1797421916768` 未变化（未重复扫描），默认恢复上次页面为“相机”，点击“资料库”后正常显示 100 项。
- **卸载**：`msiexec /x {8E8F009B-8135-418E-A6CD-1F22DA4CD1DE} /qn` 返回 exit 0，`%LOCALAPPDATA%\Programs\Lap004` 已删除、卸载注册项消失。

**四、页面 UI 切换核验**

- 依次点击并等待页面内容出现，全部 8 个页面均正常切换、无捕获到的 JS `error`/`unhandledrejection`：
  - 资料库 162 ms、相册 177 ms、智能相册 133 ms、标签 119 ms、日历 117 ms、地点 112 ms、相机 118 ms；
  - 页面内容核验：资料库显示 100 项/主题分类；相册显示 1 个相册 100 项；智能相册/标签/地点显示对应空状态；日历显示 2015 年 1 张、2026 年 99 张；相机显示 1 个镜头 `PHASE ONE`；设置页显示语言/主题/显示/行为等完整设置项。
  - **Q20**：设置页切换出现延迟异常——首次轮询 >3.3 s 后才打开，后续一次打开轮询 >10.9 s 才完成；未捕获 JS 异常，其他页面均在 112–177 ms；已登记待复核，不在本轮无依据修改。
- 页面截图已逐项检查（欢迎页、100 张网格、8 页切换联络表、设置页）。

**五、最终正式 release 的 1000 张真机吞吐（UI 计时，隔离全新 profile）**

为量化“扫库和缩略图速度”，用重新安装的同一 MSI 构建和全新 profile，再次通过“新建相册 → 原生选目录 → 添加后立即扫描 → 确定”加入 `run1` 样本 1000 张（1,049,837,663 B，UI 显示 1001.20 MB），从点击“确定”起每 100 ms 查询 `libraries/default.db`：

| 里程碑 | 实测 |
| --- | --- |
| 点击“确定”时刻 | 2026-12-16 20:01:19.293（本地时间，UTC 12:01:19.293） |
| `afiles=1000` 且 `athumbs.thumb_key` 非空=1000 | **17.93 s**（约 55.8 文件/s；17.58 s 时为 984 文件/979 缩略图） |
| UI“扫描中/正在扫描相册”提示消失、后台收尾 | **43.64 s** |
| 最终目录库状态 | `afiles=1000`、`athumbs=1000`、key 非空 1000 / distinct 1000、`thumb_data` 非空 0、shard 合计 1000 行/1000 个不同 key、missing/extra 均空 |
| UI 网格 | 相册显示 `1,000` 项，可见缩略图 65/65 均加载成功 |

- 口径说明：17.93 s 为 UI 点击确认到目录库 1000 条文件与 1000 个缩略图全部落库的墙钟时间（包含目录遍历、目录库写入与缩略图生成）；43.64 s 为 UI 扫描状态结束（含后续后台收尾任务）。该结果来自最终构建的**单组 1000 张真机 UI 实测**，与 §11.5 旧构建三组“启动计时/CLI harness”口径不同，不替换、不外推 §11.5，也不据此给出 15 万张性能保证。
- 关闭安装版使用 `WM_CLOSE` 优雅退出（exit code 0）；测试后卸载 MSI 并恢复真实 profile。

**六、便携包验证**

- 将 `dist/LAP-Performance-Experiment-0.0.4-win-x64-portable.zip` 解压到临时目录，`testzip()` 通过且 12 个条目完整；直接运行解压后的 `Lap.exe`，成功加载同一测试 profile 的 100 张图库并显示 100 项与缩略图网格；`WM_CLOSE` 优雅关闭 exit code 0。便携目录与 ZIP 保留为交付产物，临时解压运行目录在验收后清理。

**七、本轮新增证据与未完成边界**

- 证据留存（临时目录）：`%LOCALAPPDATA%\Temp\lap-u2\timing_1000.json`、`db_after_first_run.json`、`db_after_1000.json`、`after-scan.png`、`after-1000.png`、`pages-sheet3.png`、`settings-page.png`、`msi-install-1000.log`、`msi-uninstall-final.log` 及 CDP/Win32 验收脚本。
- **仍未完成（不冒充）**：U2 正式构建的 `3×1000` CLI 复测与强杀/优雅关闭 shard 一致性对比未补跑（本轮仅真机 UI 1×1000 + 优雅关闭）；U3 旧碎片迁移耗时/真实设置页缓存切换仍未做；U4 可选结构拆分未做；U5 远端 CI/发布因未 push 仍阻塞；U6 保持 0 vulnerabilities / 4 warnings；Q18/Q19/Q20 为待处理记录项。

#### 13.5.4 真机缺陷修复：双击缩略图无法打开原图（Q21，代码提交 `7f3ed7c4`）

**一、现象与根因定位**

- 用户在已安装 0.0.4（`C:\Program Files\LAP Performance Experiment`）并添加 `D:\hegre-archives` 图库（现场读取 `default.db`：`afiles=22,839`、`athumbs=22,835`）后反馈：**双击缩略图不能打开照片**。本轮未修改用户真实 profile，只做只读检查；通过隔离调试 profile 复现。
- 隔离复现（8 张照片）：真实鼠标双键双击（CDP `Input.dispatchMouseEvent`）后 Quick View 弹层确实打开，但显示“加载照片失败。文件不存在或已损坏。”；控制台捕获 `Error loading image`。
- 排查：直接从渲染页 `fetch` 原图 loopback URL 返回 **HTTP 200 / `image/jpeg` / 1,055,207 B**，证明文件存在、scope 授权、原图媒体服务器与 URL 编码都正常；问题只在 `<img>` 加载。
- **根因**：`src-tauri/tauri.conf.json` 的 `csp` 与 `devCsp` 中 `media-src`/`connect-src` 都允许 `http://127.0.0.1:*`，但 **`img-src` 漏了 `http://127.0.0.1:*`**。原图由 loopback 媒体服务器提供，`<img>` 请求被 WebView CSP 拦截，因此 Quick View 无法显示原图；缩略图走 `data:` URL 不在该限制内，所以缩略图网格和扫描显示正常。

**二、修复与回归测试（`7f3ed7c4`）**

- `src-tauri/tauri.conf.json`：`app.security.csp` 与 `app.security.devCsp` 的 `img-src` 均补充 `http://127.0.0.1:*`，其余指令不变。
- `src-tauri/src/t_http.rs`：新增回归测试 `t_http::tests::csp_allows_original_media_loopback_images`，直接解析真实 `tauri.conf.json`，断言 `csp` 与 `devCsp` 的 `img-src` 均包含 `http://127.0.0.1:*`（使用 `Result` 返回，不增加 unwrap 预算）。

**三、修复验证**

- 重建隔离调试构建后重新验证：通过 CDP 真实双击缩略图，Quick View 成功显示原图，图片 `naturalWidth=4000`、`naturalHeight=3002`，无 `error`/`unhandledrejection`/控制台错误；修复后截图 `%LOCALAPPDATA%\Temp\lap-u2\repro-fixed.png`。
- 隔离性：调试 profile 测试前已备份、测试后已恢复备份并删除测试 profile；用户真实 profile 未被本轮测试触碰（只读探测；调试测试期间 `default.db` 大小 77,131,776 B、mtime 2026-12-16 21:23:33 保持不变）；临时 8 张测试目录已清理。
- 全量门禁（`7f3ed7c4` 后实跑）：
  - `cargo test --lib -- --test-threads=1`：**525 passed / 0 failed / 11 ignored**；
  - `cargo clippy --all-targets -- -D warnings`：**0 warnings**；
  - unwrap：**166 ≤ 166**；pedantic 危险 cast：**21 / 33 / 44（98）** 与基线一致；
  - `cargo audit --no-fetch`：**0 vulnerabilities / 4 warnings**（仍为 chrono/paste/proc-macro-error/glib）；
  - `cargo tree -d` 去重：**329 = 329**；Rust 67 文件 / 73,202 行。

**四、修复后重新构建的交付产物（覆盖旧包，正式 identifier `com.julyx10.lap`）**

| 产物 | 路径 | 大小 | 时间 | SHA-256 |
| --- | --- | --- | --- | --- |
| Release 可执行文件 | `src-tauri/target/release/Lap.exe` | 78,039,040 B | 2026-12-16 21:43:31 | `F78F4E1454E122A5D16C6B88CD7A8375BB59419F5EF7946DEB48F8DAF5A19327` |
| Windows MSI 安装包 | `src-tauri/target/release/bundle/msi/LAP Performance Experiment_0.0.4_x64_en-US.msi` | 250,331,136 B | 2026-12-16 21:43:29 | `BC4ADB1B0006683E96E5C94846A181636EA7BA8849B22F106093BABCAE33C8EC` |
| 便携 ZIP 包 | `dist/LAP-Performance-Experiment-0.0.4-win-x64-portable.zip` | 250,144,529 B | 2026-12-16 21:44:19 | `FABD2639A39A35F2D8EC43CB686B8A97BC1098ADCBDC9345CB4E0036DE559319` |
| 便携目录 | `dist/LAP Performance Experiment 0.0.4 (portable)/` | 含 `Lap.exe`、`models/`、`ffmpeg/`、`ort/`、`licenses/`、`README-PORTABLE.txt` | 2026-12-16 21:43:56 | — |

- 构建：`cargo build --release` 9m40s 完成；`cargo tauri bundle --bundles msi` 成功覆盖 MSI；`scripts/test_windows_msi_runtime.ps1` 校验通过（MSI VC++ runtime check verified: 14.40.33810.0）；`scripts/make_portable_windows.ps1` 成功覆盖便携目录与 ZIP。包仍未签名（沿用 §13.5.3 签名说明）。
- **更新安装提醒**：用户本机 `C:\Program Files\LAP Performance Experiment` 里仍是修复前安装（本轮未以低权限会话覆盖 Program Files 安装，也不应直接改用户现场）；请退出正在运行的旧版，使用新 MSI 以管理员权限升级安装，或使用新便携包。升级后双击缩略图可正常打开 Quick View 原图。

---

## 13.6 第十五轮状态更新与下一步修复计划（2026-12-16）

### 13.6.1 当前状态摘要

- **代码提交**：`7f3ed7c4 fix(csp): allow original media loopback images in img-src`；**文档提交**：`a1e297d0 docs(audit): record CSP fix for double-click original preview`；仅本地提交，**未 push**。
- **本轮已关闭**：Q21 双击缩略图无法打开原图（CSP `img-src` 漏 loopback，`7f3ed7c4`）；U1 测试隔离（`607d89e0`）；N7/Q8、N9/Q13、Q14/迁移 32（`1e74a4cb`）。
- **最新交付物**（均基于 `7f3ed7c4` 重新构建）：
  - `src-tauri/target/release/bundle/msi/LAP Performance Experiment_0.0.4_x64_en-US.msi`，250,331,136 B，SHA-256 `BC4ADB1B0006683E96E5C94846A181636EA7BA8849B22F106093BABCAE33C8EC`；
  - `dist/LAP-Performance-Experiment-0.0.4-win-x64-portable.zip`，250,144,529 B，SHA-256 `FABD2639A39A35F2D8EC43CB686B8A97BC1098ADCBDC9345CB4E0036DE559319`；
  - 均未签名（Q22）；本机 `C:\Program Files\LAP Performance Experiment` 仍是修复前安装，需用新包升级或改用新便携包。
- **门禁（`7f3ed7c4` 实跑）**：`cargo test --lib -- --test-threads=1` **525 passed / 0 failed / 11 ignored**；clippy 0；unwrap 166≤166；pedantic 危险 cast 98（21/33/44）；`cargo audit --no-fetch` 0 vulnerabilities / 4 warnings；`cargo tree -d` 329 = 基线；Rust 67 文件 / 73,202 行。
- **未完成边界**：U2 剩余（正式构建 `3×1000` CLI 复测 + 强杀/优雅关闭一致性对比）；U3（旧碎片迁移耗时/真实 UI 缓存位置切换）；U4（可选结构拆分）；U5（远端 CI/发布，阻塞于 push/runner）；U6（4 条上游审计 warning）；Q17/Q18/Q19/Q20/Q22。
- **执行约束不变**：只改 `C:\Users\Admin\Desktop\lap-dev` 本地提交、不 push；不触碰未经备份的真实 profile/目录库；不新增功能/不改 UI（除已确认缺陷修复）；不做 AB 开关/双写/回退兼容层；不以未实测数据冒充结论。

### 13.6.2 下一步修复计划（按优先级）

| 编号 | 优先级 | 对应问题 | 工作内容 | 验收标准 |
| --- | --- | --- | --- | --- |
| U7 | **P0/P1 立即** | Q21 修复后的安装态验证 | 用新 MSI（管理员权限升级）或新便携包更新本机安装；确认 `Program Files\LAP Performance Experiment\Lap.exe` 为新包版本；用真实图库 `D:\hegre-archives` 任选多张图片（至少覆盖 JPG 与原始格式各 1 张）双击缩略图打开 Quick View、放大/切换下一张、关闭返回网格；检查旧 profile 数据与图库仍可用；必要时先备份 profile 再测试 | 安装态双击能显示完整原图（非“加载照片失败”），缩略图网格、Quick View 切换与关闭返回均正常；控制台/崩溃日志无新增错误；新包 hash 与 §13.5.4 一致；真实图库数据未被破坏 |
| U2-rem | **P1** | Q15 剩余验证 | 在隔离 profile 下用最终构建按 `D:\hegre-archives` 固定 seed 重跑 `3×1000`（walk/catalog/缩略图/embedding/二次扫描与峰值内存），并补做正式构建下优雅关闭 vs 强杀后的 `athumbs.thumb_key`/shard 行一致性对比（至少 1 组 + 4 文件小样本）；更新 §11.5 与 §13.5 | 记录构建 hash、seed、4 项耗时、峰值内存、二次扫描 `tasks_scheduled=0`、强/弱杀后 missing/extra/key 一致性；与旧 §11.5 如实对比；不触碰真实 profile、不补 15 万张 |
| U8 | **P1/P2** | Q18 本地单命令打包失败；Q22 签名缺失 | 排查 `cargo tauri build` 的 `beforeBuildCommand` 执行目录与 `pnpm --dir ../src-vite build` 解析差异，改为在仓库根/`src-tauri` 均稳定的构建入口（并保留手动分步构建兜底）；核对 `release.yml` 同一路径；就代码签名证书/CI secrets 形成可执行配置或明确发布前置说明 | `cargo tauri build --bundles msi` 单命令可在当前 Windows 开发机成功并生成 MSI；便携包脚本同步复核；签名方案/阻塞记录到报告；不改动业务行为 |
| U9 | **P2** | Q19 MSI 安装模式 | 决定是否保留 per-machine（在发布说明明确“需管理员权限”）或评估 Tauri per-user 安装模式；在提权/非提权环境分别实测安装、升级、卸载与卸载残留 | 普通用户路径有明确可执行方案；安装/升级/卸载返回 0、目录与注册表项干净；不破坏现有 profile/图库数据 |
| U10 | **P2** | Q20 设置页切换延迟 | 在隔离 profile 中用 CDP/日志计时复现“设置”页冷/热打开，区分懒加载、IPC 等待、后台扫描/embedding 抢占与渲染阻塞；确认根因后做最小修复并加回归测试或性能断言 | 稳定复现或排除；空闲状态各页面切换有可重复数据；修复后设置页切换不出现 >1s 异常且无 JS 错误；无依据不猜测改动 |
| U11 | **P2 条件允许** | Q9/N8 剩余手工验证 | 隔离临时源根构造被 `athumbs` 引用的旧碎片（建议 10k，资源允许再 100k）以 release 触发启动维护，记录耗时、日志条数、`FILE_REFRESH_LIBRARY_LOCK` 持锁期间扫描/导入延迟；在隔离 profile 完成设置页缓存位置切换/恢复（取消迁移、目标不可用提示、新根 shard 可读、旧根清理） | 耗时/锁/日志/截图或未执行原因写入报告；未测项保持“未测”，不用单测或 debug 小样本外推 |
| U12 | **P3 可选** | Q10/M4 结构债 | 独立重构批次机械拆分 `t_sqlite/file.rs` 等大文件，逐模块跑全量门禁；不与功能修复混提交 | 测试数只增不减（≥525）、clippy 0、unwrap 166、cast 98、行为不变 |
| U13 | **阻塞** | U5/Q11/M5 远端 CI/发布 | 维护者完成 push 后依次触发 `dependency-watch.yml`、`pr-build.yml`、`fuzz-nightly.yml`、`release.yml` draft 预演；核对 Linux `cargo tree -d` 与 329 基线；在 Linux/macOS 执行 `scripts/tests`；验证 U8 的构建入口在 CI 同样可用 | workflow 绿色或问题有记录并修复；远端结果回填报告；无结果前不宣称通过 |
| U14 | **跟踪** | U6/Q12/M6 与 Q17 | 持续跟踪 `chrono`/`paste`/`proc-macro-error`/`glib` 4 条审计 warning 的上游状态，不做无决策大版本替换；Q17 迁移 32 孤儿 shard 继续走现有 `clean_unused_cache` 路径，必要时再做空间评估 | audit 保持 0 vulnerabilities / 4 warnings；任何替换有决策与门禁证据；Q17 仅在实测空间反馈后立项 |
| U15 | **跟踪** | Q22 代码签名 | 公开分发前准备 Windows 代码签名证书与 CI 签名配置，覆盖 MSI 与便携目录中的 `Lap.exe`，记录签名指纹与验证命令 | `Get-AuthenticodeSignature` 对发布 EXE/MSI 校验有效；SmartScreen/企业策略风险有明确处理说明 |

### 13.6.3 执行顺序与验收命令

- **建议顺序**：U7（先用新包装机验证 Q21 修复）→ U2-rem（隔离 profile 补齐最终构建 3×1000 与强/弱杀一致性）→ U8/U9（打包入口与安装模式收口）→ U10（设置页延迟定位）→ U11（手工旧碎片/缓存切换）→ U12（可选重构）→ U13（维护者 push 后 CI）→ U14/U15（持续跟踪）。
- **当前门禁基线**：`cargo test --lib -- --test-threads=1` **525 passed / 0 failed / 11 ignored**；clippy 0；unwrap 166≤166；危险 cast 98（21/33/44）；audit 0 vulnerabilities / 4 warnings；tree 329=基线；Rust 67 文件 / 73,202 行。
- **每次代码改动后必跑**：
  - `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1; cargo test --lib -- --test-threads=1`（≥525，只增不减）；
  - `cargo clippy --all-targets -- -D warnings`（0）；
  - `python ..\scripts\count_unwraps.py --check`（166 ≤ 166）；
  - `cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery > $env:TEMP\lap_pedantic.json` + `python ..\scripts\count_casts.py $env:TEMP\lap_pedantic.json`（21/33/44，危险 cast 98）；
  - `cargo audit --no-fetch`（0 vulnerabilities / 4 warnings）；`cargo tree -d --prefix none --format "{p}" --color never` 去重后与 329 条基线一致；
  - 如触及前端：补跑 typecheck×3 / `test:component` / `test:all` / `test:locales` / `test:browser` / `build`；如触及 `tauri.conf.json` CSP：确认 `t_http::tests::csp_allows_original_media_loopback_images` 通过。

---

## 13.7 第十六轮执行记录：§13.6 选中项（U7/U8/U9/U10/U11/U14/U15，2026-12-16）

### 13.7.1 本轮状态

- **代码提交**：`7376d9e6 fix(build): resolve beforeBuildCommand cwd via Tauri object form (Q18)`；`6d8a5746 docs(readme): clarify MSI per-machine admin requirement and portable alternative (Q19)`；文档提交见本轮末尾（仅本地提交，未 push）。
- **门禁复跑（本轮提交后）**：
  - `cargo test --lib -- --test-threads=1`：**525 passed / 0 failed / 11 ignored**（30.74 s）；
  - `cargo clippy --all-targets -- -D warnings`：**exit 0 / 0 warnings**（25.82 s）；
  - 本轮仅改 `src-tauri/tauri.conf.json` 构建配置与 `README.md` 文档，未改 Rust/前端业务代码及依赖；unwrap 166 / 危险 cast 98（21/33/44）/ audit 0 vulnerabilities + 4 warnings / tree 329 沿用上一轮基线，未重复运行。
- **未选/未做**：U2-rem、U13 未选；U12（P3 可选结构拆分）未做，留待独立重构批次。

### 13.7.2 本轮重新生成的发布产物（基于单命令 `cargo tauri build --bundles msi`，正式 identifier `com.julyx10.lap`）

| 产物 | 路径 | 大小 | 时间 | SHA-256 |
| --- | --- | --- | --- | --- |
| Release 可执行文件 | `src-tauri/target/release/Lap.exe` | 78,039,040 B | 2026-12-16 22:21:14 | `F81CC7325D81856B7334E9C0BBBD2B0BFC12905CC5D5D886998603BFFD778A04` |
| Windows MSI 安装包 | `src-tauri/target/release/bundle/msi/LAP Performance Experiment_0.0.4_x64_en-US.msi` | 250,331,136 B（238.73 MiB） | 2026-12-16 22:21:12 | `6768D1713745B355379066AA2BAAD33D9097F6001352E9C0E8EB2FF7A5125EF0` |
| 便携 ZIP 包 | `dist/LAP-Performance-Experiment-0.0.4-win-x64-portable.zip` | 250,144,532 B | 2026-12-16 22:22:19 | `2B7F712F113F35C30BFB43DF8A5CF5CA9381D5667274ACEE395846E0CC4B9A23` |
| 便携目录 | `dist/LAP Performance Experiment 0.0.4 (portable)/` | 含 `Lap.exe`（与 release 同为 `F81CC732…`）、`models/`、`ffmpeg/`、`ort/`、`licenses/`、`README-PORTABLE.txt` | 2026-12-16 22:22 | — |

- 签名：`Get-AuthenticodeSignature` 对 EXE 与 MSI 均为 **NotSigned**（Q22 未变）。
- `scripts/test_windows_msi_runtime.ps1`：**MSI VC++ runtime check verified: 14.40.33810.0**；`scripts/make_portable_windows.ps1` 成功覆盖便携目录与 ZIP。

### 13.7.3 U7 真机图库验证（Q21 修复后便携包 + 真实 profile + `D:\hegre-archives`）

- **测试对象**：§13.5.4 的 21:44 新便携包（含 Q21 CSP 修复）；随后本轮 22:22 用单命令重建并同步的便携包未改运行时代码，CSP 修复相同（新 hash 见 §13.7.2）。测试前真实 profile 备份到 `%LOCALAPPDATA%\Temp\lap-u7-profile-backup`，使用真实图库 `D:\hegre-archives`（加载 24,810 项）。
- **实测结果**：
  - 双击缩略图打开 Quick View：原图成功显示（`<img>` 600×709，`src` 为 loopback `http://127.0.0.1:62743/media/...`），无控制台错误/JS 异常；
  - 点击“放大”两次：图片 transform scale **0.90268 → 3.61072**，footer 显示 **451%**；
  - 点击“下一张”：切到 **2 / 24,810** 项，`001.JPG` 1303×2000，新原图加载成功；
  - 点击“关闭”：Quick View 关闭（`quickClose=0`），网格 40 张可见缩略图保留，无错误；
  - `WM_CLOSE` 优雅关闭，exit code **0**。
- **证据**：`%LOCALAPPDATA%\Temp\lap-u2\repro-fixed.png`、`u7-quickview-real.png`、`u7-after-close.png` 及 `u7-real-viewer.mjs`、`u7-quick-controls.mjs`。
- **未完成边界（不冒充）**：非提权会话无法覆盖 `C:\Program Files\LAP Performance Experiment`（当前仍为修复前旧包：78,039,040 B，2026-12-16 19:41:48，SHA-256 `3F0D4AE8…`）。本轮未触发无交互 UAC；请退出旧版后用**新 MSI 以管理员权限升级**，或直接使用**新便携包**。真实 profile 测试后已从备份完整恢复：`libraries\default.db` **77,131,776 B、mtime 2026-12-16 21:23:33**，`afiles=24,776`、`athumbs=24,775`、`user_version=32`，备份目录已清除、无残留 Lap 进程。

### 13.7.4 U8：Q18 修复与单命令验证 + Q22 代码签名方案

- **根因**：Tauri CLI 执行 `beforeBuildCommand` 时 cwd 为 `dirs.frontend`；项目根无 `package.json` 时回退到仓库根，导致原 `pnpm --dir ../src-vite build` 解析失败。
- **修复（`7376d9e6`）**：`src-tauri/tauri.conf.json` 改为 Tauri 2 支持的对象形式：
  ```json
  "beforeBuildCommand": { "script": "pnpm build", "cwd": "../src-vite" }
  ```
- **单命令验证**：在 `.tools` 环境运行 `cargo tauri build --bundles msi`，`beforeBuildCommand` 自动执行 `pnpm build`（Vite 852 模块，3.91 s），随后 `release` 编译 **10m 49s** 成功并生成 MSI（238.73 MiB），**EXIT=0**（日志 `%TEMP%\lap-u2\q18-release-build.log`）；MSI 前置校验与便携包脚本均通过。
- **`release.yml` 核对**：远端通过 `tauri-apps/tauri-action@v0.5`、`projectPath: .`、`args: --verbose --target x86_64-pc-windows-msvc --bundles msi ...` 调用同一 Tauri CLI 配置，理论同路径生效；但未 push、未触发远端 runner，远端结果仍归 U13/U5 阻塞，不宣称远端已验证。
- **Q22 代码签名方案（明确执行路径，当前仍跟踪）**：
  1. 取得 Windows Authenticode 证书（OV/EV 或 Azure Trusted Signing），PFX 与口令/云签名凭据存入 GitHub Actions secrets（或签名服务受控凭据），不入仓库；
  2. CI 在构建前导入证书，Tauri v2 `bundle.windows` 配置 `certificateThumbprint` + `digestAlgorithm: "sha256"` + `timestampUrl`（RFC3161 服务并置 `tsp: true`），或改用 `signCommand`（`%1` 占位符调用 `signtool` / 云签名 CLI）；MSI 与 `Lap.exe` 在同一构建步骤签名，之后再执行 `make_portable_windows.ps1` 打包便携目录，确保便携包内 `Lap.exe` 同样已签名；
  3. 发布门禁：对 `target/release/Lap.exe`、MSI、便携目录 `Lap.exe` 逐一执行 `Get-AuthenticodeSignature` / `signtool verify /pa /v` 并记录证书指纹；校验失败则阻断上传；
  4. 本机无签名证书，当前三件产物均 `NotSigned`；此项不阻塞本地试验验收，公开分发前必须完成（U15 跟踪）。

### 13.7.5 U9：Q19 MSI 安装模式决策

- **决策**：保留 Tauri 默认 **per-machine**（所有用户）安装模式；在 `README.md` 的 Windows 两种形态处明确：MSI 默认按“所有用户”安装，**需要管理员权限（触发 UAC）**，无管理员权限请使用免安装绿色包；同步注明绿色包解压即用、与安装版共用 `%LOCALAPPDATA%\com.julyx10.lap`。
- **理由**：实验版保持单一安装/升级/卸载路径，已有 §13.5.3 的受控 `ALLUSERS=2 MSIINSTALLPERUSER=1` 安装/卸载实测作为无管理员应急路径；正式增加 per-user 安装器需额外处理升级/卸载作用域矩阵，超出本轮文档收口范围。未重复执行安装/卸载实测，沿用 §13.5.3 证据。

### 13.7.6 U10：Q20 关闭（测试方法误判，无代码缺陷）

- **定位**：点击“设置”会创建**独立 Settings WebView 窗口**（CDP 新 target，URL 以 `/settings` 结尾），旧验收脚本只轮询主页面 DOM，因此把“主页面不出现设置内容”误判为切换延迟。
- **实测**：真实点击后 **277 ms** 出现 `/settings` target，`/settings` 内容 **3–4 ms** 即 ready，无 JS 异常；无需修改产品代码。证据脚本 `%TEMP%\lap-u2\q20-check.mjs` 与截图 `settings-final.png`/`settings-page.png`。Q20 关闭。

### 13.7.7 U11：缓存位置切换与 10k 旧碎片迁移实测

**一、真实 UI 缓存位置切换（隔离 debug profile，100 张/100 缩略图）**

- 通过真实 Settings UI（高级 → 更改缓存位置 → 原生选择 `C:\Users\Admin\AppData\Local\Temp\lap-u11-target` → 开始迁移）完成切换：`thumbnail_cache_dir` 写入 `\\?\C:\Users\Admin\AppData\Local\Temp\lap-u11-target\lap-thumbnail-cache`，UI 显示新路径；
- 旧位置 `%LOCALAPPDATA%\com.julyx10.lap.debug\thumbstore` shard 文件 **0** 个；新位置 30 个 shard 文件共 **100 行 / 100 distinct keys / missing=0 / extra=0**；迁移成功提示出现，无错误。测试后该临时 debug profile 与目标目录已清理（未改真实 profile）。

**二、10k 旧碎片迁移耗时与持锁（正式 release 构建，隔离 profile）**

- **夹具**：备份真实 profile 后构造隔离 profile：复制 `default.db` 裁剪为 **10,000** 个唯一 `thumb_key`（`thumb_size=512`、`thumb_data=NULL`），在默认缓存根下生成 `<profile>\default\13\<prefix>\<key>.jpg` **10,000** 个旧碎片（每文件 24,576 B，合计 **245,760,000 B / 234.4 MB**；写入耗时 5.26 s）。`thumbnail_cache_dir` 置空以使用默认缓存根。
- **启动维护日志（release `Lap.exe`，`lap.log`）**：
  - 22:22:54.080 进度 2,000（2,000 migrated / 0 failed）
  - 22:22:57.053 进度 4,000；22:22:59.541 进度 6,000；22:23:02.238 进度 8,000
  - 22:23:04.503 进度 10,000；22:23:04.505 `Migrated 10000 legacy thumbnail fragments (234.4 MB) into sharded store; 0 failed`
  - 2,000→10,000（8,000 文件）耗时 **10.425 s**，约 **1.30 ms/文件**；据此 10k 迁移主体约 **13.0 s**；进程启动到迁移完成日志 **15.666 s**（含应用启动、`create_db`、`migrate_thumbs_to_store` 扫描）。日志无 VACUUM 记录。
- **持锁期间并发延迟**：页面 internals 就绪后（启动后约 1.6 s）立即调用 `get_album_visible_counts(13)`（Rust 侧 `with_current_library` 需 `FILE_REFRESH_LIBRARY_LOCK` 读锁）：耗时 **14,281 ms** 才返回（当时维护线程持有写锁）；维护结束空闲后同命令耗时 **199 ms**（约 72×）。`switch_library` 在维护结束后的第一次调用耗时 1,430 ms；稍后基线调用耗时 8,335 ms 受后台文件夹 mtime 同步干扰，不用于判定锁等待；本轮未单独在持锁窗口优先发起写锁命令或完整扫描命令的端到端计时，扫描/导入路径共用同一读写锁，其延迟按锁语义可预期，但不伪造额外实测数字。
- **迁移正确性**：旧碎片目录剩余文件 **0**；shard 32 个文件，`thumbs` 合计 **10,044 行 / 10,044 distinct keys**（原 10,000 个 key 全部存在，missing=0、extra=0），数据合计 247,151,026 B。
- **夹具说明**：因裁剪后的测试目录库仍保留相册 13 指向真实 `D:\hegre-archives`，维护锁释放后启动后台文件夹 mtime 同步恢复并新增了 925 个 afiles / 44 个缩略图（`afiles 10,000→10,925`、`athumbs 10,000→10,044`），不影响原 10k 碎片迁移正确性（旧碎片 0 剩余、原 key 全部在 shard）；该后台同步同时解释了基线 `switch_library` 8,335 ms 的波动来源。
- **关闭与恢复**：`WM_CLOSE` 优雅退出 exit code **0**；测试 profile 已删除，真实 profile 从备份恢复并验证 **77,131,776 B / mtime 2026-12-16 21:23:33 / afiles=24,776 / athumbs=24,775 / user_version=32**，备份目录已清除、无 Lap 进程残留。
- **证据**：`%TEMP%\lap-u2\u11-10k-result.json`、`u11-lock-result.json`、`u11-10k-lap.log`、`prepare_u11_profile.py`、`run_u11_10k.py`、`u11-lock-probe.mjs`。

### 13.7.8 U12 / U14 / U15 与遗留边界

- **U12（P3 可选）**：未做结构拆分，未改动 `t_sqlite/file.rs` 等大文件。
- **U14（跟踪）**：无依赖变更，`cargo audit` 仍沿用 0 vulnerabilities / 4 warnings（chrono/paste/proc-macro-error/glib）；Q17 迁移 32 孤儿 shard 继续沿用 `clean_unused_cache` 路径，未立项。
- **U15（跟踪）**：Q22 签名方案见 §13.7.4；当前仍无证书，发布产物为 `NotSigned`。
- **遗留边界（不冒充完成）**：① `C:\Program Files\LAP Performance Experiment` 安装仍为修复前旧包，需管理员 UAC 执行新 MSI 升级（或使用新便携包）；② 远端 CI `release.yml` 同路径验证仍阻塞于 U13/U5（未 push）；③ U11 未单独做写锁命令/完整扫描命令端到端计时，未测 100k 碎片（计划允许资源不足仅做 10k）；④ U2-rem 未选。

---

## 13.8 第十七轮审计更新与下一步修复计划（2026-12-16）

### 13.8.1 当前状态摘要

- **代码/文档基线**：`7376d9e6 fix(build): resolve beforeBuildCommand cwd via Tauri object form (Q18)`、`6d8a5746 docs(readme): clarify MSI per-machine admin requirement and portable alternative (Q19)`、`786b4cde docs(audit): record round-16 execution for U7-U11 and tracking items`；仅本地提交，未 push。
- **本轮已运行验证**：`cargo test --lib -- --test-threads=1` **525 passed / 0 failed / 11 ignored**（30.74 s）；`cargo clippy --all-targets -- -D warnings` exit 0；仅配置/文档改动，unwrap 166、危险 cast 98（21/33/44）、audit 0 vulnerabilities / 4 warnings、tree 329 沿用上轮基线。
- **最新交付物（§13.7.2，基于单命令 `cargo tauri build --bundles msi`）**：
  - `src-tauri/target/release/Lap.exe`：78,039,040 B，SHA-256 `F81CC7325D81856B7334E9C0BBBD2B0BFC12905CC5D5D886998603BFFD778A04`；
  - MSI：250,331,136 B，SHA-256 `6768D1713745B355379066AA2BAAD33D9097F6001352E9C0E8EB2FF7A5125EF0`；
  - 便携 ZIP：250,144,532 B，SHA-256 `2B7F712F113F35C30BFB43DF8A5CF5CA9381D5667274ACEE395846E0CC4B9A23`；
  - EXE/MSI 均 `NotSigned`（Q22 未关闭）。
- **已关闭/决策项**：Q18（`7376d9e6`，并补充从仓库根执行 `cargo tauri build --debug --no-bundle` 已看到 `beforeBuildCommand` 成功执行 `pnpm build`/Vite 输出；该次因管道截断未完成编译，完整 release 构建仍以 §13.7.4 的 src-tauri 运行结果为准）；Q19（README 明确 per-machine 需管理员权限 + 便携包替代，`6d8a5746`）；Q20（误报关闭，设置是独立 WebView）；Q21（`7f3ed7c4` CSP 修复）。
- **仍开放的验证/工程项**：U7 安装态升级与 RAW 格式真机覆盖、U11 缓存迁移异常路径与更直接持锁/扫描计时、U2-rem 最终构建性能与强弱杀一致性、Q22 代码签名、Q23 本地 dev 命令入口不一致（本轮新发现）、U12 可选结构拆分、U13 远端 CI（阻塞）、U14/U15 跟踪。
- **真实环境状态**：真实 profile 已恢复为原始备份（`libraries\default.db` 77,131,776 B / 2026-12-16 21:23:33，`afiles=24,776`、`athumbs=24,775`、`user_version=32`）；无残留 Lap 进程；真实 `%LOCALAPPDATA%\com.julyx10.lap` 未处于测试修改状态。

### 13.8.2 本轮复核新增/升级的风险

| 编号 | 级别 | 发现与影响 | 证据/现状 | 处置 |
| --- | --- | --- | --- | --- |
| Q23 | ✅ 已修复（`68e85ee9`，见 §13.9） | `beforeDevCommand` 曾是字符串 `pnpm --dir ../src-vite dev`，与 Q18 修复前的路径假设相同；从 `src-tauri` 目录调用 `cargo tauri dev` 时 Tauri CLI 解析 `dirs.frontend` 回退到仓库根，再执行 `pnpm --dir ../src-vite` 会解析到不存在的 `Desktop\src-vite` | 已改为对象形式 `{ "script": "pnpm dev", "cwd": "../src-vite" }`；备份 `.debug` profile 后实跑仓库根与 `src-tauri` 两个入口的 `cargo tauri dev --no-watch`：均出现 `Running BeforeDevCommand (pnpm dev)`、Vite ready、调试应用进程启动，无 `canonicalizing` 错误；测试后 `.debug` 已恢复备份。仅影响本地开发，已发布产物未改 | 已关闭 |
| Q24 | 🟡（验证缺口） | U7 未在真实安装态（`Program Files`）升级验证，且 Quick View 实测仅覆盖 `001.JPG` 等 JPG，未覆盖 RAW 原始格式 | §13.7.3：非提权不能覆盖 `Program Files`，旧 exe 仍为 `3F0D4AE8…`；本轮真实图库验证为便携包 + JPG | U16 补安装态管理员升级/隔离安装验证与 RAW 格式双键检查；用户现场升级前不得改动旧安装 |
| Q25 | ✅ 已补齐（U19，见 §13.9） | U11 缓存位置切换只完成正常路径（100 张），未覆盖取消迁移、目标不可用提示、恢复默认位置与旧根清理；10k 碎片未做持锁窗口内写锁命令/完整扫描命令端到端计时；测试夹具因相册路径指向真实库，锁释放后后台文件夹 mtime 同步新增 44 缩略图造成基线波动 | §13.9 已用隔离调试 profile（5,000 文件 + 可读 shard）完成中途取消（进度 285 取消）、目标不可用提示、正常迁移与恢复默认、旧根清理与新根 shard 可读；用相册路径指向隔离不存在目录的干净夹具重测 10k 碎片（0 failed、0 残留、10,000/10,000 key 一致）并在持锁窗口直接测量写锁/读锁/导入命令约 8.2 s（空闲 1–3 ms） | 已关闭；100k 未测，不做外推 |
| Q26 | 🟡（验证缺口） | U2-rem 仍未在最终构建（新 exe `F81CC732…`）上重跑 `3×1000` CLI 性能/二次扫描基线，也未完成正式构建下强杀 vs 优雅关闭的 `athumbs.thumb_key`/shard 行一致性对比 | §13.5.3 与 §11.5 仍为修复前/上一构建数据；本轮未选 U2-rem | U17 在隔离 profile/库副本补齐并记录最终构建 hash 与原始数据；不触碰真实 profile |
| Q22 | 🟡 | 发布产物仍未做 Authenticode 代码签名 | §13.7.2：新 EXE/MSI `Get-AuthenticodeSignature` 均为 `NotSigned`；签名方案已在 §13.7.4 写明但未落地 | U20 在取得证书/CI 凭据后按方案实施；无凭据前阻断上传公开分发，不伪造签名结果 |
| Q17 | 🟢（记录） | 迁移 32 后旧碰撞 key 的孤儿子 shard 行仍依赖 `clean_unused_cache` 清理 | 未变化；无新增空间反馈 | 继续跟踪，不预改逻辑 |
| U13/U5 | ⛔（阻塞） | 远端 CI/发布与 `release.yml` 同路径实测需要维护者 push/runner | 本轮仅本地提交未 push | 保持阻塞；push 后按 U13 执行 |

### 13.8.3 下一步修复计划（按优先级）

| 编号 | 优先级 | 对应问题 | 工作内容 | 验收标准 |
| --- | --- | --- | --- | --- |
| U16 | **P1** | Q24 / U7 安装态与 RAW 覆盖 | 退出旧版后以管理员权限运行新 MSI 升级本机 `Program Files\LAP Performance Experiment`（或先备份 profile 后用隔离安装目录/新 MSI per-user 覆盖验收）；核对安装态 `Lap.exe` 为 `F81CC732…` 对应新包；在真实图库 `D:\hegre-archives` 至少覆盖 1 张 JPG 与 1 张 RAW 原始格式，双击打开 Quick View、放大、下一张、关闭返回 | 安装态 `Program Files\...\Lap.exe` 大小/hash 更新；JPG 与 RAW 均能显示原图且无“加载照片失败”；无新增控制台/崩溃错误；旧 profile/图库数据不变；未能提权时记录为待用户执行并保持不冒充 |
| U17 | **P1** | Q26 / U2-rem 最终构建性能与一致性 | 在隔离 profile 下用当前 release 构建（`F81CC732…`）按 `D:\hegre-archives` 固定 seed 重跑 `3×1000`（walk/catalog/thumbnail/embedding/二次扫描与峰值内存）；用 4 文件小样本补做正式构建下优雅关闭 vs 强杀的 `athumbs.thumb_key`/shard missing/extra 一致性对比；先备份 profile 与库副本 | 记录构建 SHA-256、seed、4 项耗时、峰值内存、二次扫描 `tasks_scheduled=0`、强弱杀一致性；与 §11.5 旧基线如实对比；不触碰真实 profile，不补 15 万张；不把旧数据冒充最终构建结论 |
| U18 | **P2** | Q23 / 本地 dev 入口 | 将 `src-tauri/tauri.conf.json` 的 `beforeDevCommand` 改为对象形式 `{ "script": "pnpm dev", "cwd": "../src-vite" }`（与 Q18 一致）；确认从仓库根与 `src-tauri` 目录调用的 hook cwd；在备份 `.debug` profile 后做有限时间 `cargo tauri dev` 启动冒烟并优雅关闭（或在不启动行情下验证 CLI 解析并记录） | 两种入口下 `beforeDevCommand` 均能启动 Vite dev server，无 `canonicalizing --dir` 错误；dev 实例退出后 `.debug` profile 已恢复备份；`cargo test`/clippy 门禁不退化；不改变生产构建/业务行为 |
| U19 | **P2** | Q25 / U11 剩余边界 | 隔离 debug profile：补做缓存迁移取消（中途取消无残留/流可用）、目标不可用错误提示、恢复默认缓存位置、旧根清理与新根 shard 可读；重做 10k 旧碎片测试夹具（相册路径改为隔离临时目录，避免后台 mtime 同步污染），在迁移持锁窗口优先发起写锁命令与完整扫描/导入命令并记录端到端延迟；条件允许时补 100k | 记录取消/不可用/恢复默认的 UI 与磁盘/shard 结果；10k 迁移耗时、持锁期间读写命令延迟、日志条数、0 failed、旧碎片 0 剩余、全部 key 在 shard；真实 profile 备份/恢复校验一致；不伪造未测数字 |
| U20 | **P2（公开分发前）** | Q22 / U15 代码签名 | 取得 OV/EV 或 Azure Trusted Signing 凭据并配置 CI secrets；按 §13.7.4 在 Tauri `bundle.windows` 配置证书指纹/时间戳或 `signCommand`；确保 MSI 与便携目录 `Lap.exe` 均签名；构建后对三者执行 `Get-AuthenticodeSignature`/`signtool verify /pa /v` | 发布 EXE/MSI/便携 EXE 签名有效、证书指纹与时间戳记录在报告；无凭据前不伪报已签名；本地试验版可继续未签名但公开分发前阻断 |
| U21 | **P3 可选** | U12 结构债 | 独立重构批次机械拆分 `t_sqlite/file.rs` 等大文件，逐模块跑全量门禁；不与功能修复混提交 | 测试数只增不减（≥525）、clippy 0、unwrap 166、cast 98、行为不变；无收益则维持不拆分 |
| U13 | **阻塞** | U5/Q11/M5 远端 CI/发布 | 维护者 push 后触发 `dependency-watch.yml`、`pr-build.yml`、`fuzz-nightly.yml`、`release.yml` draft 预演；核对 Linux `cargo tree -d` 与 329 基线；验证 Q18 的 `beforeBuildCommand` 在 CI 同路径可用；执行 Linux/macOS `scripts/tests` | workflow 绿色或问题记录并修复；远端结果回填报告；无结果前不宣称通过 |
| U14 | **跟踪** | U6/Q12/M6 与 Q17 | 持续跟踪 `chrono`/`paste`/`proc-macro-error`/`glib` 4 条审计 warning；Q17 孤儿 shard 继续走 `clean_unused_cache`，有真实空间反馈再立项 | audit 保持 0 vulnerabilities / 4 warnings；任何替换有决策与门禁证据 |
| U15 | **跟踪** | Q22 | 与 U20 配合推进签名证书与 CI 落地方案 | 同 U20 验收；未取得证书前保持 `NotSigned` 事实记录 |

### 13.8.4 执行顺序、验收命令与边界

- **建议顺序**：U16（先闭环真机安装态与 RAW）→ U17（最终构建性能/强杀一致性）→ U18（修 Q23 本地 dev 入口）→ U19（U11 异常路径与干净持锁计时）→ U20（证书就绪后签名落地）→ U21（可选）→ U13（维护者 push 后 CI）；U14/U15 持续跟踪。
- **当前门禁基线**：`cargo test --lib -- --test-threads=1` **525 passed / 0 failed / 11 ignored**；clippy 0；unwrap 166≤166；危险 cast 98（21/33/44）；audit 0 vulnerabilities / 4 warnings；tree 329=基线；Rust 67 文件 / 73,202 行；发布产物 SHA-256 见 §13.7.2。
- **每次代码改动后必跑**：
  - `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1; cargo test --lib -- --test-threads=1`（≥525，只增不减）；
  - `cargo clippy --all-targets -- -D warnings`（0）；
  - `python ..\scripts\count_unwraps.py --check`（166 ≤ 166）；
  - `cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery > $env:TEMP\lap_pedantic.json` + `python ..\scripts\count_casts.py $env:TEMP\lap_pedantic.json`（21/33/44，危险 cast 98）；
  - `cargo audit --no-fetch`（0 vulnerabilities / 4 warnings）；`cargo tree -d --prefix none --format "{p}" --color never` 去重后与 329 条基线一致；
  - 如触及前端：补跑 typecheck×3 / `test:component` / `test:all` / `test:locales` / `test:browser` / `build`；如触及 `tauri.conf.json` CSP：确认 `t_http::tests::csp_allows_original_media_loopback_images` 通过；如改 `beforeDevCommand`：按 U18 验证 dev hook。
- **执行边界**：只改 `C:\Users\Admin\Desktop\lap-dev`，只本地 commit 不 push；真实 profile `%LOCALAPPDATA%\com.julyx10.lap` 与 `.debug` profile 在任何测试前同盘备份/隔离、测试后恢复并校验大小/mtime/行数；不新增 AB 开关/双写/回退兼容层；不以单测小样本或未实测数据冒充真机/最终构建结论；未获管理员权限不伪装完成 `Program Files` 安装态升级。

---

## 13.9 第十八轮执行记录：U18 / U19（2026-12-16）

### 13.9.1 本轮改动、提交与门禁

- **代码提交**：`68e85ee9 fix(build): use object form for beforeDevCommand cwd (Q23)`；仅改 `src-tauri/tauri.conf.json`：
  ```json
  "beforeDevCommand": { "script": "pnpm dev", "cwd": "../src-vite" }
  ```
- **门禁复跑**：`cargo test --lib -- --test-threads=1` **525 passed / 0 failed / 11 ignored**；`cargo clippy --all-targets -- -D warnings` **exit 0**。本轮未改 Rust/前端业务代码及依赖，unwrap 166、危险 cast 98（21/33/44）、audit 0 vulnerabilities / 4 warnings、tree 329 沿用上轮基线。
- **产物状态**：本轮未重建正式 MSI/便携包；§13.7.2 的 EXE/MSI/ZIP 及 SHA-256 仍是当前发布候选。Q23 仅影响本地 `cargo tauri dev` 的 hook 工作目录，不改变运行时行为；真实 profile 与 `.debug` profile 均已恢复，无残留 Lap 进程。

### 13.9.2 U18：Q23 修复与双入口 dev 验证

- **实测方法**：先备份 `.debug` profile 到 `%TEMP%\lap-u18-debug-backup`，用 `.tools` 的 `cargo`/`pnpm` 分别从 `C:\Users\Admin\Desktop\lap-dev\src-tauri` 与仓库根目录执行 `cargo tauri dev --no-watch`，等待 Vite 与调试应用进程启动后优雅关闭，并恢复 `.debug` 备份。
- **结果**：
  - `src-tauri` 入口：出现 `Running BeforeDevCommand (pnpm dev)`，Vite `ready in 977 ms`（`http://localhost:3580/`），调试 `Lap.exe` 进程启动并输出 `Finished dev profile`，无 `canonicalizing --dir` 错误；
  - 仓库根入口：同样出现 `Running BeforeDevCommand (pnpm dev)`、Vite ready、调试应用启动，`Finished dev profile`，耗时约 13.4 s（增量构建），无 `canonicalizing` 错误；
  - 两轮测试结束后 `.debug` profile 均恢复原备份（测试期间的新迁移/缓存写入已丢弃），无残留 Lap 进程，端口 3580/9223 均无监听。

### 13.9.3 U19 一：真实 UI 缓存位置迁移异常路径与旧根清理

- **隔离调试夹具**（`%LOCALAPPDATA%\com.julyx10.lap.debug`，测试前原 profile 备份到 `%TEMP%\lap-u19-debug-backup`）：
  - 空目录库 `default.db`，`thumbnail_cache_dir = null`；
  - 合成相册缓存树 `default/1/<2位>/fXXXXX.bin` **5,000 个文件 × 64 KiB = 327,680,000 B（312.5 MiB）**；
  - 合成可读 shard `thumbstore/default/thumb-00.db`（2 行：`lap-u19-key-1`、`lap-u19-key-2`）；
  - 托管文件合计 **5,001**（`fixture-manifest.json`），写入夹具耗时 5.95 s。
- **中途取消**：通过真实 Settings UI（高级 → 更改 → 原生文件夹选择器选择隔离目标目录 → 开始）迁移，在进度 **285 / 5,001**、点击开始后 **471 ms** 点击“取消”；UI 在 1,904 ms 时显示“已取消，原缓存已保留。”并出现关闭按钮。验证：配置仍为 `thumbnail_cache_dir = null`；目标 `lap-thumbnail-cache` 下 **0 文件 / 0 B / 无 `.lap-*` 迁移临时文件**（已回滚清理）；源 `default/` 仍有 **5,000 文件 / 327,680,000 B**；源 `thumbstore/default/thumb-00.db` 可读且 **2 行**（缓存读路径未破坏）。
- **目标不可用错误提示**：选中目标文件夹后在点击“开始”前删除该目录；点击开始后 **61 ms** 内在对话框 `role=alert` 显示 **`Cache destination unavailable: 系统找不到指定的文件。 (os error 2)`**，对话框保持打开；配置仍为 `null`、源文件与 shard 保持完整。
- **正常迁移到自定义位置**：目标为 `%TEMP%\lap-u19\target-ok`（空）；成功耗时 **8,994 ms**，提示“缩略图缓存位置已更改”，位置显示为 `\\?\C:\Users\Admin\AppData\Local\Temp\lap-u19\target-ok\lap-thumbnail-cache`。验证：
  - 新根 `lap-thumbnail-cache/default` **5,000 文件**、`thumbstore/default/thumb-00.db` **1 文件 / 2 行**，全部 **5,001** 文件迁移到位，无 `.lap-*` 残留；
  - 新根 shard SQLite 可读，key 为 `lap-u19-key-1`、`lap-u19-key-2`，行数 2；
  - 旧默认根 `debug/default` 与 `debug/thumbstore` 均已不存在（旧根清理完成）。
- **恢复默认位置**：点击“恢复默认位置”并确认开始，成功耗时 **9,059 ms**，提示“缩略图缓存位置已更改”，UI 位置显示“系统默认”。验证：
  - 配置恢复 `thumbnail_cache_dir = null`；
  - 默认根 `debug/default` **5,000 文件**、`debug/thumbstore/default/thumb-00.db` **1 文件 / 2 行**，shard 可读且 keys 一致；
  - 旧自定义根 `target-ok/lap-thumbnail-cache` **0 文件 / 无迁移残留**（目录树已清理）。
- **证据**：`%TEMP%\lap-u19\fixture-manifest.json`、`cancel.png` 及 `u19_setup_debug.py`、`u19_open_settings.mjs`、`u19_cancel_test.mjs`、`u19_cancel2.mjs`、`u19_target_missing.mjs`、`u19_normal_migrate.mjs`、`u19_restore_default.mjs`、`pick_folder_generic.py`、`check_fs.py`、`check_after.py`、`check_restored.py`。

### 13.9.4 U19 二：干净隔离夹具重测 10k 旧碎片迁移与持锁命令计时

- **测试对象**：§13.7.2 release `src-tauri/target/release/Lap.exe`，大小 **78,039,040 B**，SHA-256 **`F81CC7325D81856B7334E9C0BBBD2B0BFC12905CC5D5D886998603BFFD778A04`**。
- **干净夹具**（真实 profile 先整体备份到 `%TEMP%\lap-u19-real-backup` 后构造，测试后恢复）：
  - 目录库裁剪为 `afiles=10,000`、`athumbs=10,000`、`distinct thumb_key=10,000`；删除 `afolders`；相册路径改为隔离且**不存在**的 `C:\Users\Admin\AppData\Local\Temp\lap-u19\missing-album`（避免后台文件夹 mtime 同步扫描真实图库造成污染）；
  - 在默认缓存根生成 `default/13/<前缀>/<key>.jpg` **10,000** 个旧碎片，每文件 24,576 B，共 **245,760,000 B（234.4 MiB）**，写入耗时 4.95 s；
  - 配置 `thumbnail_cache_dir = null`。
- **启动迁移日志**（`%TEMP%\lap-u19\10k-lap.log`，`lap.log` 原文时间）：
  - 23:00:57.324 进度 2,000；23:00:59.677 进度 4,000；23:01:01.632 进度 6,000；23:01:03.719 进度 8,000；23:01:05.573 进度 10,000（均 0 failed）；
  - 23:01:05.575 `Migrated 10000 legacy thumbnail fragments (234.4 MB) into sharded store; 0 failed`；
  - 2,000→10,000（8,000 文件）耗时 **8.251 s（约 1.03 ms/文件）**；进程 spawn → 迁移完成 **11.921 s**；`Catalog holds/VACUUM/Skipping catalog` 行 **0 条**（本轮无 VACUUM 持锁阶段）。
- **持锁窗口并发命令**（页面 internals 1.275 s ready，3.608 s 看到进度 2,000 信号后并发发起；与日志剩余迁移时间一致）：
  - `remove_library`（直接获取 `FILE_REFRESH_LIBRARY_LOCK.write()`；传不存在库 id）：**8,210.5 ms**，返回预期错误 `Cannot remove the last library`（写锁在业务校验前已竞争等待）；
  - `get_album_visible_counts`（`with_current_library` 读锁）：**8,215.9 ms**，返回 `{}`（隔离相册路径不可访问，但锁等待已完整发生）；
  - `import_file`（不存在的隔离路径，读锁 + 导入校验）：**8,210.1 ms**，返回 `系统找不到指定的文件。 (os error 2)`；
  - `begin_file_refresh_batch`（读锁）：**8,209.5 ms**，返回 batchId `1`，随后 `end_file_refresh_batch` 关闭。
  - **空闲基线**（迁移结束后两轮）：`remove_library` 2.9 ms / 2.2 ms；`get_album_visible_counts` 1.9 ms / 2.1 ms；`import_file` 1.4 ms / 1.6 ms；`begin_file_refresh_batch` 1.3 ms / 1.1 ms。持锁窗口约为空闲的 **8.2 s vs 1–3 ms**（约 3 个数量级），说明写迁移期间读写命令均需等待迁移锁释放。
- **迁移后校验**：旧碎片目录剩余 **0 文件**；`thumbstore/default` 共 **32 个 shard 文件**、`thumbs` 共 **10,000 行 / 10,000 distinct keys**、tier 分布 `{"512": 10000}`；原 10,000 个 key **missing=0 / extra=0**；目录库保持 `afiles=10,000`、`athumbs=10,000`（无后台同步新增）；`WM_CLOSE` 退出 **exit code 0**。
- **真实 profile 恢复**：删除测试 profile 并把备份改回 `%LOCALAPPDATA%\com.julyx10.lap`；校验 `libraries\default.db` **77,131,776 B / mtime 2026-12-16 21:23:33 / afiles=24,776 / athumbs=24,775 / user_version=32**，备份目录不存在，无 Lap 进程残留。
- **证据**：`%TEMP%\lap-u19\10k-result.json`、`10k-meta.json`、`10k-lap.log`、`u19_setup_10k.py`、`run_u19_10k.py`、`u19_lock_probe.mjs`。

### 13.9.5 本轮关闭与剩余边界

- **本轮关闭**：Q23（U18，`68e85ee9`）、Q25（U19，U11 剩余异常路径与干净夹具/直接持锁计时）。
- **仍开放（不冒充完成）**：
  - **U16/Q24**：管理员升级安装态 `Program Files` 与真实图库 RAW 原始格式 Quick View 覆盖未做；
  - **U17/Q26**：最终 release 构建下 `3×1000` 性能与强杀/优雅关闭一致性未重跑；
  - **U20/Q22**：证书与 CI 签名未落地，产物仍 `NotSigned`；
  - **U13/U5**：未 push，远端 CI/`release.yml` 验证仍阻塞；
  - **U21（P3 可选）**：结构拆分未做；**U14/U15**：4 条 audit warning、Q17 孤儿 shard 继续跟踪。
  - **U19 未覆盖**：未做 100k 旧碎片（本轮按计划以 10k 实测，不做外推）；未单独测 `index_album` 后台完整扫描的端到端锁等待（已直接测量同读/写锁的 `import_file`、`get_album_visible_counts`、`begin_file_refresh_batch`、`remove_library`）。

---

## 13.10 第十九轮审计复核与下一步修复计划（2026-12-17）

### 13.10.1 当前状态基线（本轮仅复核与更新文档，未改业务代码、未触碰真实 profile）

- **代码/文档基线**：代码提交 `68e85ee9 fix(build): use object form for beforeDevCommand cwd (Q23)`，最新文档提交 `0d680003 docs(audit): record round-18 execution for U18 and U19`；仅本地提交，未 push；版本号 `0.0.4`，正式 identifier `com.julyx10.lap`。
- **门禁基线（§13.9 复跑）**：`cargo test --lib -- --test-threads=1` **525 passed / 0 failed / 11 ignored**；`cargo clippy --all-targets -- -D warnings` **exit 0**；unwrap 166 ≤ 166；危险 cast 98（21/33/44）；audit 0 vulnerabilities / 4 warnings；tree 329=基线；Rust 67 文件 / 73,202 行。
- **发布候选产物（§13.7.2，Q23 后未重建）**：
  - `src-tauri/target/release/Lap.exe`：78,039,040 B，SHA-256 `F81CC7325D81856B7334E9C0BBBD2B0BFC12905CC5D5D886998603BFFD778A04`；
  - MSI：250,331,136 B，SHA-256 `6768D1713745B355379066AA2BAAD33D9097F6001352E9C0E8EB2FF7A5125EF0`；
  - 便携 ZIP：250,144,532 B，SHA-256 `2B7F712F113F35C30BFB43DF8A5CF5CA9381D5667274ACEE395846E0CC4B9A23`；
  - EXE 与 MSI 均为 `NotSigned`（Q22 未关闭）；Q23 仅修改本地 dev hook，未影响产物运行时行为。
- **已完成/关闭**：Q18（`7376d9e6`，单命令 release 构建实测）、Q19（`6d8a5746`，README 管理员权限与便携包说明）、Q20（误报关闭）、Q21（`7f3ed7c4`，CSP 修复）、Q23（`68e85ee9`，双入口 dev 实测）、Q25（§13.9，U19 缓存迁移异常路径与干净夹具/持锁计时）。U7/U8/U9/U10/U11、U18/U19 已执行并记录。
- **真实环境状态**：真实 profile 已恢复原始备份（`libraries\default.db` 77,131,776 B / 2026-12-16 21:23:33 / `afiles=24,776` / `athumbs=24,775` / `user_version=32`）；`.debug` profile 已恢复备份；无残留 Lap 进程。
- **本轮复核结论**：未发现新的 P0/P1 代码缺陷。当前剩余项集中在**真机/安装态验证缺口**（Q24、Q26）、**发布治理**（Q22 签名、U13 远端 CI）与**可选/跟踪项**（U21、U14/U15）。

### 13.10.2 剩余风险与验证缺口复核

| 编号 | 级别 | 剩余风险 / 缺口 | 当前证据 | 下一步动作 |
| --- | --- | --- | --- | --- |
| Q24 | 🟡（验证缺口） | 未在真实安装态（`Program Files\LAP Performance Experiment`）升级验证，也未覆盖 RAW 原始格式的 Quick View 打开/放大/切换/关闭；当前旧安装仍为修复前旧 exe | §13.7.3：非提权会话无法覆盖 Program Files，旧 exe 仍为 `3F0D4AE8…`；真机验证使用的是便携包 + JPG | U16：管理员升级/隔离安装验收 + JPG/RAW 双格式真机验证 |
| Q26 | 🟡（验证缺口） | 最终 release 构建（`F81CC732…`）下尚未按固定 seed 重跑 `3×1000` 性能与二次扫描，也未补正式构建下优雅关闭 vs 强杀的缩略图 key/shard 一致性对比 | §13.5.3/§11.5 仍为旧构建数据；本轮未选 U2-rem | U17：隔离 profile + 固定 seed 重跑并记录构建 hash、耗时、峰值内存与强弱杀一致性 |
| Q22 | 🟡（公开分发前） | 发布产物未做 Authenticode 代码签名 | §13.7.2：EXE/MSI `Get-AuthenticodeSignature` 均 `NotSigned`；§13.7.4 已有方案但未落地 | U20：取得证书/CI 凭据后按 Tauri `bundle.windows`/`signCommand` 落地，并对 EXE/MSI/便携 EXE 校验指纹 |
| Q17 | 🟢（记录） | 迁移 32 后旧碰撞 key 的孤儿子 shard 行仍依赖 `clean_unused_cache` 清理，无新增空间问题反馈 | §13.7.8：未变化 | 继续跟踪；如有真实空间反馈再单独立项 |
| Q25-rem | 🟢（已接受边界） | U19 未测 100k 旧碎片；未单独测 `index_album` 后台完整扫描的端到端锁等待（已直接测写锁/读锁/导入/刷新批次命令） | §13.9.5 已明确记录，不冒充完成 | 不主动重开；仅在性能回归或明确需求时补测（100k 不用小样本外推） |
| U13/U5 | ⛔（阻塞） | 远端 CI/发布与 `release.yml` 同路径验证需要维护者 push 与 runner | 本轮仅本地提交未 push；Q18/Q23 本地已实测 | 维护者 push 后执行 U13；无结果前不宣称远端通过 |
| U21 / U14 / U15 | 🟢（可选/跟踪） | 大文件结构拆分未做；4 条上游 audit warning（chrono/paste/proc-macro-error/glib）与代码签名治理持续存在 | 无依赖变更，audit 保持 0 vulnerabilities / 4 warnings | U21 独立重构批次；U14/U15 持续跟踪并与 U20 联动 |

### 13.10.3 下一步修复计划（按优先级）

| 编号 | 优先级 | 对应问题 | 工作内容 | 验收标准 |
| --- | --- | --- | --- | --- |
| U16 | **P1** | Q24 / U7 安装态与 RAW 覆盖 | 退出旧版后以管理员权限（UAC）用新 MSI 升级本机 `Program Files\LAP Performance Experiment`（或先完整备份真实 profile，采用隔离安装目录/受控 per-user 覆盖验收）；核对安装态 `Lap.exe` 为 `F81CC732…` 对应新包；真实图库 `D:\hegre-archives` 至少覆盖 1 张 JPG 与 1 张 RAW，验证双击 Quick View、放大、下一张、关闭返回 | 安装态 `Program Files\...\Lap.exe` 大小/hash 更新为新包；JPG 与 RAW 均显示原图且无“加载照片失败”；无新增控制台/崩溃错误；真实 profile 与图库数据不变；未能提权时明确记录为待用户执行，不冒充完成 |
| U17 | **P1** | Q26 / U2-rem 最终构建性能与一致性 | 隔离 profile 下用当前 release 构建（`F81CC732…`）按 `D:\hegre-archives` 固定 seed 重跑 `3×1000`（walk/catalog/thumbnail/embedding/二次扫描与峰值内存）；用 4 文件小样本补做正式构建下优雅关闭 vs 强杀的 `athumbs.thumb_key`/shard missing/extra 一致性对比；先备份 profile 与库副本 | 记录构建 SHA-256、seed、4 项耗时、峰值内存、二次扫描 `tasks_scheduled=0`、强弱杀一致性；与 §11.5 旧基线如实对比；不触碰真实 profile，不补 15 万张；不把旧构建数据冒充最终构建结论 |
| U20 | **P2（公开分发前）** | Q22 / U15 代码签名 | 取得 OV/EV 或 Azure Trusted Signing 凭据并配置 CI secrets（不入仓库）；按 §13.7.4 在 Tauri `bundle.windows` 配置证书指纹/时间戳或 `signCommand`；保证 MSI 与便携目录 `Lap.exe` 均签名；构建后对三者执行 `Get-AuthenticodeSignature` / `signtool verify /pa /v` 并记录证书指纹 | 发布 EXE/MSI/便携 EXE 签名有效、指纹与时间戳记录在报告；无凭据前不伪报已签名；本地试验版可继续未签名，但公开分发前阻断 |
| U21 | **P3 可选** | U12 结构债 | 独立重构批次机械拆分 `t_sqlite/file.rs` 等大文件，逐模块跑全量门禁；不与功能修复混提交 | 测试数只增不减（≥525）、clippy 0、unwrap 166、cast 98、行为不变；无收益则维持不拆分 |
| U13 | **阻塞** | U5/Q11/M5 远端 CI/发布 | 维护者 push 后触发 `dependency-watch.yml`、`pr-build.yml`、`fuzz-nightly.yml`、`release.yml` draft 预演；核对 Linux `cargo tree -d` 与 329 基线；验证 Q18 `beforeBuildCommand` 在 CI 同路径可用；执行 Linux/macOS `scripts/tests` | workflow 绿色或问题记录并修复；远端结果回填报告；无结果前不宣称通过 |
| U14 | **跟踪** | U6/Q12/M6 与 Q17 | 持续跟踪 chrono/paste/proc-macro-error/glib 4 条审计 warning；Q17 孤儿 shard 继续走 `clean_unused_cache`，有真实空间反馈再立项 | audit 保持 0 vulnerabilities / 4 warnings；任何替换有决策与门禁证据 |
| U15 | **跟踪** | Q22 | 与 U20 配合推进签名证书与 CI 落地方案；下次正式发布前重建一次 MSI/便携包并记录新 hash | 同 U20 验收；未取得证书前保持 `NotSigned` 事实记录 |

### 13.10.4 执行顺序、门禁与边界

- **建议顺序**：U16（先闭环安装态升级与 RAW）→ U17（最终构建性能/强杀一致性）→ U20（证书就绪后落地签名与正式产物重建）→ U21（可选）→ U13（维护者 push 后 CI）；U14/U15 持续跟踪。
- **每次代码改动后必跑**：
  - `. C:\Users\Admin\Desktop\lap-dev\.tools\pcargo.ps1; cargo test --lib -- --test-threads=1`（≥525，只增不减）；
  - `cargo clippy --all-targets -- -D warnings`（0）；
  - `python ..\scripts\count_unwraps.py --check`（166 ≤ 166）；
  - `cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery > $env:TEMP\lap_pedantic.json` + `python ..\scripts\count_casts.py $env:TEMP\lap_pedantic.json`（21/33/44，危险 cast 98）；
  - `cargo audit --no-fetch`（0 vulnerabilities / 4 warnings）；`cargo tree -d --prefix none --format "{p}" --color never` 去重后与 329 条基线一致；
  - 如触及前端：补跑 typecheck×3 / `test:component` / `test:all` / `test:locales` / `test:browser` / `build`；如触及 `tauri.conf.json` CSP：确认 `t_http::tests::csp_allows_original_media_loopback_images` 通过；如改 `beforeDevCommand`：按 U18 验证仓库根与 `src-tauri` 两个入口。
- **执行边界**：只改 `C:\Users\Admin\Desktop\lap-dev`，只本地 commit 不 push；真实 profile `%LOCALAPPDATA%\com.julyx10.lap` 与 `.debug` profile 在任何测试前同盘备份/隔离、测试后恢复并校验大小/mtime/行数；不新增 AB 开关/双写/回退兼容层；不以单测小样本或未实测数据冒充真机/最终构建结论；未获管理员权限不伪装完成 `Program Files` 安装态升级。


## 14. 第十五轮审计：EP 决策链 / 设置页 / 阈值语义（2026-12-25）

> 范围：本轮未提交的改动（EP 决策链接线、设置页计算后端与阈值校准开关、`face-dump` 全量模式与数据集第二标签轴、GPU 运行期失败的 CPU 兜底）。
> 方法：独立审计（只读）逐条核对 + 自查复跑；第一轮 6 个必修项全部修复后做了第二轮复核。

### 14.1 本轮修掉的 6 个必修问题

| 编号 | 问题 | 根因 | 修法 |
|---|---|---|---|
| M1 | 决策的 30 天过期形同虚设 | 索引轮复用缓存决策时用「现在」重新盖了时间戳，决策永远不过期 | 复用时保留原始 `decided_at`，过期判断恢复有效 |
| M2 | 决策可能写着这一轮根本没用的 provider | 决策在建会话**之前**发布，worker 建会话失败回落 CPU 后决策仍写 CUDA | GPU 运行期失败时把决策改写为 CPU；页面与聚类后端随之回落 |
| M3 | 索引轮会静默改写用户设置 | 索引调用带着前端的后端参数，Rust 侧把它写回全局配置；两边不一致时还会连带清掉决策缓存 | 删掉调用参数，**AppConfig 是唯一事实来源**；设置页是唯一写入口 |
| M4 | 决策文件「后写覆盖先写」 | 启动探测与索引轮都直接 `fs::write`，偏好中途变化时旧决策会覆盖新状态 | 临时文件 + rename 原子写；进程内互斥；存前复核偏好，变了就不写 |
| M5 | 页面显示「正在用 CPU」但其实没探测过 | 状态接口在没有决策时也返回 `effective: "cpu"` | 状态带 `decided` 标志；页面在未探测时显示「尚未探测」 |
| M6 | 空图库时生效阈值显示 0.00 | 阈值在 `n == 0` 提前返回之后才写入结果 | 提前返回前先记录阈值 |

另修 3 个「nice to have」：DirectML 的采纳门槛在决策链与索引路径之间不一致（现在两处都是 2×）、强制模式下多付一次 CPU 探测、三个解析器对 `gpu` 的解释不一致（现在都指向 CUDA）。

### 14.2 本轮的门禁

| 门禁 | 结果 |
|---|---|
| `cargo test --lib` | 594 passed / 0 failed / 14 ignored |
| `cargo clippy --all-targets -- -D warnings` | 0 |
| cast 棘轮 | 33 / 36 / 53（truncation 比基线低 1，其余持平） |
| unwrap 棘轮 | 154 ≤ 166 |
| 前端 typecheck × 3 / test:all / test:component / test:locales / build | 全绿 |
| 真机 GPU 对照（`--ignored`） | 通过 |

### 14.3 仍然开放的风险

1. **没有真实身份标注的聚类评测集**：这是准确率口径的唯一缺口。本机所有测试图库按用户要求**只作工程验证参照**，不得当基准；因此 P0-1 的「带标注评测集」仍然空缺，任何「识别率/精度」结论都不能从这些库得出。
2. **HDBSCAN 式密度微簇**未做：它的边际收益必须由标注集衡量，没有标注集就不动。
3. **姿态/遮挡质量判断、多尺度 TTA**未做：同样需要标注集做消融，否则属于未经证实的改动。
4. GPU 显存不足/驱动复位等运行期故障只在**代码路径**上兜住了（回落 CPU + 日志），没有做过真实的故障注入。

## 15. 第十六轮复核：第三轮 verifier 审计（2026-12-25）

> 范围：§14 两轮修复**之后**的代码（EP 决策链、设置页计算后端、阈值语义、`face-dump` 工具链）。
> 方法：第三轮独立只读审计（verifier）+ 自查复跑。M1–M6 全部判定 **FIXED**，门禁由审计方独立复跑全绿；本轮新发现 10 处问题，已全部修掉。

### 15.1 本轮修掉的问题

| 编号 | 级别 | 问题 | 根因 | 修法 |
|---|---|---|---|---|
| N1/N3 | 高 | GPU 运行期失败后，缓存决策仍写着那个失败的 provider，聚类后端会再去要它 | 降级只改了进程内标志，磁盘上的 `ep_decision.json` 没动 | `demote_decision_to_cpu(failed)`：就地降级为 CPU，**保留原始 `decided_at` 与探测历史** |
| N4 | 中 | 没有 CUDA 加速包的机器探测历史是空的，设置页无法解释「为什么没用 GPU」 | DirectML 探测结果没有进 `probe_log` | DirectML 探测也进 `probe_log`（含被拒绝的原因） |
| N5 | 中 | 启动后台探测的结果可能永远不显示 | 设置页挂载时只刷新一次状态，没有轮询 | 挂载时若 `!decided` 就启动后台轮询 |
| N6 | 中 | 状态读取失败会把「强制 CUDA」写进用户配置（用户没选，却等于选了强制 GPU） | 状态为 null 时页面仍改写 `acceleration`，watcher 把它当成用户选择 | 旧值 `gpu`→`cuda` 的归一化移到 configStore 的**反序列化**；挂载时只在状态真的读到了才镜像；watcher 跳过与当前后端相同的值 |
| N7 | 中 | 强制 CPU 的运行轮会重置决策的过期时钟并丢掉探测历史 | `decided_at`/`probe_log` 只在 `allows_gpu()` 分支内初始化 | 缓存决策的年龄与历史提升到分支外（`cached_decision_state()`）；只有真正探测过的运行才刷新时钟 |
| N8 | 低 | DirectML 探测后决策仍带旧年龄 | DirectML 分支没有清 `decided_at` | 探测后 `decided_at = None` |
| N9 | 低 | 身份映射表重复键静默覆盖；行内 `#` 注释导致整行硬报错 | `HashMap::insert` 无条件覆盖；注释只支持整行 | 重复键报错（带行号）；行内注释按「空白 + #」识别（`C#` 这类目录名仍可用） |
| N10 | 低 | 兜底日志字符串里有多余空格 | 续行拼接留下的空白 | 改为单行日志 |

另修 2 处**编译级**问题：`note_gpu_runtime_failure` 的 `EpKind` 参数在模块作用域不可见（`use` 写在函数内部），以及一处漏改的调用点（仍是 1 个参数）。

### 15.1b 第四轮独立审计（verifier）发现并修掉的 5 处问题

第四轮审计针对第三轮**修完**的代码，判定前 10 处全部 FIXED，又找出 5 处（全部为低severity）：

| 编号 | 问题 | 根因 | 修法 |
|---|---|---|---|
| N11 | 探测历史一轮轮累加（`ep_decision.json` 无限增长），不同日期的探测混在同一份历史里 | 索引轮把新探测**追加**到缓存决策的历史后面 | 真正探测时先清空历史：历史只属于当前这一轮 |
| N12 | 自动模式下没有可用 GPU 的机器，每轮索引都要重探一次（约 2 分钟），30 天过期形同虚设 | 只有「缓存决策是 CUDA」才复用 | 复用规则按 provider 放宽：没有装加速包时缓存的 CPU 决策也复用（30 天过期恢复有效、探测不再每轮重付）；装了包才重新探测 |
| N13 | CPU 基线探测失败时，历史里却被写成成功 | 硬编码 `baseline.ok = true` | 保留探测的真实结果（失败就记失败） |
| N14 | 「CPU 偏好否决缓存的 GPU 决策」这条单测其实测不到否决逻辑 | `set_preference("cpu")` 会删掉决策文件，`cached_provider()` 在更早一步就返回 `None` | 单测改为写入一个 `requested="cpu"` 且 `effective=CUDA` 的决策，真正走到否决分支 |
| N15 | 行内 `#` 注释只认「空格 + #」，用 Tab 分隔的注释会让整张映射表报错 | 查找的是字面量 `" #"` | 改成「前面是任意空白字符的 `#`」；`C#` 这类目录名仍然可用 |

### 15.2 本轮的门禁

| 门禁 | 结果 |
|---|---|
| `cargo test --lib` | **601 passed / 0 failed / 14 ignored** |
| `cargo clippy --all-targets -- -D warnings` | 0 |
| cast 棘轮 | 33 / 36 / 53（truncation 比基线 34 少 1，其余持平，只降不升） |
| unwrap 棘轮 | 154 ≤ 166 |
| 前端 typecheck × 3 / test:all / test:component / test:locales / build | 全绿（新增 3 条后端迁移测试） |

### 15.3 第二个测试图库的工程验证（**不是基准**）

按用户要求（测试图库只验证工程能力、不作基准）：整库扫描跑到 29,600 / 57,884 张时停止，改为**三轮随机 2000 张**（为此给 `face-dump` 加了可复现的 `--sample/--seed`）。

| 项目 | 结果 |
|---|---|
| 抽取规模 | 每轮 2,000 张 → 1,148 / 1,057 / 1,121 张脸（代理标签：154–181 个拍摄集、66–75 个身份） |
| 抽取吞吐 | 97.8 / 149.6 / 161.1 s（12.4–20.5 img/s，CUDA / accurate 档 / 4 workers） |
| 抽取峰值工作集 | 3.31 GiB |
| 引擎对照（release，k=64） | CPU 35.5–47.0 ms vs CUDA 39.2–46.3 ms → 加速比 0.91–1.02×（该规模没有 GPU 优势） |
| CPU/CUDA 一致性 | top-1 **1.0000**（三轮全部）、k 重合 ≥0.9998、最大相似度偏差 ≤1.1e-4 |
| 聚类三路径（plain / CPU 引擎 / CUDA 引擎） | 3 轮 × 3 阈值共 9 组，**簇逐脸一致**（测试断言） |
| 聚类峰值工作集 | 454 MiB（1.1k 脸，debug 测试构建） |

**没有、也不能从这里得出**：识别率、精度、任何质量基准——这些数字不作调参依据，准确率基线仍只能来自人工标注评测集（P0-1 仍空缺）。

### 15.4 仍然开放的风险

与 §14.3 一致，未因本轮修复而改变：

1. 仍然**没有真实身份标注的聚类评测集**（P0-1 空缺）——这是准确率口径的唯一缺口；本机所有测试图库按用户要求只作工程验证参照，不是基准。
2. HDBSCAN 式密度微簇、姿态/遮挡质量判断、多尺度 TTA 仍搁置（没有标注集就无法证明净收益）。
3. GPU 运行期故障只有代码路径兜底，没有做真实故障注入。

## 16. 方法论口径专项审查（2026-12-25）

> 触发：用户明确「之前几个图库也都是测试使用的，不是基准，不要犯工程能力的错误」，要求详细审查一轮。
> 范围：全仓库（`PROJECT_STATUS.md`、`AUDIT_REPORT.md`、`FACE_ACCURACY.md`、README、设计文档、Rust 源码注释）里所有把**测试图库**当作**准确率来源 / 基线 / 调参依据**的表述。

### 16.1 判定标准

| 允许 | 禁止 |
|---|---|
| 吞吐、峰值内存、稳定性、GPU/CPU 一致性、可复现性 | 识别率 / 精度 / 质量结论 |
| 「同一批样本、同一套代理标签下的相对比较」 | 把测试图库当「基线」「多身份泛化基线」 |
| 确定性**合成**基准（`algorithm_bench`）作门禁数字 | 用测试图库调阈值、调参、选模型 |
| 目录层级作**代理标签**（并显式声明） | 把目录名/拍摄集当人工标注、当地基 |

### 16.2 本轮查出并改掉的 9 处

| # | 位置 | 问题 | 改法 |
|---|---|---|---|
| 1 | `PROJECT_STATUS.md` §9 开头 | 口径只约束了一个库，还把测试库写成「准确率/识别率的**验证参照**」 | 改为**所有**测试图库一律只作工程验证参照；准确率只能来自**人工标注**集；门禁只能用合成基准 |
| 2 | `PROJECT_STATUS.md` §9.1 | 水平翻转 TTA 引用「平衡准确率 0.8744→0.8746 / TAR@FAR」，并暗示 TTA 提升质量 | 改成**相似度分布的工程观测**，注明变化在噪声量级、TTA 收益待带标注集验证 |
| 3 | `PROJECT_STATUS.md` §9.1 | `4444444444` A/B 用「簇数/**F1**」下结论 | 改为**簇数回归对照**；注明该子集整库同一人、F1 无意义 |
| 4 | `PROJECT_STATUS.md` §9.1 | 标题写「**多身份泛化基线**」并给出 pF1 0.610–0.630 | 改为**多身份工程对照**；明确 pF1 不是准确率也不是基线 |
| 5 | `PROJECT_STATUS.md` §9.3 / §9.4 | 「大图库规模/稳定性**基线**已在 `欧美` 库上取得」；P0-1 采样方案没说清标签来源 | 改为**工程指标**并去掉目录名；P0-1 明确**标签必须人工标注**、在此之前任何图库都不能当基线 |
| 6 | `FACE_ACCURACY.md` | 整篇是「**准确率**实测与**调优**记录」，并据此「否决 R50」 | 改写为**工程对照记录**；顶部加口径块；并写明该结论**后来被推翻**（v0.0.11 起 R50 是高精度档），两次相反结论都出自同一份代理标签 → 说明这种量级的差异不足以支撑选型 |
| 7 | `README.md` v0.0.11 条目 | 用代理标签子集的 balAcc/top-1 数字说明「选定」R50 | 改为**相对对照**，并注明选型待 P0-1 复核 |
| 8 | 设计文档 §12.3–§12.5 | 把测试图库写成「**带身份标注的评测集**」，并称「阈值策略只在（它）上验证」；结论 3 标题写「**质量上的真实短板**」 | 改为**代理标签**、阈值策略只认**人工标注**集；F1 类指标标注为代理标签下的相对量；结论 3 改为「**工程观测（不是质量结论）**」 |
| 9 | Rust 源码注释（`t_face/eval.rs`、`t_face/dump.rs`、`t_cluster.rs`、`t_cmds.rs`、`lib.rs`、`t_face.rs`） | 把目录名代理标签称作 “ground-truth identity”“labelled library”；`face-eval` 指标被描述为“decide recognition quality”；快速档默认 epsilon 的注释引用测试库数字却没有交代其代理标签来源 | 逐处加口径注释；默认 epsilon 的注释写明数字来自**代理标签观测**、是工程参照而非准确率，待 P0-1 复核 |

### 16.3 仍然开放（不因本轮而改变）

1. **P0-1 人工标注评测集仍空缺**——这是唯一的准确率口径来源；在此之前，下列产品决策都只是**工程取舍**，不是被证明的收益：
   - 模型分档（R50 精度档 / MBF 速度档）、检测模型默认值（det_10g）、水平翻转 TTA、每库自适应阈值校准、k-reciprocal 重排 + 迭代 AHC + 桥接守卫；
   - 这些决策的**验证脚本**都还在等一个带标注的评测集来复核（不是推翻，是复核）。
2. 合成基准（`algorithm_bench`）是目前唯一的门禁级相对指标；它验证的是**算法不回归**，不是准确率。
3. 测试图库的**规模/吞吐/内存/一致性**数字继续有效（工程口径），但**不得**用于任何质量陈述。
