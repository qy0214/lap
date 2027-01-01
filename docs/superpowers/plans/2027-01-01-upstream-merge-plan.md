# LAP v0.0.13 上游同步与合并实施计划（仅计划，未执行合并）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:执行实施方案 to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> **本文件状态：计划已落盘，合并未执行。** 本轮仅把上游分支核查结果、冲突预案与执行顺序写入计划文件并提交；任何 cherry-pick / merge / 迁移改动均需后续单独按任务执行。

**Goal:** 在保持 `v0.0.13` 私有 fork 性能基线、依赖栈与硬约束不变的前提下，安全吸收上游 `julyx10/lap` 自上次同步（`18f6a53e`，v0.4.2）以来的 79 笔新提交；明确哪些提交可低风险直取、哪些需重写移植、哪些因依赖/迁移分叉必须暂缓，并给出冲突处理顺序、验证门禁与回滚方案。

**Architecture:** 两条分支自 `18f6a53e` 反向演进：`main` 累积 339 笔提交（WAL 治理、共享可见性、版本键缓存、异步可取消命令、shallowRef/虚拟槽位/layoutWorker、平均色与预取、依赖升级至 `rusqlite 0.44` / `zip 9` / `ort load-dynamic+cuda`、迁移 46）；`upstream/main` 累积 79 笔提交（People 系统、非破坏性图像编辑、独立查看器、GPX/geoDB、堆叠卡片、安全校验/CSP、扫描与 AI 性能优化，仍为 `0.4.2` 与旧依赖栈、迁移 30）。直接整支合并会在依赖清单、迁移编号、版本配置与 ACL 上同时违反硬约束，因此采用「独立同步分支 + 按功能子集分批 cherry-pick + 算法移植」而非整支 merge。

**Tech Stack:** Rust / Tauri 2 / rusqlite(SQLite WAL) / Vue 3 + Pinia / Node test runner / Vitest / WiX v4 MSI

**Spec:** 数据来自 2027-01-01 只读核查（`git fetch --prune`、`git merge-tree --write-tree main upstream/main`、`git log`/`git diff` 逐笔统计）。合并预演无副作用，工作区与索引零改动；机器可读统计见 `.verify/merge-analysis.json` 与 `.verify/merge-tree-upstream.txt`（本地未提交辅助文件）。

---

## Global Constraints

- 版本号固定 **0.0.13**：不得修改 `Cargo.toml`、`Cargo.lock`、`package.json`、`tauri.conf.json` 中的版本字段；上游 `0.4.2` 配置不得直接覆盖。
- 受保护文件零 diff：从 `67ad9559..HEAD` 起 `Cargo.toml` / `Cargo.lock` / `package.json` / `src-tauri/tauri.conf.json` 保持零改动（除非后续单独批准依赖方案）。
- `README.md` 保持 **UTF-16LE BOM**；上游 UTF-8 HTML 首页只能人工转写要点，不直接覆盖。
- **本计划不执行任何合并、cherry-pick、rebase 或迁移改动。**
- 真实图库 `%LOCALAPPDATA%\com.julyx10.lap`、缩略图缓存严格只读；任何写入性验证或迁移演练必须先取得用户明确同意并备份 `default.db*` / WAL / needs-check。禁止手工删除 `-wal` / `-shm`。
- Rust 构建/测试走 `cmd //c "C:\Users\Admin\Desktop\lap-dev\.verify\vsenv.bat" cargo ...`，测试串行 `--test-threads=1`，`cargo clippy --all-targets -- -D warnings` 零警告。
- 前端门禁：`pnpm typecheck:vue`、`pnpm test:all`、`pnpm build`；契约门禁：`python .verify/audit9-contracts.py`、`python .verify/audit9-handlers.py`；打包门禁：`scripts/build_windows_packages.ps1`。
- 所有提交使用 Conventional Commits；每批 cherry-pick 独立提交并打回滚标签，不 `--amend`、不 `--no-verify`。

---

## 1. 同步现状与硬事实

