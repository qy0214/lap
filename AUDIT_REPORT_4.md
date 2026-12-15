# LAP Performance Experiment — 第四轮深度审计（新方法）

审计对象：`C:\Users\Admin\Desktop\lap-dev`，`main`，HEAD `fad425b6`（依赖/安全升级 + clippy 清零 + 两处 zip 9 覆盖 + F1 cast 收敛 + F2 前端类型门禁之后）
审计日期：2026-12-15
上一轮：`AUDIT_REPORT_3.md`（HEAD `eec8c939`）
本轮定位：**不复用前三轮已做过的人工走查与 cargo-audit/clippy 复述**，改用七组新方法做交叉验证，重点回答"升级之后有没有引入新的系统性风险"。

---

## 1. 本轮新方法（与前三轮的差异）

| # | 方法 | 前三轮是否用过 | 本轮产出 |
|---|---|---|---|
| M1 | 供应链度量：`cargo metadata` 全量许可证清单（837 包） | 未做 | 许可证兼容性结论 |
| M2 | 重复版本度量：`cargo tree -d` | 未做 | 版本分裂热力图 |
| M3 | 新鲜度：`cargo update --dry-run` / `pnpm outdated` | 未做 | 可更新规模 |
| M4 | **pedantic + nursery 全量 lint 扫描**（JSON message-format 精确归类） | 未做（只跑默认 lint） | 5047 条、85+ lint 热点图 |
| M5 | **cast 组定向核查**（truncation/sign/wrap 731 条 → 抽样验证） | 未做 | 判定良性，给出定向清理范围 |
| M6 | **动态 SQL 标识符审计**：39 处 `format!` 拼 SQL 全量溯源 | 只验证过参数绑定 | 无注入面 |
| M7 | **前端门禁缺口 + 进程/外链执行面** | 未做 | 1 项中危流程缺口、执行面受控 |

工具：cargo 1.100.1、clippy（`--message-format=json`）、cargo-audit 0.23.0、pnpm 10、PowerShell 脚本解析 `cargo metadata`。
验证纪律：每条结论都有命令输出或代码行号；口径与上一轮不同处显式标注。

---

## 2. 指标

| 指标 | 上轮（eec8c939） | 本轮（b2f95327） | 备注 |
|---|---|---|---|
| Rust 源文件 / 行数 | 61 / 67,412 | 61 / 63,026 | 行数口径不同（本轮按 `*.rs` 物理行），不可直接比较 |
| 全量测试 | 470 / 0 | **472 / 0 / 11 ignored** | 新增备份归档、GPU 包解压两个用例 |
| clippy（默认 lint） | 150 | **0** | 本轮批量清零 |
| clippy pedantic+nursery | 未测 | **5,047（85+ lint）** | 新维度，见 F8 |
| RustSec | 44 项 / 62 公告 | **2 项 / 1 公告** | 均为 `little_exif 0.6.23 → quick-xml 0.37.5`，上游无新版 |
| 前端漏洞 | 47（31 high） | **0** | 依赖升级 + overrides |
| `#[tauri::command]` | 236 | 246（含 glob 重复计数） | 口径变化，不作趋势解读 |
| `unsafe` | 84 | 66（`unsafe {`/`unsafe fn` 口径） | 口径不同，不可比 |
| TODO/FIXME/HACK | 0 | 0 | — |
| 依赖包总数 | 未测 | **837** | `cargo metadata` |
| 无许可证包 | 未测 | **0** | — |
| 重复版本组 | 未测 | windows-sys ×6、windows ×5、hashbrown/getrandom/rand/phf ×4 | `cargo tree -d`，193 条目行 |
| 可更新（Rust / 前端） | 未测 | 259 包 / 6+ 包 | 均为 patch-minor |

许可证清单（837 包）Top：`MIT OR Apache-2.0` 398、`MIT` 184、`Apache-2.0 OR MIT` 49、`Zlib OR Apache-2.0 OR MIT` 19、`Unicode-3.0` 18、`MPL-2.0` 10、`BSD-3-Clause` 9。
GPL 系仅两项且都相容：`Lap 0.0.4`（本项目，GPL-3.0-or-later）、`exiftool-rs 1.0.0`（GPL-3.0-or-later，同许可）。
**无 AGPL / SSPL / CC-BY-NC 等分发阻断型许可**；MPL-2.0 的 10 个包若被本地修改需按文件级开源，目前为只读依赖。

---

## 3. 本轮发现

### F1 🟠 cast 组 731 处：需要定向清理，而不是全量沉默（**已修复 `fad425b6`**，图像尺寸/人脸坐标/字节计数三条链路已显式 `try_from`/`saturating`，其余保持现状）

`clippy::cast_possible_truncation` 345 + `cast_sign_loss` 238 + `cast_possible_wrap` 148 = **731**，分布：

| 文件 | 数量 |
|---|---|
| t_sqlite.rs | 163 |
| t_montage.rs | 103 |
| t_image.rs | 90 |
| t_face.rs | 82 |
| t_utils.rs | 72 |
| t_video.rs / t_cmds.rs / metadata/xmp.rs | 22 / 20 / 17 |

