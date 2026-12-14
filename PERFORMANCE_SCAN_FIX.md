# 卡顿修复：实测根因与改动清单

真实库：`%LOCALAPPDATA%\com.julyx10.lap\libraries\default.db`，`afiles` 406,208 行 / 1.74 GB，58 列，含 2 KB `embeds` BLOB。24 个索引齐全（不是索引问题）。

## 实测（只读，`python .verify/db_timing2.py <db>`）

| 查询 | 耗时 |
|---|---|
| `SELECT * ... ORDER BY id LIMIT 200 OFFSET 0` | 3.5 ms |
| `OFFSET 100000` | 806 ms |
| `OFFSET 300000` | 1841 ms |
| `WHERE id > 300000 ORDER BY id LIMIT 200`（键集） | **1.5 ms** |
| `SELECT count(*) WHERE file_type=1` | 17.8 ms |

执行计划：`ORDER BY id LIMIT ? OFFSET ?` → `SCAN afiles`，每翻一页都要顺序读掉 offset 行"胖行"。

## 结论

**所有图片视图共用 `LIMIT ? OFFSET ?` 深分页**，这是"凡是能看图的界面都卡"的统一根因。翻得越深越卡，与视图本身无关。

## 改动清单（按顺序，落点已定位）

1. `src-tauri/src/t_sqlite.rs` 的 6 处分页构造器（约 4278 / 4360 / 6319 / 6549 / 7532 / 7615 行）：
   - 把 `LIMIT ? OFFSET ?` 换成键集：`WHERE (sort_key, id) > (?, ?) ORDER BY sort_key, id LIMIT ?`；
   - 排序键与 `id` 组成复合游标，前端只回传"上一屏最后一条的 (sort_key, id)"。
2. 列表投影已经核查过：`build_base_query()` 是显式列清单（不是 `SELECT *`），`embeds` 只用 `CASE WHEN a.embeds IS NOT NULL` 转成 `has_embedding`，所以**不存在"胖行"问题**，行宽不是本次优化的着力点。真正的收益全部来自第 1 项的分页方式。
3. 前端（`src-vite`）取数协议：`offset` → `cursor { sortKey, id }`；虚拟滚动组件保留，只换取数参数。
4. `count_folder`（`t_cmds.rs:933` → `t_utils::count_folder_files*`）改为 SQL 计数 + `(path, mtime)` 缓存；实测 SQL 计数 17.8 ms，递归 WalkDir 是秒级。
5. 缩略图批量 IPC + 可视区预取（当前每张一次命令、且缓存目录在图库盘上，随机 IO）。

## 验收标准

- 任意深度翻页 ≤ 5 ms（用同一真库跑 `db_timing2.py` 对照）；
- 打开"编辑相册/导入整理"对话框 < 100 ms（不再 WalkDir）；
- 40 万库滚动无白屏、无秒级卡顿。

## 备注

release 构建当前失败（`build.rs` 的 libheif cmake 步骤，debug 通过、release 不过，日志 `.verify/rel3.log`），按用户要求放到最后处理。