| 项目 | 结果 |
|---|---|
| 当前分支 | `main @ f6bdfd7f`（`lap-dev`；`lap-main` 为旧副本、非 git） |
| 分支跟踪上游 | `origin/main @ a589d7fb`，**0 笔新提交**，ahead 17 / behind 0 |
| 开源上游 | `upstream` = `julyx10/lap`，`upstream/main @ 422dc890` |
| 上次同步基线 | `18f6a53e`（2026-12-20 `sync/upstream-2026-12-20`，v0.4.2） |
| 相对基线 | `main` 339 笔 / 373 文件；`upstream/main` 79 笔 / 198 文件（ahead 339 / behind 79） |
| 本轮 fetch 实际新增 | 26 笔（`87ac0de7..422dc890`）；此前 53 笔已在本地跟踪引用中 |
| 合并预演 | `git merge-tree --write-tree main upstream/main` 退出码 1：**56 冲突文件 / 425 文本冲突块**，另 `README.md` 二进制冲突 |

### 1.1 五处结构性冲突（决策依据）

1. **依赖栈反向升级**：本地 `rusqlite 0.44 / quick-xml 0.42 / rstar 0.14 / zip 9 / ort load-dynamic+cuda / panic=unwind / [lib] lap`；上游 `rusqlite 0.32 / quick-xml 0.37 / rstar 0.12 / zip 2 / ort download-binaries+copy-dylibs+coreml/directml / panic=abort`，且新增 `little_exif`、`gtk 0.18`、`tauri-plugin-shell/fs`。直接合并会降级本地依赖并改写 `Cargo.toml`/`Cargo.lock`。
2. **迁移体系分叉**：本地 `t_migration.rs` 有 46 个迁移（Migration 46 `avg_color`），`PRAGMA user_version = 46`；上游仅 30 个迁移（People schema 位于 29/30 + 函数式步骤），`user_version = 30`。`user_version` 只升不降，不能简单取任一侧。
3. **版本与配置**：上游 `Cargo.toml` / `tauri.conf.json` / `package.json` 为 `0.4.2`；上游 `tauri.conf.json` 将 `withGlobalTauri` 改为 `false` 并新增 CSP 与 `fileAssociations`，与本地 0.0.13 与 updater 配置冲突，且 CSP 必须与本地 `thumb://` / `http://thumb.localhost` 协议对齐。
4. **ACL 回归陷阱**：上游 `capabilities/default.json` 删除 `dialog:allow-ask` 与 `dialog:allow-confirm`（同时新增 `standalone-viewer`、`shell:allow-open`、`fs:default`、`process:default`）。直接采用会**复发设置页「关于」三个维护功能被 ACL 拒绝的故障**（已由 `217e1f43` 修复）。
5. **README 编码**：本地 UTF-16LE BOM（41,802 字节），上游 `f758fa3f` 改为 UTF-8 HTML 首页（16,853 字节），Git 视为二进制冲突。

### 1.2 冲突热点（按冲突块数）

| 冲突块 | 文件 | 性质 |
|---|---|---|
| 113 | `src-tauri/src/t_sqlite.rs` | 本地查询/缓存/WAL 改造 vs 上游 People/扫描/grid 查询 |
| 47 | `src-tauri/src/t_utils.rs` | 本地文件夹同步/pacer vs 上游批量提交与扫描优化 |
| 23 | `src-tauri/src/t_cmds.rs` | 本地 async 命令 + 取消注册 vs 上游新增 People/编辑器/安全命令 |
| 21 | `src-tauri/src/main.rs` | 命令注册、窗口与插件初始化 |
| 18 / 18 | `src-vite/src/components/Person.vue` / `src-tauri/src/t_face.rs` | 上游新增人物系统 vs 本地人脸模型/加速改动 |
| 13 | `src-vite/src/components/Content.vue` | 本地 Coordinator/shallowRef/avgColor/预取 vs 上游卡片标签/堆叠/O(1) 滚动/geometry |
| 10 / 9 / 6 | `t_cluster.rs` / `t_migration.rs` / `t_ai.rs` | 聚类、迁移版本、AI 加速与 ort features |
| 5 × 19 | `src-vite/src/locales/*.json` | 结构相似、可脚本化合并的重复冲突 |
| 6 / 1 / 1 | `.github/workflows/release.yml` / `pr-build.yml` / `scripts/download_models.ps1` | CI 与模型下载脚本 |
| binary | `README.md` | UTF-16LE BOM vs UTF-8 |