**抽样核查（双源验证）**：

- `t_face.rs:187-188`（bilinear 采样 `f32 → u32`）：转换前 `x.clamp(0.0, max_x)`、`y.clamp(0.0, max_y)`，`max_x/max_y` 来自 `width-1`，非负且受限 → **安全**（clippy 看不到 clamp）。
- `t_thumb_store.rs:140/188`（`u64 → i64` 字节数落库）：仅在累计 > 9 EB 时溢出 → **不可达**。

结论：目前**没有找到可复现的正确性缺陷**，但 731 处意味着"每处都要重新论证一次"。建议只对**图像尺寸/坐标/字节计数**三条链路做定向收敛（`u32::try_from` + `saturating`/`clamp` 显式化），其余保持现状并在 CI 里锁定当前数量（防回退）。

### F2 🟠 前端没有任何类型检查门禁（**已修复 `7597df14`**，`tsc --noEmit` 已进 CI）

`src-vite/tsconfig.json` 明确写了 `"strict": true`、`"allowJs": true`，但：

- CI（`.github/workflows/ci-tests.yml`）只跑若干 `pnpm run test:*`（node --test），**从不执行 `tsc` / `vue-tsc`**；
- `pnpm exec tsc --noEmit` 当前无法直接跑通（工程里没有可直接编译的入口集，需要先定 `include` 与 `checkJs` 策略）。

影响：`strict` 是纸面配置，`.js/.vue` 里的类型错误只能靠运行时暴露。建议分两步：先对 `src/common/*.ts`、`src/store/*.js` 开 `checkJs` 并生成基线，再把 `tsc --noEmit` 纳入 CI（允许先 `// @ts-nocheck` 白名单，逐周收敛）。

### F3 🟡 版本分裂：windows-sys 6 个版本、windows 5 个

`cargo tree -d` 的重复来自 Tauri 2.12 工具链（`tauri-codegen`/`wry`/`muda`）与系统 FFI 依赖的不同代际。示例：

- `alloc-no-stdlib v2/v3`、`brotli v8/v9`（`little_exif`+`jxl-oxide` 用 8，`tauri-codegen` 用 9）
- `windows-sys` ×6、`windows` ×5、`windows-core` ×4、`hashbrown` ×4、`getrandom` ×4、`rand` ×4、`phf*` ×4

结论：**不是安全项**，代价是编译时间与二进制体积（本轮 LTO `opt-level="z"` 下影响可控）。属于上游连锁，只有当上游统一 MSRV 的 windows crate 才会自然收敛；不建议手工 pin 强拆。

### F4 🟡 可更新规模：Rust 259 包、前端 6+ 包（均为 patch/minor）

`cargo update --dry-run`：259 个包有新版本（如 `blake3 1.8.3 → 1.8.9`、`arboard 3.6.1 → 3.7.0`、`brotli 8.0.2 → 8.0.4`）。
`pnpm outdated`：`@tauri-apps/api 2.10.1 → 2.13.0`、`@tailwindcss/* 4.2.2 → 4.3.5`、`vite 8.4.2 → 8.4.3`、`daisyui 5.8.2 → 5.8.3`、`vite-svg-loader 5.1.1 → 5.1.3`。

建议：`@tauri-apps/api` 与 tauri 2.12 对齐有实际价值（IPC 类型与命令签名同步）；其余按"每月一次 patch 批量 + 全量测试"节奏，不做即时追新。

### F5 🟢 动态 SQL 面：39 处 `format!` 拼 SQL，全部受控

逐条溯源结果：

| 模式 | 代表位置 | 标识符来源 | 结论 |
|---|---|---|---|
| `UPDATE afiles SET {} = ?1` | t_sqlite.rs:5432 | 唯一调用点为私有助手，仅传字面量（`"is_favorite"`/`"rating"`/`"culling_flag"`/`"rotate"`/`"motion_photo_offset"`） | 不可注入 |
| `UPDATE albums SET {} = ?1` | t_sqlite.rs:790 | `Album::update_column(id, "cover_file_id", …)` 字面量 | 不可注入 |
| `UPDATE afolders SET {} = ?1` | t_sqlite.rs:1709 | `"is_favorite"` / `"is_excluded_from_search"` 字面量 | 不可注入 |
| `pragma_table_info('{table}')` | metadata/xmp.rs:274 | 6 处调用全是 `"afiles"` | 不可注入 |
| `UPDATE {items} SET …` | t_dedup.rs:1314 | 内部常量表名 | 不可注入 |
| `{predicates}{group}{order}{TAIL}` | t_sqlite_paging.rs:69-71 | 内部拼装 + 参数绑定 | 不可注入 |
| 其余 `{conditions}{joins}` | t_sqlite.rs:4246/6399/7616/12146 等 | 内部构造，值走 `params!` | 不可注入 |