非文本冲突但必须人工裁决：`Cargo.toml`、`Cargo.lock`、`tauri.conf.json`、`capabilities/default.json`（merge-tree 自动合并成功，语义与约束冲突）。

---

## 2. 决策：推荐方案 A（子集 cherry-pick），备选方案 B（受控全量合并）

- **方案 A（推荐）**：在 `sync/upstream-subset` 分支按 5 批 cherry-pick，保留本地性能基线与依赖栈；对与本地正面重叠的优化只移植算法思想，不整体覆盖文件；大功能（People/编辑器/geoDB/堆叠卡片）暂缓至独立设计迁移重编号与依赖方案后再评估。
- **方案 B（备选，仅当明确要求完整合入上游）**：需先书面放宽「版本 0.0.13」「受保护配置文件零 diff」「README UTF-16LE BOM」三项约束，并接受 425+ 冲突块解决、依赖降级或重建、迁移 30↔46 重新编号；在独立 `sync/upstream-full-2027-01-01` 分支执行 `git merge --no-commit --no-ff upstream/main`，验证通过后单独评审，绝不直接落到 `main`。

---

## 3. 执行任务（后续按需逐项执行；本计划阶段全部为 unchecked）

### Task 0: 同步前准备

**Files:**
- 无源码改动；创建分支 `sync/upstream-subset`、备份数据库
- [ ] `git branch sync/upstream-subset main` 并切换；确认工作区干净
- [ ] 备份 `default.db*` / WAL / needs-check 到独立目录，记录 `PRAGMA user_version`
- [ ] 记录当前门禁基线：Rust 725 passed / 0 failed / 17 ignored，clippy 0；前端 `test:all` 610 passed；当前 0.0.13 MSI/便携包产物保留为回滚基线
- [ ] 打标签 `pre-upstream-sync` 指向当前 `main` HEAD

### Task 1: 第 1 批 — 低风险独立修复与文档

**Files:**
- `src-tauri/src/t_af_area.rs`、`src-tauri/src/t_heif.rs`、`src-tauri/src/t_jpeg.rs`、`src-tauri/src/t_libraw.rs`、`src-vite/src/components/FileInfo.vue`、docs/demo
- [ ] cherry-pick `912955da`（AF 点回退）、`264835c0`（HEIC ICC）、`f8fd319b`（CR3 内嵌预览与无损方向）、`233f5257`（FileInfo 旋转按钮）
- [ ] cherry-pick `084a8319`、`e515d579`、`b1d4bc68`、`45cabe3b`（docs/demo，不触碰受保护 `README.md`）
- [ ] 每笔跑 `cargo clippy` + 对应测试子集；整批跑全量门禁与 `scripts/build_windows_packages.ps1` 烟雾校验
- [ ] 提交并打标签 `post-upstream-sync-batch1`

### Task 2: 第 2 批 — 本地化字段级合并

**Files:**
- `src-vite/src/locales/*.json`（19 个语言包）
- [ ] 以 `en.json` 为键基准，对 `c7e88857`、`bada36bb`、`b50c8aeb` 等 locale 变更做字段级三方合并
- [ ] 禁止覆盖本地新增键；校验所有语言包 key 集合与 `en.json` 一致、JSON 合法
- [ ] 跑前端 typecheck + `test:all` + build；提交并打标签 `post-upstream-sync-batch2`

### Task 3: 第 3 批 — 安全与 ACL（必须成组）

**Files:**
- `src-tauri/src/main.rs`、`src-tauri/src/t_cmds.rs`、`src-tauri/src/t_utils.rs`、`src-tauri/capabilities/default.json`、`src-vite/src/common/api.js`、`src-vite/src/components/ExternalAppsDialog.vue`、`src-vite/src/components/PhotoMapView.vue`
- [ ] 评估并移植 `0e3f5b48`（CSP + 地图轨道文本显示）、`e5b66489`（链接/路径/应用启动/下载后端校验）、`859f7ad6`（独立 viewer，仅在不改 `tauri.conf.json` 版本与文件关联的前提下）
- [ ] **强制保留 `dialog:allow-ask` 与 `dialog:allow-confirm`**，防止设置页三个维护功能 ACL 回归
- [ ] 若引入 CSP，确认 `img-src` / `connect-src` 覆盖 `thumb:`、`http://thumb.localhost`、`preview:`、`asset:`、`ipc:` 与本地瓦片域名
- [ ] 跑 `.verify/audit9-contracts.py`（289 Rust 命令 / 282 `invoke` 全命中、ACL 与事件广播无断链）+ 全量门禁
- [ ] 提交并打标签 `post-upstream-sync-batch3`

### Task 4: 第 4 批 — 性能优化算法移植（不整体覆盖文件）

**Files:**
- `src-tauri/src/t_utils.rs`、`src-tauri/src/t_sqlite.rs`、`src-tauri/src/t_ai.rs`、`src-tauri/src/t_cmds.rs`、`src-vite/src/components/Content.vue`、`src-vite/src/components/GridView.vue`
- [ ] 逐项移植算法思想而非 cherry-pick 整文件：`2737b02e`（重扫批量查询/提交）、`12829675`（文件夹 mtime 跳过）、`f66734bc`（单遍流式发现）、`30389da1`（短路未变重扫）、`d32d2aee`（O(1) 深滚缓存/非阻塞 IPC）、`7778db27`（CLIP 并行与双缓冲）、`422dc890`（slot geometry 缓存与滚动恢复）
- [ ] 保留本地 `RevisionCache<T>`、`visibility_folder_subquery()`（`LIMIT -1` 物化）、`WAL_SOFT_CHECKPOINT_BYTES` 背压、`ContentQueryCoordinator`、`shallowRef`、虚拟槽位与 `layoutWorker` 语义
- [ ] 以等价性测试与 `EXPLAIN QUERY PLAN` 断言证明 SQL 改写结果集不变；跑全量门禁与 release 构建
- [ ] 提交并打标签 `post-upstream-sync-batch4`

### Task 5: 第 5 批 — 大功能暂缓清单（需独立设计，不自动执行）

**Files / 涉及提交：**
- People 全系列 `803685a3`..`f1d2637c`、`94ee1161`、`df1a5c1b`、`334adaee`、`171a9629`、`a219b597`
- 非破坏性图像编辑 `670e730b`；GPX/geoDB `3281c3c7`、`9462f010`；堆叠卡片 `2ca8fce5`、`bf07e301`；Takeout 导入 `aee5f5f3`；XMP 命名 `03d91f83`；标签过滤 `2c7f30e5`；独立 viewer 生命周期 `ba05f563`
- [ ] 前置设计：迁移 47+ 重编号与幂等 `ALTER TABLE` 方案、`ort` features 与 `load-dynamic` 共存方案、独立窗口 ACL 与 CSP 清单
- [ ] 若批准落地，每功能单独开分支、单独提交、单独验证，禁止一次性打包合并

---

## 4. 验证门禁（每批必跑）

1. Rust：`cargo clippy --all-targets -- -D warnings`；`cargo test -- --test-threads=1`（基线 725 passed / 0 failed / 17 ignored）。
2. 前端：`pnpm typecheck:vue`；`pnpm test:all`（基线 610 passed）；`pnpm build`。
3. 契约：`.verify/audit9-contracts.py`、`.verify/audit9-handlers.py`，确认命令注册、参数、ACL、事件名、窗口 label、跨窗口广播全部命中。
4. 迁移：在备份库副本上从 `user_version = 0` 与 `user_version = 46` 两条路径各执行 `check_and_migrate`，断言列与索引幂等、无 `user_version` 回退。
5. 门禁与打包：`scripts/build_windows_packages.ps1`，校验 MSI `ProductVersion 0.0.13`、File rows、便携 ZIP 与 `Lap.exe ep-status`。
6. 真实图库写入性验证：仅在用户明确同意并备份后单独执行。