无任何 `#[tauri::command]` 暴露 `column: String` 参数。**判定：SQL 注入面为零**（值侧参数化 + 标识符侧字面量）。

### F6 🟢 进程与外部执行面：受控

- `Command::new` 仅 5 处，参数为固定程序名：`gst-inspect-1.0`（探测 GStreamer）、`gsettings`（Linux 缩略图策略）、`open`（macOS）。
- `Command::new(app_path)`（t_cmds.rs:1517）= "用指定程序打开"，路径来自用户显式选择，无 shell 字符串拼接、无 `sh -c`。
- 网络：`http://{address}` 仅出现在 `t_ai.rs` 的本地 mock 测试；生产端点全部 https（updater 清单已核验含 minisign 签名）。
- `unsafe` 集中在 macOS `renamex_np`（t_batch_rename.rs）、Windows DPI/locale FFI、`memmap2`——与上轮清单一致，无新增点。

### F7 🟡 pedantic/nursery 5,047 条：风格噪声为主，不做全量修复

Top：`uninlined_format_args` 1345、`cast_possible_truncation` 345、`redundant_pub_crate` 326、`cast_lossless` 278、`cast_precision_loss` 245、`cast_sign_loss` 238、`doc_markdown` 227、`map_unwrap_or` 201、`redundant_closure_for_method_calls` 200、`needless_pass_by_value` 169、`suboptimal_flops` 142。
热点文件：`t_sqlite.rs` 828、`t_utils.rs` 640、`t_cmds.rs` 597、`t_face.rs` 454、`t_image.rs` 353。

判定：这些 lint 在本项目里**不构成缺陷清单**（默认 lint 已 0），价值在于"哪里还会继续长复杂度"。建议只把 `t_sqlite.rs`（单文件 800+ 条）作为拆分工作的输入，不做批量改写。

### F8 🟢 供应链与许可证：可分发

837 包、0 无许可证、0 分发阻断许可；RustSec 剩余 2 项同公告（`quick-xml 0.37.5` ← `little_exif 0.6.23`，crates.io 已是最新版，属可达的上游 DoS 面，已有 `catch_unwind` 兜底）；前端 0 漏洞。

---

## 4. 结论

1. **无新增阻断项**。上一轮的四刀（依赖升级、clippy 清零、队列健壮性、侧车确定性）+ 本轮两个 zip 9 用例之后，代码库处于"默认 lint 静默、测试 472/0、双端漏洞仅剩 1 条上游公告"的状态。
2. 本轮真正的新信息不是"又有漏洞"，而是三类**系统性上限**：
   - 数值转换（cast）731 处：能用但需要专人收敛（F1）；
   - 前端缺少静态门禁（F2）：`strict` 只写不做；
   - 上游版本分裂（F3/F4）：windows-sys ×6 属上游连锁，只能跟踪。
3. 动态 SQL、命令执行、许可证三条**高危面本轮全部取证为受控**，可作为下一轮基线。

## 5. 复现命令

```powershell
# 供应链
cargo metadata --format-version 1 | ConvertFrom-Json     # 许可证清单（837 包）
cargo tree -d                                            # 重复版本
cargo update --dry-run                                   # 可更新规模
cargo audit                                              # RustSec

# lint 热点（新方法）
cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery

# 前端
pnpm outdated
pnpm audit

# 基线
cargo test --bin Lap -- --test-threads=1
cargo clippy --all-targets
```

## 6. 建议动作（按优先级）

1. **P1 | F2**：给 `src/common`、`src/store` 建 `tsc --noEmit` 基线并纳入 CI（先白名单后收敛）。
2. **P2 | F1**：只收敛三条链路的 cast（图像尺寸 `t_image/t_montage`、人脸坐标 `t_face`、字节计数 `t_thumb_store`），并把当前默认 lint 计数写进 CI 断言防回退。
3. **P3 | F4**：`@tauri-apps/api` 升到 2.13 与 tauri 2.12 对齐；Rust 侧保持每月一次 patch 批量。
4. **P3 | F7**：以 `t_sqlite.rs` 的 pedantic 热点为输入排拆分任务，不做批量 lint 修复。
5. **跟踪 | F8**：`little_exif` 上游发版后立即 `cargo update -p little_exif`，届时 quick-xml 0.37 两条公告自然消失。

> §6 的 1、2 两条（F2 前端门禁、F1 cast 收敛）已于 `7597df14` / `fad425b6` 落地，剩余为 P3 与跟踪项。

---

## 7. 剩余模块审计（第二轮取证：IPC / 加速包 / 元数据 / 图像并发）

本轮补上前四轮未展开的模块，方法是"先分四组并行只读走查 → 再逐条双源复核（命令行证据 + 代码行）"，只保留能说清"什么操作 / 什么文件 / 什么网络条件会踩到"的条目；子代理提出的、经复核站不住的结论已剔除。

覆盖文件：`t_cmds`、`t_config`、`t_storage`、`t_http`、`t_gpu_pack`、`t_ai`/`t_ai_batch`/`t_ai_png`、`t_ort`、`t_ep`、`metadata/*`（embedded/writeback/files/schema/packets/keywords/merge/system/apple_sidecar）、`t_migration`、`t_tags`、`t_utils`、`t_cache_storage`、`t_thumb_store`、`t_video`、`t_montage`、`t_similar`、`t_heif`、`t_jxl`、`t_libraw`、`t_drag`、`t_pasteboard`、`t_xmp_queue`、`t_embed_queue`、`t_scan_timing`、`t_dedup`。

### G1 🟠 删除"当前库"时库文件在 Windows 上删不掉，且完全静默（**已修复，工作区未提交**）

证据：

- `t_cmds.rs:427-432`：`remove_library` 只取 `FILE_REFRESH_LIBRARY_LOCK` 写锁，**没有** `t_sqlite::clear_conn_pool()`（对比 `switch_library` 在 `t_cmds.rs:450` 同一位置清了池）。
- `t_config.rs:816-824`：删除 `.db` / `.db-wal` / `.db-shm` 时是 `let _ = fs::remove_file(&path);`，失败不外传，函数随后 `Ok(())`。
- `t_sqlite.rs:11578-11586`：连接池只在 `open_conn()` 时**惰性**丢弃路径不匹配的连接——删除那一刻，指向当前库的 `Connection` 仍持有文件句柄。

触发路径：建 A/B 两个库 → 切到 B → 删除 B（当前库）。`update_app_config` 先把 current 切成 A（`t_config.rs:806-808`），随后 `remove_file(B.db)` 命中 Windows 共享冲突 → 错误被吞 → 命令返回成功。

后果：UI 显示"已删除"，`B.db`/`B.db-wal` 仍留在库目录；磁盘不释放，"删库"并未真正删数据；用户无任何提示。非当前库不受影响（其连接不在池中）。

建议：写锁内先 `clear_conn_pool()`（删的是当前库时，先完成 switch 再清池），并把删除失败按 `cleanup_warnings` 形态回报前端。

### G2 🟠 删除命令信任前端传入的 `file_path`，不与 `file_id` 交叉校验（**已修复，工作区未提交**）

证据：`t_cmds.rs:3493-3505` 两个命令都同时接收 `file_id` 与 `file_path`；`delete_file_group_with`（`t_cmds.rs:3517-3544`）实际删除只用 `file_path`，`file_id` 仅用于查同组文件与最后的 `batch_delete`。唯一防护是 `t_utils.rs:682-721` 的 `validate_destructive_target`——只拒绝空路径、相对路径、文件系统根、以及 5 个 Windows 系统目录。

后果：渲染层一旦被 XSS 或前端映射出错，就能把任意绝对路径（库外用户文件同样）移入回收站，或经 `delete_file_permanently` 永久删除（不可恢复）；路径与 id 不匹配也不会被发现。

建议：以 DB 中该 id 的路径为唯一真值，前端传入的 `file_path` 只做一致性校验，不一致直接拒绝。

### G3 🟡 GPU 加速包解压：无 Zip Slip 防护，且安装非原子（**已修复，工作区未提交**）

证据：`t_gpu_pack.rs:383-393`

```rust
let name = entry.name()...to_string();
if !name.to_ascii_lowercase().ends_with(".dll") { continue; }
let file_name = match name.rsplit('/').next() { ... };
let out_path = dest.join(file_name);
```

只用 `rsplit('/')` 取末段：反斜杠分隔的 entry（`..\..\x.dll`，Windows 打包的 zip 常见）不会被切断，`dest.join()` 直接逃逸到解压目录外；没有 `enclosed_name()`，也没有单文件/总解压量上限。安装侧 `t_gpu_pack.rs:419-424` 把 DLL 直接解进 `bin`，**从不清理旧版本**——中途失败会留下新旧混合的 DLL 集合，而 `prepare_dll_search_path`（`t_gpu_pack.rs:459-471`）又用 `SetDllDirectoryW` 把该目录置为优先搜索路径。

缓解项：下载有 sha256 校验且失败删 `.part`（`t_gpu_pack.rs:357-365`），但哈希与 URL 来自同一份 NVIDIA/PyPI manifest，属"信任上游清单"，不是本地防护。