---

## 5. 回滚注意事项

- 每批 cherry-pick 前后打轻量标签（`pre-upstream-sync` / `post-upstream-sync-batchN`），不 `--amend`；冲突中用 `git cherry-pick --abort`，已提交用 `git reset --hard <tag>`（限未推送分支）。
- **凡涉及 `t_migration.rs` 的批次必须先备份数据库**：`PRAGMA user_version` 升高不可逆，回滚代码后旧库会出现缺失列/表，必须配套数据库备份恢复而非仅代码回滚。
- 不改动 `origin/main` 与已发布的 0.0.13 Release 资产；回滚只影响本地同步分支。
- 若执行方案 B 全量合并，禁止 `--no-verify`，禁止在合并提交中顺手修改版本文件或 README 编码。

---

## 6. 附录：79 笔上游提交索引（按提交顺序）

风险等级定义：`HIGH` = 触及 56 个冲突文件且与本地 17 笔核心提交重叠，或触及 ≥5 个冲突文件；`MED` = 触及少量冲突文件但非本地核心改动区；`LOW` = 无冲突文件。该指标为累积重叠风险。分布：HIGH 61 / MED 10 / LOW 8。逐笔完整文件范围、潜在影响与冲突映射见 `.verify/upstream-merge-analysis.md`（本地辅助报告）。

| # | 提交 | 日期 | 提交信息 | 风险 |
|---|---|---|---|---|
| 01 | `b6ab9910` | 12-21 | feat(grid): add tags and people labels to Card View and Montage (#682) | HIGH |
| 02 | `ef29096d` | 12-22 | feat(montage): add custom page sizes, margins, and print presets (#676) | HIGH |
| 03 | `8aad9a2d` | 12-22 | fix(albums): keep album list intact when loading albums fails | HIGH |
| 04 | `1f807ad2` | 12-22 | feat(slideshow): add transition effects and configurable duration | HIGH |
| 05 | `0de87400` | 12-22 | fix(xmp): fall back to fsync on unsupported macOS filesystems (#691) | MED |
| 06 | `670e730b` | 12-22 | feat(image-editor): add non-destructive image edit versions | HIGH |
| 07 | `912955da` | 12-23 | feat(af): add point-based AF fallbacks for Nikon and other RAW formats (#692) | LOW |
| 08 | `803685a3` | 12-23 | feat(people): PR1 additive schema and lossless Beta data migration | HIGH |
| 09 | `1aa0b53f` | 12-23 | feat(people): PR2 incremental clustering engine and large-library performance | HIGH |
| 10 | `5051f4bc` | 12-23 | feat(people): PR3 person management backend commands | HIGH |
| 11 | `16cc7f62` | 12-23 | feat(people): PR4 frontend people management and de-beta UI | HIGH |
| 12 | `0cf8e0a9` | 12-23 | fix(people): migrate legacy libraries before creating new indexes | HIGH |
| 13 | `d116af5d` | 12-23 | fix(people): keep standard double-click quick preview in People view | HIGH |
| 14 | `9420b7d6` | 12-23 | fix(settings): make People always available and tidy People tab | HIGH |
| 15 | `86ae332f` | 12-23 | fix(people): refine recluster progress banner | MED |
| 16 | `de5a58e3` | 12-23 | feat(people): PR1 MWG-RS XMP face region read/write | HIGH |
| 17 | `ad432ebe` | 12-23 | feat(people): PR2 person groups and XMP group mapping | HIGH |
| 18 | `28e33402` | 12-23 | feat(people): PR3 manual face tagging | HIGH |
| 19 | `c7e88857` | 12-23 | fix(i18n): sync phase 2 keys with en.json | HIGH |
| 20 | `62664485` | 12-23 | feat(people): redesign viewer face overlay | HIGH |
| 21 | `83391471` | 12-24 | chore(people): finalize overlay tweaks and design specs | HIGH |
| 22 | `f1d2637c` | 12-24 | Merge People Phase 1 & Phase 2 into main | HIGH |
| 23 | `94ee1161` | 12-24 | feat(people): polish group management, favorites and localization | HIGH |
| 24 | `91dbbb38` | 12-25 | perf(scan): optimize album scanning performance and decouple background embeddings (#674) | HIGH |
| 25 | `28a227b3` | 12-25 | perf(ai): add CoreML/DirectML acceleration and batched background embeddings (#674) | HIGH |
| 26 | `3be002bc` | 12-25 | fix(ai): resume background embeddings on library switch and folder scan (#674) | HIGH |
| 27 | `03d91f83` | 12-25 | feat(xmp): add setting for new XMP sidecar naming convention (#673) | HIGH |
| 28 | `084a8319` | 12-25 | chore(docs): sync XMP sidecar naming and group mapping mocks in native demo | LOW |
| 29 | `e515d579` | 12-25 | docs: redesign landing page with modern layout, violet theme, and updated screenshots | LOW |
| 30 | `f8fd319b` | 12-26 | fix(raw): select full-size CR3 embedded JPEG and use lossless orientation (#700) | MED |
| 31 | `58393732` | 12-26 | fix(viewer): polish preview zoom cursor targeting and face overlay UX | MED |
| 32 | `5413f9b2` | 12-26 | perf(face): enable CoreML/DirectML acceleration for face embedding model | HIGH |
| 33 | `2b1a2a9f` | 12-27 | fix(face): fix RGB channel order, relax blur/confidence thresholds, and upgrade detector to det_10g | HIGH |
| 34 | `df1a5c1b` | 12-27 | feat(people): add unnamed person min-photo filter and update face icon | HIGH |
| 35 | `334adaee` | 12-27 | feat(people): add person birthday/age display, group badges, and streamlined header/empty state | HIGH |
| 36 | `bada36bb` | 12-27 | style(sidebar): unify empty-state layout, search visibility, and hints | HIGH |
| 37 | `ec10db52` | 12-27 | fix(theme): detect Linux system color scheme via XDG portal and gsettings (#703) | HIGH |
| 38 | `29d20632` | 12-27 | feat(gps): combine lat/lon into single input, add altitude editing, and polish search focus (#702) | HIGH |
| 39 | `aee5f5f3` | 12-27 | feat(metadata): add optional read-only Google Photos Takeout JSON sidecar import (#486) | HIGH |
| 40 | `9ffa0657` | 12-27 | feat(collection): add Quick Collection target toggle with Q shortcut and badge highlight (#471) | HIGH |
| 41 | `859f7ad6` | 12-28 | feat(viewer): add standalone media file viewer mode and OS file associations (#92) | HIGH |
| 42 | `ba05f563` | 12-28 | fix(viewer): polish standalone viewer lifecycle, shortcuts, histogram, and face box sync | HIGH |
| 43 | `f758fa3f` | 12-28 | Update README | HIGH |
| 44 | `264835c0` | 12-28 | fix(heif): preserve embedded ICC color profile in HEIC previews and thumbnails (#452) | LOW |
| 45 | `3281c3c7` | 12-28 | feat(map): display GPX tracks from folder and subfolders in Map View (#308) | HIGH |
| 46 | `2ca8fce5` | 12-28 | feat(grid): auto-group burst, bracket, and timelapse sequences into stack cards (#653) | HIGH |
| 47 | `bf07e301` | 12-28 | fix(grid): align sequence stack selection, preview, cover picking, and stacked card UI (#653) | HIGH |
| 48 | `9462f010` | 12-29 | feat(geo): replace cities.csv with compact binary geodb and 18-locale GeoNames i18n (#596) | HIGH |
| 49 | `21916ab7` | 12-29 | fix(viewer): use viewport-sized layout and decode before slideshow transitions (#701) | MED |
| 50 | `0e3f5b48` | 12-29 | fix(security): show map track names as text and set a content security policy (#706) | HIGH |
| 51 | `c8b52088` | 12-29 | refactor(map): inline textLabel helper into PhotoMapView (#706) | HIGH |
| 52 | `b1d4bc68` | 12-29 | feat(docs): add Chinese homepage translation and locale switcher | LOW |
| 53 | `87ac0de7` | 12-29 | fix: resolve pre-release audit findings across backend, frontend, CI, and docs demo | HIGH |
| 54 | `2c7f30e5` | 12-29 | feat(tags): exclude tags from the multi-tag filter (#709) | HIGH |
| 55 | `b50c8aeb` | 12-30 | style(ui): polish context menus, icons, face overlay actions, and i18n copy | HIGH |
| 56 | `e5b66489` | 12-30 | fix(security): validate links, paths, app launches and downloads in the backend (#707) | HIGH |
| 57 | `45cabe3b` | 12-30 | chore(docs): mock external app commands and rebuild native demo | LOW |
| 58 | `466e1331` | 12-30 | fix(viewer): zoom the photo instead of the whole UI on touchpad pinch (Linux) (#713) | HIGH |
| 59 | `ee22dab1` | 12-30 | chore(tauri): gate macOS-only imports and helpers | MED |
| 60 | `fdeea6cc` | 12-30 | fix(windows): avoid DirectML Level3 crash and gate macOS-only items | MED |
| 61 | `2f9d3584` | 12-30 | Merge branch 'main' of github.com:julyx10/lap | LOW |
| 62 | `ac5afc00` | 12-30 | fix(platform): gate command_stdout on macOS/Windows and use Level1 for Windows DirectML face model | HIGH |
| 63 | `0579b195` | 12-30 | ci(macos): retry Build and Sign once on transient codesign timestamp failures | MED |
| 64 | `9b821014` | 12-30 | fix(viewer): align face overlay for backend previews and stop FFmpeg upscaling | MED |
| 65 | `171a9629` | 12-30 | fix(people): validate existing faces and reconcile people after relink and scan | HIGH |
| 66 | `a219b597` | 12-30 | fix(people): hide 0/0 indexing progress and resolve stuck unprocessed counts | HIGH |
| 67 | `916f292a` | 12-31 | chore: record first_launch_at in app config | MED |
| 68 | `2737b02e` | 12-30 | perf(scan): batch SQLite lookups and commits when rescanning unchanged files (#715) | HIGH |
| 69 | `12829675` | 12-31 | perf(scan): skip unchanged folders by mtime during album rescan | HIGH |
| 70 | `f66734bc` | 12-30 | perf(scan): replace upfront album pre-count pass with single-pass streaming discovery (#719) | HIGH |
| 71 | `7778db27` | 12-30 | perf(ai): parallelize CLIP preprocessing and double-buffer background search embeddings (#717) | HIGH |
| 72 | `145d8ad3` | 12-30 | perf(scan): reuse single file handle and header buffer across Phase 1 metadata extraction (#718) | HIGH |
| 73 | `d32d2aee` | 12-30 | perf(grid): O(1) deep-scroll query caching, non-blocking IPC, and instant placeholders (#721) | HIGH |
| 74 | `075f4adf` | 12-30 | perf(raw): optimize LibRaw streaming I/O, embedded previews, and RAW decode pipeline (#716) | HIGH |
| 75 | `9701aa70` | 12-31 | fix(build): ungate file_id on Unix and add perf summary logs | HIGH |
| 76 | `30389da1` | 12-31 | perf(scan): short-circuit unchanged album rescan and keep scanning phase until finished | HIGH |
| 77 | `fd33d1f7` | 12-31 | fix(ui): polish search history delete, face index status, sequence EXIF filter, and grid scroll anchoring | HIGH |
| 78 | `233f5257` | 12-31 | feat(info): add rotate button to FileInfo preview thumbnail | LOW |
| 79 | `422dc890` | 12-31 | fix(grid): cache view slot geometry and mask scroll restore to prevent flash and jitter | HIGH |