建议：改用 `entry.enclosed_name()`（或显式拒绝含 `/`、`\`、`..` 的名字）；解压到 `bin.new` 后整体替换 `bin`；限制单文件与总解压字节。

### G4 🟡 本机媒体服务：`accept` 出错即永久退出，之后所有原图/视频播放静默失败（**已修复，工作区未提交**）

证据：`t_http.rs:21-30`

```rust
tauri::async_runtime::spawn(async move {
    while let Ok((stream, _)) = listener.accept().await { ... }
});
```

`Err` 分支直接结束循环，任务退出，既不重试也不记录；`original_media_base_url` 仍返回旧地址，前端只能看到资源加载失败。触发条件是瞬时 fd 耗竭、Windows `ECONNABORTED`（对端 reset 时出现）等。附带：每连接一个 task，无并发上限。

建议：按错误类型分类——`ConnectionAborted`/`Interrupted` 继续循环，其它错误短暂 sleep 后继续并 `eprintln!`；补并发连接计数上限。

### G5 🟡 后台队列：worker 起不来时整条链路静默停摆（**已修复，工作区未提交**）

证据：`t_xmp_queue.rs:50-56` 与 `t_embed_queue.rs:63-70` 都用 `let _ = std::thread::Builder::new()...spawn(...)`，失败被丢弃。若两个 worker 都没起来，队列涨到上限（8192 / 4096）后进入 `eprintln!` 丢弃分支：元数据导入与 CLIP 索引永不完成，UI 只剩"待处理/失败"计数。

另：`t_embed_queue.rs:111-114` 在 `ensure_ai` 失败时把文件计入 `FAILED` 并丢弃，不记录原因——模型未下载时整库一次性"失败"，用户与日志都拿不到原因。

建议：spawn 失败要能被 `status()` 观察（或在启动期直接失败）；`FAILED` 保留首个错误字符串供 UI 展示。

### G6 🟡 数据库位置迁移：先删目标再 rename 的窗口（**已修复，工作区未提交**）

证据：`t_storage.rs:249-258`

```rust
for suffix in [".db-wal", ".db-shm", ".db"] { ... fs::remove_file(&stale) ... }
fs::rename(&staged, &target)
```

目标位置的 `.db`/`-wal`/`-shm` 先被删除，之后才 rename；rename 失败（只读、权限、杀软占用、跨卷）时目标那份副本已不存在，失败分支再把 `.tmp` 删掉。源库通常还在可重试，但若源目录是只读盘/网络盘这类"目标端唯一副本"场景，这一步就是删掉了唯一副本。

建议：先 `rename(target → target.bak)`，`rename(staged → target)` 成功后再删 `.bak`，失败则回滚 `.bak`。

### G7 🟢 已复核确认安全（覆盖面证据，非缺陷）

- **迁移链可重入**：`t_migration.rs:412-777` 每步都有幂等前置（`table_has_column` / `IF NOT EXISTS` / `DROP INDEX IF EXISTS` 后再建，见 `269-272`、`780-811`）；20/22/23/25 在事务内 `pragma_update(user_version)`（`687`、`696`、`704`），不会留下"半升级但版本号已推进"的状态。
- **缓存迁移日志**：`t_cache_storage.rs:301-320` 用 `create_new` 发布 pending、sync 后再 rename 成 journal；恢复时拒绝 symlink（`348-354`）、校验 stage 为 UUID、tree 必须是两段 `Normal` 组件（`367-377`）；遍历一律 `follow_links(false)` 并拒绝符号链接文件（`242-245`）。
- **ffprobe/ffmpeg 子进程**：`t_video.rs:207-268` 有 `kill_on_drop` + 超时 + 有界 `probesize`/`analyzeduration`，release 下 stderr 不 pipe（无管道死锁），请求取消即杀进程。
- **本机媒体服务鉴权**：`t_http.rs:144-193` 随机路由 token + Origin 白名单 + `SafePathBuf` + asset scope 双重校验，路径穿越与跨站读取均被挡。
- **配置写入原子**：`t_config.rs:574-582` → `write_atomic`（`603-635`：tmp + `sync_all` + rename + 目录 sync，Windows 有重试）。
- **侧车写入原子**：`metadata/xmp.rs:2019-2079` staging `.tmp` + `sync_all` + `rename`；`metadata/files.rs` 用 `SidecarLease` 做读写互斥。
- **DB 迁移与在途连接互斥**：`t_storage.rs:22-73` 先置迁移标记再等 `ACTIVE_CONNECTIONS` 归零，连接租约（`28-47`）与迁移互为门闩。
- **下载完整性**：`t_gpu_pack.rs:257-369` Range 续传、完成校验 sha256、失败删 `.part`，部分文件不会被当成完整包。
- **连接池路径绑定**：`t_sqlite.rs:11565-11588` 只复用路径匹配的连接，切库不会读到旧库（G1 的问题是"删除前不清池"，不是"读错库"）。
- **缩略图 shard 并发**：`t_thumb_store.rs:76-89` 每 shard `busy_timeout`，多 worker 写同一 shard 不会因 `SQLITE_BUSY` 失败。
- **目录遍历**：`t_utils.rs:485-488`（`max_depth(1)`）、`t_utils.rs:990`（`follow_links(false).max_open(16)`）、`t_utils.rs:1928`、`t_image.rs:583` 均未开启跟随链接，未发现软链递归。

### 7.1 本轮新增建议动作（与 §6 合并排序）

1. **P1 | G1**：`remove_library` 写锁内先清连接池，删除失败回报 `cleanup_warnings`（Windows 必现，属"以为删了其实没删"）。**已落地**：`t_cmds.rs:427-437` 先判当前库并 `clear_conn_pool()`；`t_config.rs:790-853` 改为"先删文件（带 4 次 50/100/150ms 重试）再落配置"，删不掉就返回错误、库保持可用。
2. **P1 | G2**：删除命令以 DB 路径为唯一真值，前端路径仅作一致性校验（永久删除不可恢复，应最保守）。**已落地**：`t_cmds.rs:3528-3536` 在 `delete_file_group_with` 里用 `AFile::get_file_info` 比对路径，不一致返回 `File deletion selection changed`，与批量删除的选择校验（`t_cmds.rs:3745-3747`）保持一致。
3. **P2 | G3**：GPU 包解压改 `enclosed_name()` + 解压到 `bin.new` 再整体替换 + 单文件/总量上限。**已落地**：`dll_file_name`（`t_gpu_pack.rs:382-388`）只取末段并拒绝空名/`.`/`..`/NUL，反斜杠分隔的逃逸名被压平到 `dest` 内；单文件 512 MiB、单次 4 GiB 上限（`371-375`、`408-423`，并用 `take(limit+1)` 兜住伪造的头部尺寸）；解压改为 `bin.new` + `replace_dir`（`432-458`）整体替换，失败回滚上一份。
4. **P2 | G4**：媒体服务 `accept` 错误分类处理，禁止单次错误终止服务循环。**已落地**：`t_http.rs:26-50` 改为 `loop` + 记录并 50ms 后继续，另加 64 许可的 `Semaphore` 限制并发流，超限直接丢弃连接。
5. **P3 | G5**：两个队列的 worker 启动失败与首个失败原因进入 `status()`。**已落地**：两个队列的 spawn 失败都落日志（`t_xmp_queue.rs:50-61`、`t_embed_queue.rs:80-88`）；`EmbeddingQueueStatus` 新增 `failure` 字段（`t_embed_queue.rs:64`），由 `record_failure`（`45`）记录首个 AI 不可用/embedding 失败原因。
6. **P3 | G6**：DB 迁移改成 `target.bak` 中转，rename 失败可回滚。**已落地**：`t_storage.rs:237-285` 先用 `.{id}.bak` 暂存旧副本，发布失败自动回滚；`-wal`/`-shm` 仍在新库落地前清除，避免 WAL 被错误重放。

**验证**：`cargo clippy --all-targets` 0 警告；`cargo test --bin Lap -- --test-threads=1` 472 passed / 0 failed / 11 ignored（与基线一致）。

**本轮结论**：6 条中无 P0；未发现新的注入、越权、数据损坏可复现路径。G1/G2 属"破坏性操作"类缺陷，优先级高于 §6 剩余项；至本轮为止 §7 的 G1–G6 已全部在工作区落地（未提交），§6 仅剩 P3 与上游跟踪项。

---

## 8. 收尾轮：把 §6/§7 剩余项做完（本轮已全部落地）

上一轮留下的 L2、N7、M1、C1、M2、M3、F4 与非阻断项在本轮逐条处理；M6、M8 同属结构性工作，在本轮随后补做（见 8.9）。

### 8.1 L2 `panic!` 纳入门禁（脚本本身有缺陷，先修脚本）

`scripts/count_unwraps.py` 之前的 `#[cfg(test)]` 剥离只认 `#[cfg(test)]` 紧跟 `mod` 的写法：

- `t_montage.rs:348-354` 的 `#[cfg(test)]` 与 `mod tests` 之间夹了 `#[allow(clippy::cast_*)]`，整段测试代码被当成生产代码，15 个 `unwrap()` 全部计入；
- `t_face/bench.rs:748` 用的是 `#[cfg(all(test, windows))]`，同样漏剥。

后果：脚本在 HEAD 上算出 191 > 基线 177，门禁本该是红的（CI 里该 job `continue-on-error: true`，所以没人发现）。修正后：

- 正则同时接受 `#[cfg(test)]` 与 `#[cfg(all(test, ...))]`，并允许中间夹其他属性（`scripts/count_unwraps.py:18-23`）；
- 统计口径从 `unwrap()/expect(` 扩到 `unwrap()/expect(/panic!(`（`PATTERNS`，`scripts/count_unwraps.py:27`）；
- 真实生产计数 = **166**，`UNWRAP_BASELINE.txt` 由 177 收紧到 166，回退即红；
- CI 步骤改名为 `Production unwrap/expect/panic baseline`（`.github/workflows/ci-tests.yml:106-109`）。

### 8.2 N7 搜索索引探测加缓存

`AFile::search_index_available` 之前每次搜索都租一个池化连接查 `sqlite_master`（`t_sqlite.rs:6197-6209`）。现在按当前库文件缓存结论：

- 缓存 `SEARCH_INDEX_CACHE: Mutex<Option<(String, bool)>>`（`t_sqlite.rs:11605`），key 由 `current_db_key()` 生成（`11609`；测试用 `TEST_DB_PATH`，真实运行用 `get_current_db_path()`）；
- 失效点两处：`clear_conn_pool()`（切库/删库都会走，`11577-11582`）与迁移 29 建表成功后（`t_migration.rs:379` `invalidate_search_index_cache()`）；
- 迁移 29 之前的老库仍按"未建索引"走 LIKE 回退，行为不变。

### 8.3 M1 统一路径校验层

`validate_destructive_target` 从"纯词法检查"升级为"词法 + 规范化复核"（`t_utils.rs:705-730`）：

- 先做原有词法检查；
- 再对 `parent().canonicalize()` 拼回文件名后的真实路径重跑同一套检查，`C:\Users\..\Windows\System32\x.dll` 这类穿越写法不再绕开 `c:\windows` 保护；
- Windows 的 `\\?\C:\...` / `\\?\UNC\...` 前缀在比较前剥离（`strip_verbatim_prefix`，`t_utils.rs:725-731`），否则规范化后的路径永远匹配不到保护名单。

覆盖面同时收口到此前漏掉的两个入口：

- `delete_resolved_files`（`batch_delete_files` 无 selection 分支、去重删除都走它）在预检阶段对主文件与每个配对文件都调用该守卫（`t_cmds.rs:4018-4037`）；
- 文件夹删除的 `validate_folder_delete` 入口也加了一层（`t_cmds.rs:1089-1091`），与它原有的"必须位于相册根之内"检查叠加。

### 8.4 C1 同步命令的 panic 隔离

新增 `t_utils::guard_command`（`t_utils.rs:52-75`）：`catch_unwind` + payload 提取（`&str`/`String`），把 panic 转成 `Err("Internal error in <command>: …")`，同时保留原有 panic hook 的 `crash.log`。已套到 7 个不经过 `spawn_blocking`（因此不会被 JoinError 兜住）的同步破坏性命令：

| 命令 | 位置 |
|---|---|
| `delete_file` / `delete_file_permanently` | `t_cmds.rs:3497-3513` |
| `delete_folder` / `delete_folder_permanently` | `t_cmds.rs:1281`、`1321` |
| `rename_file`（拆出 `rename_file_impl`） | `t_cmds.rs:2116-2123` |
| `move_file` / `move_file_outside_library` | `t_cmds.rs:2197`、`2345` |

单元测试 `command_guard_turns_a_panic_into_an_error` 覆盖 panic → Err、普通 Err 透传、Ok 透传。

### 8.5 M2 动态 SQL 标识符收口

三个 `UPDATE … SET {column} = ?1` 助手（`albums` / `afolders` / `afiles`）不再各自 `format!`，统一走 `update_column_statement(table, column)`（`t_sqlite.rs:11438-11453`）：表名与列名必须是 `[a-z_][a-z0-9_]{0,63}`，否则返回错误；值仍然全部走 `params!`。

单测 `update_column_sql_tests`（`t_sqlite.rs:14434-14471`）锁定两件事：调用方实际使用的字面量能生成预期语句；`"is_favorite = 1, embeds = NULL"`、`"is_favorite; DROP TABLE afiles"`、引号/空格/大写等一律拒绝。

### 8.6 M3 畸形字节语料（复核，此前已落地）

`t_heif.rs:345-370`、`t_libraw.rs:808-833` 的 `malformed_*_inputs_do_not_panic` 已覆盖空文件、纯垃圾、被截断的 `ftyp`、只有 box 头的 HEIF，以及空 RAW、伪 JPEG 头、只有 TIFF 头的 DNG；断言口径是"调用不 panic、返回可处理结果"，本轮复核通过，未再改动。

### 8.7 F4 依赖新鲜度

- Rust：`cargo update` 完成（259 个包在 semver 内的 patch/minor）。
- 前端：`@tauri-apps/api 2.10.1 → 2.13.0`（与 tauri 2.12 对齐）、`@tailwindcss/vite`/`@tailwindcss/postcss 4.2.2 → 4.3.5`、`daisyui 5.8.2 → 5.8.3`、`vite 8.4.2 → 8.4.3`、`vite-svg-loader 5.1.1 → 5.1.3`。`pnpm` 报 1 条 `vite` peer 依赖提示，`pnpm build` 与全量测试均通过。

### 8.8 前端测试从"3 组常红"修到全绿（附带发现）

`pnpm run test:*` 15 个脚本此前有 3 个是红的，与依赖升级无关（都是本机 CRLF 检出与测试自身假设导致）：

| 套件 | 原因 | 处理 |
|---|---|---|
| `test:file-info` | 测试按 `\n  </div>\n</template>` 切片，CRLF 下永远找不到；另缺 `tr` 的 `file_info.show_camera_parameters` | 读取后归一化行尾；补土耳其语键（`src/locales/tr.json:1219`） |
| `test:xmp` | 两个用例同样在 CRLF 上剥不掉 `import`，`new Function` 直接抛 `Cannot use import statement outside a module` | 归一化行尾后再剥 import |
| `test:shortcuts` | 该断言用 `cmd()`（只置 `metaKey`）却没有传 `"mac"`，默认平台是 windows，必然 false | 断言补 `"mac"` |

这三组此前不在 CI 的测试步骤里，现已加入（`.github/workflows/ci-tests.yml:99-107`）。

### 8.9 原"不做"的两项：本轮已落地（M6 第一刀 / M8）

**M8 前端组件测试（`e178a581`）**

- 依赖：`vitest 5.1.2` + `@vue/test-utils 2.6.0` + `jsdom 31.3.0`；新增 `src-vite/vitest.config.js`（复用 `@` 别名与 `vite-svg-loader`，因为 `@/common/icons` 把 SVG 当组件导入）与 `tests/components/setup.js`（jsdom 没有布局引擎，补齐 `ResizeObserver` / `IntersectionObserver` / `matchMedia`）。
- 脚本：`pnpm run test:component`；CI 新增 `Frontend component tests` 步骤并**作为门禁**（`.github/workflows/ci-tests.yml`），与 `continue-on-error` 的旧 `test:*` 步骤区分开。
- 用例（3 个文件 / 8 个用例，`pnpm run test:component` → 8 passed）：
  - `RefreshFileInfoDialog.vue`（3）：成功/警告/跳过/失败四类计数互不吞并、逐文件问题列表展示 warning 与 error、`end_file_refresh_batch` 收尾且 `finishRefresh` 收到按选择顺序的 4 条结果；批次启动失败时按 `selectionIds.length` 计失败；库已切换时完全不发请求。
  - `FileInfo.vue`（3）：`hideEmptyFields=true` 下 `size: 0` 仍显示（`0 KB`）、空字符串字段被隐藏、取消勾选 `file.size` 后该行消失、关闭 `hideEmptyFields` 后空字段重新出现。
  - `Content.vue`（2）：`libraryEmpty=true` 才渲染 `Welcome`；非空库在首个查询返回前 `content-ready` 必须为 `false`（不出现"空目录"闪烁）。
- 结论：Vitest 落地成本可控（首轮三条用例共约 400 行），E2E（Playwright）仍不引入——打包与维护代价高于当前收益。

**M6 `t_sqlite.rs` 只读查询第一刀（`8074f893`）**

- 新模块 `src-tauri/src/t_sqlite_query.rs`（1,151 行）：20 个 `impl AFile` 只读查询（`build_search_query_parts`、`build_base_query`、`search_exclusion_condition`、`defer_page_join`；`query_*_groups` 三态；`get_*_file_ids` 三态；`get_*_file_position`；`get_*_count_and_sum`；`get_*_time_line`）与相机/镜头/地点/地图点四个 facet（`ACamera`、`ALens`、`ALocation`、`AGpsMapPoint` + `sort_labeled_counts`）。
- `t_sqlite.rs`：13,5xx → **12,294 行**；只做搬迁，函数体逐字未改。
- 搬迁所需的可见性调整：`t_sqlite.rs` 内 18 个共享助手与 `ITEM_SIZE_SQL`、`subtree_like_pattern`、`QueryGroup` 字段改为 `pub(crate)`；四个 facet 结构体通过 `pub use` 再导出，`crate::t_sqlite::ACamera` 等既有路径与 `t_sqlite::AGpsMapPoint` 调用点无需改动。
- 回归口径与拆分前一致：`cargo clippy --all-targets -- -D warnings` = 0、`cargo test --bin Lap -- --test-threads=1` = 476/0/11、`count_unwraps.py --check` = 166 ≤ 166。
- 下一步建议（未做）：`get_page` / `query_files` 分页读取、`ATag`/`Person` 装配、`search_similar_images`，每刀仍以同一组 476 测试为门槛；`grep`-based 机械搬迁脚本必须走 UTF-8 显式读写（本轮首次尝试用 `Get-Content`/`Set-Content` 默认编码，导致多字节字符损坏，已用 git 还原后重做）。

### 8.10 本轮验证

```text
cargo clippy --all-targets -- -D warnings      → 0 警告
cargo test --bin Lap -- --test-threads=1       → 476 passed / 0 failed / 11 ignored
python scripts/count_unwraps.py --check        → 166 <= 166
pnpm run typecheck                             → 0 错误
pnpm run test:component                        → 3 files / 8 tests passed
pnpm run build                                 → 成功（新依赖）
pnpm run test:*（15 个脚本）                    → 全绿
cargo build --release                          → Lap.exe 79,356,928 B（75.68 MiB）
```

N5 复测口径：同一台机器、同一 release profile（LTO + `opt-level="z"`），升级前 `77,756,928 B`（74.16 MiB）→ 升级后 `79,356,928 B`（75.68 MiB），**+1.52 MiB / +2.0%**。增量来自 `cargo update` 的 patch 版本与前端依赖无关（前端不进可执行文件）。安装包（MSI）本轮未重新打包，体积需在发布流水线上按同一提交复测。

**未修项（上游，只能跟踪）**：`windows-sys ×6 / windows ×5` 代际分裂由 Tauri 工具链决定；RustSec 剩余 2 条同源公告来自 `little_exif 0.6.23 → quick-xml 0.37.5`，crates.io 已是最新，等上游发版。
