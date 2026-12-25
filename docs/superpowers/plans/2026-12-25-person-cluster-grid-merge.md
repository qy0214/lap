# 人物簇网格与多选合并：实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 主区默认显示所有聚类的人脸簇网格，点格子进入该人物的全部照片，网格上支持多选批量合并并可整批撤销。

**Architecture:** 新增 `usePersonBrowse` composable 持有会话级 `level`（grid/photos）与共享 `search`；主区 `Content.vue` 按 `level` 在新组件 `PersonGrid.vue` 与现有文件网格之间二选一。后端把「一次合并多个人物」收敛为唯一原语 `Person::merge_batch`，侧栏单合并 = 批次大小 1，因此撤销天然按批次工作。

**Tech Stack:** Tauri 2 (Rust + rusqlite)、Vue 3 Composition API + TypeScript、Tailwind/DaisyUI、vitest + @vue/test-utils、node:test。

## Global Constraints

- **不新增任何依赖**（零供应链）。
- **不推送、不发布**；所有提交只留在本地。
- 真实图库文件**只读**；不得改动 `%LOCALAPPDATA%\com.julyx10.lap` 下的真实 profile。
- Rust 测试**必须单线程**：`cargo test --lib -- --test-threads=1`（并行会 flaky）。
- clippy 必须零警告：`cargo clippy --all-targets --message-format short -- -D warnings`。
- cast 棘轮只降不升（基线 34/36/53）：`powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_cast_ratchet.ps1`。
- unwrap 棘轮 ≤ 166（当前 154）：`python scripts\count_unwraps.py --check`。
- 前端门禁：`powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_frontend_gates.ps1`（覆盖 typecheck / typecheck:js / typecheck:vue / test:all / test:component / test:locales / build）。
- 新增用户可见文案必须同步 **19 个 locale**：`src-vite/src/locales/`（zh-TW, zh-CN, vi, uk, tr, ru, pt, pl, nl, ko, ja, it, hu, fr, es, en, de, cs, ar）。`test:locales` 是硬门禁。
- **本计划拥有迁移 38**（`person_merge_history.batch_id`）。P0-1 的 `cluster_snapshots` / `persons.reviewed_at` 迁移顺延为 39（P0-1 计划待改，不在本计划内）。
- 不做 AB 开关、不做回退兼容层。
- 提交信息用英文，格式 `type(scope): description`。
- 每次提交前 `git status --short` 必须干净（除本次改动文件）。

## File Structure

| 文件 | 动作 | 职责 |
|---|---|---|
| `src-tauri/src/t_migration.rs` | 改 | 迁移 38：`person_merge_history.batch_id` |
| `src-tauri/src/t_sqlite/person.rs` | 改 | `merge_batch` / `undo_last_merge_batch` 原语 + 内联测试模块 |
| `src-tauri/src/t_cmds.rs` | 改 | `merge_persons_batch` 命令；`merge_persons` / `undo_last_person_merge` 改为委托 |
| `src-tauri/src/lib.rs` | 改 | 注册 `merge_persons_batch` |
| `src-vite/src/common/api.js` | 改 | `mergePersonsBatch`、`undoLastPersonMerge` 返回值语义 |
| `src-vite/src/composables/usePersonBrowse.ts` | 新建 | `level` / `search` 会话状态与迁移规则 |
| `src-vite/src/components/PersonGrid.vue` | 新建 | 簇网格渲染、增量加载、复选框多选、工具条 |
| `src-vite/src/components/PersonMergeDialog.vue` | 新建 | 合并保留者选择 + 可选改名 |
| `src-vite/src/components/Content.vue` | 改 | 主区二选一渲染 + 「← 返回网格」 |
| `src-vite/src/components/Person.vue` | 改 | 共享搜索词、`selectPerson` 走 composable、撤销返回值适配 |
| `src-vite/src/locales/*.json` | 改（19 语） | 新文案 |
| `src-vite/tests/components/usePersonBrowse.test.js` | 新建 | 层级迁移规则测试 |
| `src-vite/tests/components/personGrid.test.js` | 新建 | 网格多选与工具条测试 |
| `src-vite/tests/components/personMergeDialog.test.js` | 新建 | 合并弹框测试 |

---

### Task 1: 批次合并后端原语

**Files:**
- Modify: `src-tauri/src/t_migration.rs`（迁移列表 + `check_and_migrate` 的版本分支）
- Modify: `src-tauri/src/t_sqlite/person.rs`（替换 `merge` / `undo_last_merge`，新增内联测试模块）

**Interfaces:**
- Consumes: 无（本任务是链条起点）
- Produces:
  - `t_sqlite::PersonMergeOutcome { batch_id: String, target_id: i64, merged_persons: usize, moved_faces: usize }`（`pub`，可序列化）
  - `t_sqlite::Person::merge_batch_with_conn(conn: &Connection, source_ids: &[i64], target_id: i64, new_name: Option<&str>) -> Result<PersonMergeOutcome, String>`
  - `t_sqlite::Person::merge_batch(source_ids: Vec<i64>, target_id: i64, new_name: Option<&str>) -> Result<PersonMergeOutcome, String>`
  - `t_sqlite::Person::undo_last_merge_batch_with_conn(conn: &Connection) -> Result<usize, String>`（返回还原的人物数）
  - `t_sqlite::Person::undo_last_merge_batch() -> Result<usize, String>`
  - `t_sqlite::Person::update_thumbnail_with_conn(conn: &Connection, person_id: i64) -> Result<(), String>`

- [ ] **Step 1: 写失败的测试**

在 `src-tauri/src/t_sqlite/person.rs` 文件**末尾**追加内联测试模块。注意：`mod tests;` 会解析到 `src/t_sqlite/person/tests.rs`，所以必须写成内联 `#[cfg(test)] mod tests { ... }`。

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    /// A throwaway catalog so the merge logic runs against a real schema
    /// instead of the developer's own library.
    struct TestCatalog(std::path::PathBuf);

    impl Drop for TestCatalog {
        fn drop(&mut self) {
            crate::t_sqlite::TEST_DB_PATH.with(|path| path.replace(None));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_catalog(tag: &str) -> (TestCatalog, Connection) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("lap-merge-batch-{tag}-{unique}"));
        std::fs::create_dir(&dir).unwrap();
        let guard = TestCatalog(dir);
        crate::t_sqlite::TEST_DB_PATH.with(|path| {
            path.replace(Some(guard.0.join("catalog.db").to_str().unwrap().into()))
        });
        let conn = crate::t_sqlite::open_conn().unwrap();
        conn.execute_batch(
            "CREATE TABLE persons (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT,
                cover_face_id INTEGER,
                thumbnail BLOB,
                created_at INTEGER,
                name_source INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE faces (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_id INTEGER NOT NULL,
                bbox TEXT,
                embedding BLOB,
                person_id INTEGER,
                created_at INTEGER
             );
             CREATE TABLE person_merge_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source_id INTEGER NOT NULL,
                source_name TEXT,
                source_name_source INTEGER NOT NULL DEFAULT 0,
                target_id INTEGER NOT NULL,
                face_ids TEXT NOT NULL,
                merged_at INTEGER NOT NULL,
                batch_id TEXT
             );",
        )
        .unwrap();
        (guard, conn)
    }

    fn insert_person(conn: &Connection, id: i64, name: &str, name_source: i64) {
        conn.execute(
            "INSERT INTO persons (id, name, name_source) VALUES (?1, ?2, ?3)",
            params![id, name, name_source],
        )
        .unwrap();
    }

    fn insert_face(conn: &Connection, id: i64, person_id: i64) {
        conn.execute(
            "INSERT INTO faces (id, file_id, person_id) VALUES (?1, ?2, ?3)",
            params![id, id, person_id],
        )
        .unwrap();
    }

    fn face_owner(conn: &Connection, face_id: i64) -> Option<i64> {
        conn.query_row(
            "SELECT person_id FROM faces WHERE id = ?1",
            params![face_id],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn person_exists(conn: &Connection, id: i64) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM persons WHERE id = ?1)",
            params![id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
            != 0
    }

    fn person_name(conn: &Connection, id: i64) -> Option<String> {
        conn.query_row(
            "SELECT name FROM persons WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn name_source(conn: &Connection, id: i64) -> i64 {
        conn.query_row(
            "SELECT COALESCE(name_source, 0) FROM persons WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn history_batch_ids(conn: &Connection) -> Vec<Option<String>> {
        let mut stmt = conn
            .prepare("SELECT batch_id FROM person_merge_history ORDER BY id ASC")
            .unwrap();
        let rows = stmt
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    }

    #[test]
    fn merge_batch_moves_every_face_into_the_target_and_deletes_the_sources() {
        let (_catalog, conn) = test_catalog("move");
        insert_person(&conn, 1, "Person 1", 1);
        insert_person(&conn, 2, "Person 2", 1);
        insert_person(&conn, 3, "Person 3", 1);
        insert_face(&conn, 10, 1);
        insert_face(&conn, 11, 1);
        insert_face(&conn, 20, 2);
        insert_face(&conn, 30, 3);

        let outcome = Person::merge_batch_with_conn(&conn, &[1, 2], 3, None).unwrap();

        assert_eq!(outcome.target_id, 3);
        assert_eq!(outcome.merged_persons, 2);
        assert_eq!(outcome.moved_faces, 3);
        assert_eq!(face_owner(&conn, 10), Some(3));
        assert_eq!(face_owner(&conn, 11), Some(3));
        assert_eq!(face_owner(&conn, 20), Some(3));
        assert_eq!(face_owner(&conn, 30), Some(3));
        assert!(!person_exists(&conn, 1));
        assert!(!person_exists(&conn, 2));
        assert!(person_exists(&conn, 3));
    }

    #[test]
    fn merge_batch_writes_one_shared_batch_id_per_history_row() {
        let (_catalog, conn) = test_catalog("batch");
        insert_person(&conn, 1, "Person 1", 1);
        insert_person(&conn, 2, "Person 2", 1);
        insert_person(&conn, 3, "Person 3", 1);
        insert_face(&conn, 10, 1);
        insert_face(&conn, 20, 2);
        insert_face(&conn, 30, 3);

        let outcome = Person::merge_batch_with_conn(&conn, &[1, 2], 3, None).unwrap();

        let batch_ids = history_batch_ids(&conn);
        assert_eq!(batch_ids.len(), 2);
        assert_eq!(batch_ids[0], Some(outcome.batch_id.clone()));
        assert_eq!(batch_ids[1], Some(outcome.batch_id.clone()));
    }

    #[test]
    fn merge_batch_keeps_the_meaningful_source_name_when_the_target_is_generated() {
        let (_catalog, conn) = test_catalog("inherit");
        insert_person(&conn, 1, "Alice", 0);
        insert_person(&conn, 2, "Person 2", 1);
        insert_face(&conn, 10, 1);
        insert_face(&conn, 20, 2);

        Person::merge_batch_with_conn(&conn, &[1], 2, None).unwrap();

        assert_eq!(person_name(&conn, 2), Some("Alice".to_string()));
        assert_eq!(name_source(&conn, 2), 0);
    }

    #[test]
    fn merge_batch_applies_an_explicit_name_as_user_authored() {
        let (_catalog, conn) = test_catalog("rename");
        insert_person(&conn, 1, "Person 1", 1);
        insert_person(&conn, 2, "Person 2", 1);
        insert_face(&conn, 10, 1);
        insert_face(&conn, 20, 2);

        Person::merge_batch_with_conn(&conn, &[1], 2, Some("  Bob  ")).unwrap();

        assert_eq!(person_name(&conn, 2), Some("Bob".to_string()));
        assert_eq!(name_source(&conn, 2), 0);
    }

    #[test]
    fn merge_batch_rejects_invalid_input_without_writing_anything() {
        let (_catalog, conn) = test_catalog("invalid");
        insert_person(&conn, 1, "Person 1", 1);
        insert_person(&conn, 2, "Person 2", 1);
        insert_face(&conn, 10, 1);
        insert_face(&conn, 20, 2);

        assert!(Person::merge_batch_with_conn(&conn, &[], 2, None).is_err());
        assert!(Person::merge_batch_with_conn(&conn, &[1, 1], 2, None).is_err());
        assert!(Person::merge_batch_with_conn(&conn, &[1, 2], 2, None).is_err());
        assert!(Person::merge_batch_with_conn(&conn, &[1], 99, None).is_err());
        assert!(Person::merge_batch_with_conn(&conn, &[2, 99], 1, None).is_err());

        assert!(person_exists(&conn, 1));
        assert!(person_exists(&conn, 2));
        assert_eq!(face_owner(&conn, 10), Some(1));
        assert_eq!(face_owner(&conn, 20), Some(2));
        assert!(history_batch_ids(&conn).is_empty());
    }

    #[test]
    fn merge_batch_rejects_a_source_without_faces() {
        let (_catalog, conn) = test_catalog("empty");
        insert_person(&conn, 1, "Person 1", 1);
        insert_person(&conn, 2, "Person 2", 1);
        insert_face(&conn, 20, 2);

        assert!(Person::merge_batch_with_conn(&conn, &[1], 2, None).is_err());
        assert!(person_exists(&conn, 1));
        assert_eq!(face_owner(&conn, 20), Some(2));
    }

    #[test]
    fn undo_restores_the_whole_batch_at_once() {
        let (_catalog, conn) = test_catalog("undo");
        insert_person(&conn, 1, "Alice", 0);
        insert_person(&conn, 2, "Person 2", 1);
        insert_person(&conn, 3, "Person 3", 1);
        insert_face(&conn, 10, 1);
        insert_face(&conn, 20, 2);
        insert_face(&conn, 30, 3);

        Person::merge_batch_with_conn(&conn, &[1, 2], 3, None).unwrap();
        let restored = Person::undo_last_merge_batch_with_conn(&conn).unwrap();

        assert_eq!(restored, 2);
        assert!(history_batch_ids(&conn).is_empty());
        // Every merged face now belongs to a restored person, not the target.
        assert!(face_owner(&conn, 10).is_some());
        assert!(face_owner(&conn, 20).is_some());
        assert_eq!(face_owner(&conn, 30), Some(3));
        let names: Vec<Option<String>> = vec![person_name(&conn, 1), person_name(&conn, 2)];
        assert!(names.contains(&Some("Alice".to_string())));
        assert!(names.contains(&Some("Person 2".to_string())));
    }

    #[test]
    fn undo_still_restores_a_legacy_row_without_a_batch_id() {
        let (_catalog, conn) = test_catalog("legacy");
        insert_person(&conn, 1, "Person 1", 1);
        insert_person(&conn, 2, "Person 2", 1);
        insert_face(&conn, 10, 1);
        insert_face(&conn, 20, 2);
        conn.execute(
            "INSERT INTO person_merge_history (source_id, source_name, source_name_source, target_id, face_ids, merged_at)
             VALUES (1, 'Person 1', 1, 2, '[10]', 0)",
            [],
        )
        .unwrap();

        let restored = Person::undo_last_merge_batch_with_conn(&conn).unwrap();

        assert_eq!(restored, 1);
        assert!(history_batch_ids(&conn).is_empty());
        assert!(face_owner(&conn, 10).is_some());
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev
. .\.tools\pcargo.ps1
cargo test --lib t_sqlite::person::tests -- --test-threads=1
```
Expected: FAIL —— 编译错误提示 `merge_batch_with_conn` / `undo_last_merge_batch_with_conn` 未定义。

- [ ] **Step 3: 加迁移 38**

在 `src-tauri/src/t_migration.rs` 的 `get_migrations()` 里，紧跟迁移 37 之后追加：

```rust
        Migration {
            version: 38,
            description: "Group person merges into undoable batches",
            sql: "ALTER TABLE person_merge_history ADD COLUMN batch_id TEXT;",
        },
```

在 `check_and_migrate()` 的版本分支里，紧跟 `} else if migration.version == 37 {` 那一段之后插入：

```rust
            } else if migration.version == 38 {
                if table_has_column(conn, "person_merge_history")
                    && !table_has_column(conn, "person_merge_history", "batch_id")?
                {
                    conn.execute(
                        "ALTER TABLE person_merge_history ADD COLUMN batch_id TEXT",
                        [],
                    )
                    .map_err(|e| format!("Migration 38 failed adding batch_id: {e}"))?;
                }
```

- [ ] **Step 4: 实现批次合并原语**

在 `src-tauri/src/t_sqlite/person.rs` 里：

(a) 在 `pub struct Person` 之后新增结果结构：

```rust
/// Outcome of one batch merge. Every merged source shares one `batch_id`, so
/// the whole batch can be undone with a single action.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PersonMergeOutcome {
    pub batch_id: String,
    pub target_id: i64,
    pub merged_persons: usize,
    pub moved_faces: usize,
}
```

(b) 新增批次 id 生成器（模块级私有函数，放在 `impl Person` 之外）：

```rust
/// Batch ids group the history rows of one multi-person merge so the whole
/// batch can be undone with a single action. The timestamp keeps ids unique
/// across restarts, the counter separates batches created in the same
/// nanosecond.
fn new_merge_batch_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    format!("b{nanos}-{}", COUNTER.fetch_add(1, Ordering::Relaxed))
}
```

(c) 用下面的实现**替换**现有的 `pub fn merge(source_id: i64, target_id: i64) -> Result<usize, String>`（该函数只被 `t_cmds::merge_persons` 调用；删掉它可以避免两套合并实现）：

```rust
    /// Merge several source persons into one target person in a single
    /// transaction. Every source is recorded under one shared `batch_id`, so
    /// the whole batch can be undone at once.
    pub fn merge_batch(
        source_ids: Vec<i64>,
        target_id: i64,
        new_name: Option<&str>,
    ) -> Result<PersonMergeOutcome, String> {
        let conn = open_conn()?;
        Self::merge_batch_with_conn(&conn, &source_ids, target_id, new_name)
    }

    /// Connection-scoped variant of `merge_batch`, so the merge logic can be
    /// exercised against a throwaway catalog in tests.
    pub fn merge_batch_with_conn(
        conn: &Connection,
        source_ids: &[i64],
        target_id: i64,
        new_name: Option<&str>,
    ) -> Result<PersonMergeOutcome, String> {
        if source_ids.is_empty() {
            return Err("Cannot merge without a source person".to_string());
        }
        let mut seen: Vec<i64> = Vec::with_capacity(source_ids.len());
        for source_id in source_ids {
            if *source_id == target_id {
                return Err(format!("Person {target_id} cannot be merged into itself"));
            }
            if seen.contains(source_id) {
                return Err(format!("Person {source_id} is listed twice in the merge"));
            }
            seen.push(*source_id);
        }

        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;

        let target_row: Option<(Option<String>, i64)> = tx
            .query_row(
                "SELECT name, COALESCE(name_source, 0) FROM persons WHERE id = ?1",
                params![target_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((target_name, target_name_source)) = target_row else {
            return Err(format!("Person {target_id} not found"));
        };

        struct SourceInfo {
            id: i64,
            name: Option<String>,
            name_source: i64,
            face_ids: Vec<i64>,
        }
        let mut sources: Vec<SourceInfo> = Vec::with_capacity(source_ids.len());
        for source_id in source_ids {
            let row: Option<(Option<String>, i64)> = tx
                .query_row(
                    "SELECT name, COALESCE(name_source, 0) FROM persons WHERE id = ?1",
                    params![source_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let Some((name, name_source)) = row else {
                return Err(format!("Person {source_id} not found"));
            };
            let face_ids: Vec<i64> = {
                let mut stmt = tx
                    .prepare("SELECT id FROM faces WHERE person_id = ?1")
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(params![source_id], |row| row.get::<_, i64>(0))
                    .map_err(|e| e.to_string())?;
                rows.collect::<Result<Vec<i64>, _>>()
                    .map_err(|e| e.to_string())?
            };
            if face_ids.is_empty() {
                return Err(format!("Person {source_id} has no faces to merge"));
            }
            sources.push(SourceInfo {
                id: *source_id,
                name,
                name_source,
                face_ids,
            });
        }

        // A generated name (auto number or folder derived) never overrides a
        // name the user or the folder provided.
        let is_generated = |name: &Option<String>, source: i64| {
            source == 1
                || name
                    .as_deref()
                    .is_none_or(|value| value.trim().is_empty() || is_generated_person_name(value))
        };
        let mut final_name = target_name.clone();
        let mut final_name_source = target_name_source;
        match new_name.map(str::trim).filter(|value| !value.is_empty()) {
            Some(requested) => {
                final_name = Some(requested.to_string());
                final_name_source = 0;
            }
            None => {
                if is_generated(&target_name, target_name_source) {
                    for source in &sources {
                        if !is_generated(&source.name, source.name_source) {
                            final_name = source.name.clone();
                            final_name_source = source.name_source;
                            break;
                        }
                    }
                }
            }
        }

        let batch_id = new_merge_batch_id();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);

        let mut moved_faces = 0usize;
        for source in &sources {
            moved_faces += tx
                .execute(
                    "UPDATE faces SET person_id = ?1 WHERE person_id = ?2",
                    params![target_id, source.id],
                )
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM persons WHERE id = ?1", params![source.id])
                .map_err(|e| e.to_string())?;
            let face_ids_json =
                serde_json::to_string(&source.face_ids).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT INTO person_merge_history (source_id, source_name, source_name_source, target_id, face_ids, merged_at, batch_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    source.id,
                    source.name,
                    source.name_source,
                    target_id,
                    face_ids_json,
                    now,
                    batch_id
                ],
            )
            .map_err(|e| e.to_string())?;
        }

        tx.execute(
            "UPDATE persons SET name = ?1, name_source = ?2 WHERE id = ?3",
            params![final_name, final_name_source, target_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;

        // The cover is a cache: a failed refresh must not undo a committed
        // merge.
        if let Err(error) = Self::update_thumbnail_with_conn(conn, target_id) {
            crate::t_log::lap_warn!("person thumbnail not refreshed after merge: {error}");
        }

        Ok(PersonMergeOutcome {
            batch_id,
            target_id,
            merged_persons: sources.len(),
            moved_faces,
        })
    }
```

(d) 用下面的实现**替换**现有的 `pub fn undo_last_merge() -> Result<bool, String>`（同样只被 `t_cmds::undo_last_person_merge` 调用）：

```rust
    /// Undo the most recent merge: every history row that shares the latest
    /// row's `batch_id` is restored together. Legacy rows without a batch id
    /// are restored on their own.
    pub fn undo_last_merge_batch() -> Result<usize, String> {
        let conn = open_conn()?;
        Self::undo_last_merge_batch_with_conn(&conn)
    }

    /// Connection-scoped variant of `undo_last_merge_batch`.
    pub fn undo_last_merge_batch_with_conn(conn: &Connection) -> Result<usize, String> {
        let latest: Option<(i64, Option<String>)> = conn
            .query_row(
                "SELECT id, batch_id FROM person_merge_history ORDER BY id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((latest_id, batch_id)) = latest else {
            return Ok(0);
        };

        let history_sql = "SELECT id, source_id, source_name, source_name_source, target_id, face_ids
                           FROM person_merge_history";
        let (sql, params): (&str, Vec<Box<dyn rusqlite::ToSql>>) = match batch_id {
            Some(ref batch) => (
                &format!("{history_sql} WHERE batch_id = ?1 ORDER BY id ASC"),
                vec![Box::new(batch.clone())],
            ),
            None => (
                &format!("{history_sql} WHERE id = ?1"),
                vec![Box::new(latest_id)],
            ),
        };
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows: Vec<(i64, i64, Option<String>, i64, i64, String)> = stmt
            .query_map(params.as_slice(), |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        drop(stmt);

        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let mut restored = 0usize;
        for (history_id, _source_id, source_name, source_name_source, target_id, face_ids_json) in
            rows
        {
            let face_ids: Vec<i64> = serde_json::from_str(&face_ids_json).unwrap_or_default();
            if face_ids.is_empty() {
                tx.execute(
                    "DELETE FROM person_merge_history WHERE id = ?1",
                    params![history_id],
                )
                .map_err(|e| e.to_string())?;
                continue;
            }
            // Recreate the source person with a fresh id so auto-name
            // numbering and any stale references stay stable.
            let restored_id: i64 = tx
                .query_row(
                    "INSERT INTO persons (id, name, name_source, created_at)
                     VALUES ((SELECT MAX(id) + 1 FROM persons), ?1, ?2, ?3)
                     RETURNING id",
                    params![
                        source_name,
                        source_name_source,
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_secs() as i64)
                    ],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            for face_id in &face_ids {
                tx.execute(
                    "UPDATE faces SET person_id = ?1 WHERE id = ?2 AND person_id = ?3",
                    params![restored_id, face_id, target_id],
                )
                .map_err(|e| e.to_string())?;
            }
            tx.execute(
                "DELETE FROM person_merge_history WHERE id = ?1",
                params![history_id],
            )
            .map_err(|e| e.to_string())?;
            restored += 1;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(restored)
    }
```

(e) 新增 `update_thumbnail_with_conn`，并让现有的 `update_thumbnail` 委托给它：

```rust
    /// Update thumbnail for a specific person
    #[allow(dead_code)]
    pub fn update_thumbnail(person_id: i64) -> Result<(), String> {
        let conn = open_conn()?;
        Self::update_thumbnail_with_conn(&conn, person_id)
    }

    /// Connection-scoped variant of `update_thumbnail`.
    pub fn update_thumbnail_with_conn(
        conn: &Connection,
        person_id: i64,
    ) -> Result<(), String> {
        let cover_face_id: Option<i64> = conn
            .query_row(
                "SELECT cover_face_id FROM persons WHERE id = ?1",
                params![person_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();

        let thumbnail = Self::generate_thumbnail(conn, person_id, cover_face_id)?;
        conn.execute(
            "UPDATE persons SET thumbnail = ?1 WHERE id = ?2",
            params![thumbnail, person_id],
        )
        .map_err(|e| e.to_string())?;

        Ok(())
    }
```

- [ ] **Step 5: 运行测试确认通过**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev
. .\.tools\pcargo.ps1
cargo test --lib t_sqlite::person::tests -- --test-threads=1
```
Expected: PASS —— 8 个测试全绿。

再跑全量与棘轮：
```powershell
cargo test --lib -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
python scripts\count_unwraps.py --check
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_cast_ratchet.ps1
```
Expected: 全部通过。**unwrap 棘轮不得上升**（基线 154，上限 166）：新增测试里的 `unwrap()` 若被棘轮脚本计入，就把断言改成 `expect(...)` 之外的写法（例如用 `assert!(x.is_ok())` 再取值），不要调高棘轮基线。

- [ ] **Step 6: 提交**

```powershell
git add src-tauri/src/t_migration.rs src-tauri/src/t_sqlite/person.rs
git commit -m "feat(person): add batch merge and batch undo primitives"
```

---

### Task 2: 命令层与前端 API 封装

**Files:**
- Modify: `src-tauri/src/t_cmds.rs`（`merge_persons_batch` 新命令；`merge_persons` / `undo_last_person_merge` 改为委托）
- Modify: `src-tauri/src/lib.rs`（注册新命令）
- Modify: `src-vite/src/common/api.js`

**Interfaces:**
- Consumes: Task 1 的 `t_sqlite::Person::merge_batch` / `undo_last_merge_batch`
- Produces:
  - `t_cmds::merge_persons_batch(source_ids: Vec<i64>, target_id: i64, new_name: Option<String>) -> Result<t_sqlite::PersonMergeOutcome, String>`
  - `t_cmds::merge_persons(source_id: i64, target_id: i64) -> Result<usize, String>`（签名与返回值不变，内部委托）
  - `t_cmds::undo_last_person_merge() -> Result<usize, String>`（**返回值语义变为「还原的人物数」**）
  - `api.js`：`mergePersonsBatch(sourceIds, targetId, newName) -> Promise<{ batch_id, target_id, merged_persons, moved_faces }>`（失败时 **reject**，不吞错）
  - `api.js`：`undoLastPersonMerge() -> Promise<number>`（0 = 没有可撤销的）

- [ ] **Step 1: 加命令**

在 `src-tauri/src/t_cmds.rs` 里，把现有的 `merge_persons` 命令替换为下面这段：

```rust
/// Merge several persons into one target person in a single transaction.
/// Every source shares one batch id, so the whole merge can be undone at once.
#[tauri::command]
pub fn merge_persons_batch(
    source_ids: Vec<i64>,
    target_id: i64,
    new_name: Option<String>,
) -> Result<t_sqlite::PersonMergeOutcome, String> {
    t_sqlite::Person::merge_batch(source_ids, target_id, new_name.as_deref())
        .map_err(|e| format!("Error while merging persons: {e}"))
}

/// merge source person into target person (moves all faces and deletes source)
#[tauri::command]
pub fn merge_persons(source_id: i64, target_id: i64) -> Result<usize, String> {
    t_sqlite::Person::merge_batch(vec![source_id], target_id, None)
        .map(|outcome| outcome.moved_faces)
        .map_err(|e| format!("Error while merging persons: {e}"))
}
```

把 `undo_last_person_merge` 命令替换为：

```rust
/// Undo the most recent merge batch. Returns how many persons were restored.
#[tauri::command]
pub fn undo_last_person_merge() -> Result<usize, String> {
    t_sqlite::Person::undo_last_merge_batch()
        .map_err(|e| format!("Error while undoing person merge: {e}"))
}
```

- [ ] **Step 2: 注册命令**

在 `src-tauri/src/lib.rs` 的 `invoke_handler` 列表里，紧跟 `t_cmds::merge_persons,` 之后加一行：

```rust
            t_cmds::merge_persons_batch,
```

- [ ] **Step 3: 前端 API 封装**

在 `src-vite/src/common/api.js` 里，把 `undoLastPersonMerge` 替换为：

```javascript
// undo the most recent person merge batch; returns how many persons were restored
export async function undoLastPersonMerge() {
  return await invoke('undo_last_person_merge');
}
```

并在 `mergePersons` 之后新增：

```javascript
// merge several persons into one target person.
// The promise rejects on failure so the caller can show the reason.
export async function mergePersonsBatch(sourceIds, targetId, newName) {
  return await invoke('merge_persons_batch', {
    sourceIds,
    targetId,
    newName: newName ?? null,
  });
}
```

- [ ] **Step 4: 编译与门禁**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev
. .\.tools\pcargo.ps1
cargo test --lib -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_frontend_gates.ps1
```
Expected: 全部通过。此时左栏的 `if (undone)` 仍然能编译（数字也是 truthy），但语义不对，Task 6 会修正；在此之前不要依赖撤销的返回值。

- [ ] **Step 5: 提交**

```powershell
git add src-tauri/src/t_cmds.rs src-tauri/src/lib.rs src-vite/src/common/api.js
git commit -m "feat(person): expose the batch merge command to the frontend"
```

---

### Task 3: `usePersonBrowse` 会话状态

**Files:**
- Create: `src-vite/src/composables/usePersonBrowse.ts`
- Create: `src-vite/tests/components/usePersonBrowse.test.js`

**Interfaces:**
- Consumes: `@/common/config` 的 `config` / `libConfig`、`@/common/constants` 的 `SIDEBAR`
- Produces:
  - `usePersonBrowse() => { level: Ref<'grid' | 'photos'>, search: Ref<string>, showGrid: ComputedRef<boolean>, openPerson(personId: number, personName?: string | null): void, backToGrid(): void, reset(): void, revision: Ref<number>, invalidateClusters(): void }`
  - `revision`：每次簇列表在别处发生变化（合并、撤销）时自增，供左栏监听并重新加载自己的列表
  - 迁移规则：切换 `config.main.sidebarIndex` → `level = 'grid'`；切换 `libConfig._libraryId` → `level = 'grid'`、`search = ''`

- [ ] **Step 1: 写失败的测试**

创建 `src-vite/tests/components/usePersonBrowse.test.js`：

```javascript
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { nextTick } from 'vue';

const { config, libConfig } = vi.hoisted(() => ({
  config: { main: { sidebarIndex: 0 }, settings: { personSort: 0 } },
  libConfig: { person: { id: null, name: null }, _libraryId: 'lib-a' },
}));

vi.mock('@/common/config', () => ({ config, libConfig }));

import { SIDEBAR } from '@/common/constants';
import { usePersonBrowse } from '@/composables/usePersonBrowse';

describe('usePersonBrowse', () => {
  beforeEach(() => {
    config.main.sidebarIndex = SIDEBAR.LIBRARY;
    libConfig.person = { id: null, name: null };
    libConfig._libraryId = 'lib-a';
    usePersonBrowse().reset();
  });

  it('starts on the cluster grid', () => {
    const { level } = usePersonBrowse();
    expect(level.value).toBe('grid');
  });

  it('opens a person and switches to the photo level', () => {
    const { level, openPerson, showGrid } = usePersonBrowse();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    openPerson(42, 'Alice');
    expect(level.value).toBe('photos');
    expect(libConfig.person.id).toBe(42);
    expect(libConfig.person.name).toBe('Alice');
    expect(showGrid.value).toBe(false);
  });

  it('returns to the grid without clearing the selected person', () => {
    const { level, openPerson, backToGrid } = usePersonBrowse();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    openPerson(42, 'Alice');
    backToGrid();
    expect(level.value).toBe('grid');
    expect(libConfig.person.id).toBe(42);
  });

  it('falls back to the grid when the people section is entered again', async () => {
    const { level, openPerson } = usePersonBrowse();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    openPerson(42, 'Alice');
    config.main.sidebarIndex = SIDEBAR.ALBUM;
    await nextTick();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    await nextTick();
    expect(level.value).toBe('grid');
  });

  it('resets on a library switch', async () => {
    const { level, search } = usePersonBrowse();
    search.value = 'ann';
    level.value = 'photos';
    libConfig._libraryId = 'lib-b';
    await nextTick();
    expect(level.value).toBe('grid');
    expect(search.value).toBe('');
  });

  it('bumps the cluster revision so the sidebar can reload', () => {
    const { revision, invalidateClusters } = usePersonBrowse();
    const before = revision.value;
    invalidateClusters();
    expect(revision.value).toBe(before + 1);
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component -- usePersonBrowse
```
Expected: FAIL —— 找不到模块 `@/composables/usePersonBrowse`。

- [ ] **Step 3: 实现 composable**

创建 `src-vite/src/composables/usePersonBrowse.ts`：

```typescript
import { computed, ref, watch } from 'vue';
import { config, libConfig } from '@/common/config';
import { SIDEBAR } from '@/common/constants';

export type PersonBrowseLevel = 'grid' | 'photos';

// Session state, not configuration: the browse level and the shared search
// term must not be written to disk, so they live here instead of libConfig.
const level = ref<PersonBrowseLevel>('grid');
const search = ref('');
// Bumped whenever the cluster list changed elsewhere (a merge, an undo), so
// the people sidebar can reload without the grid knowing about it.
const revision = ref(0);

// Leaving the people section always returns to the cluster grid, so the
// section always opens on "all clusters" rather than on whoever was selected
// last.
watch(
  () => config.main.sidebarIndex,
  () => {
    level.value = 'grid';
  },
);

watch(
  () => libConfig._libraryId,
  () => {
    level.value = 'grid';
    search.value = '';
  },
);

export function usePersonBrowse() {
  const showGrid = computed(
    () => config.main.sidebarIndex === SIDEBAR.PERSON && level.value === 'grid',
  );

  /**
   * Open a person's photo layer. Writing `libConfig.person.id` is what makes
   * the content area load that person's files, so the grid and the sidebar
   * use the same entry point.
   */
  function openPerson(personId: number, personName?: string | null) {
    if (!libConfig.person) {
      libConfig.person = { id: null, name: null };
    }
    libConfig.person.id = personId;
    libConfig.person.name = personName ?? null;
    level.value = 'photos';
  }

  function backToGrid() {
    level.value = 'grid';
  }

  function reset() {
    level.value = 'grid';
    search.value = '';
  }

  /** Tell the other panels that the cluster list changed. */
  function invalidateClusters() {
    revision.value += 1;
  }

  return {
    level,
    search,
    showGrid,
    openPerson,
    backToGrid,
    reset,
    revision,
    invalidateClusters,
  };
}
```

- [ ] **Step 4: 运行测试确认通过**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component -- usePersonBrowse
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck:vue
```
Expected: PASS —— 5 个测试全绿，typecheck 无错。

- [ ] **Step 5: 提交**

```powershell
git add src-vite/src/composables/usePersonBrowse.ts src-vite/tests/components/usePersonBrowse.test.js
git commit -m "feat(person): add the browse level and shared search state"
```

---

### Task 4: 簇网格组件

**Files:**
- Create: `src-vite/src/components/PersonGrid.vue`
- Create: `src-vite/tests/components/personGrid.test.js`

**Interfaces:**
- Consumes: Task 3 的 `usePersonBrowse().search`；`api.js` 的 `getPersonsPage`、`hasPersonMergeUndo`、`undoLastPersonMerge`、`mergePersonsBatch`；`@/common/constants` 的 `PERSON_PAGE_SIZE`（= 100）；`@/common/config` 的 `config.settings.personSort`
- Produces:
  - `PersonGrid.vue`，无 props，emits：
    - `open-person(payload: { personId: number, personName: string | null })` —— 点格子主体下钻
    - `merged(payload: { batch_id: string, target_id: number, merged_persons: number, moved_faces: number })` —— 合并成功后通知父组件

- [ ] **Step 1: 写失败的测试**

创建 `src-vite/tests/components/personGrid.test.js`：

```javascript
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';

const { invoke, getPersonsPage, hasPersonMergeUndo } = vi.hoisted(() => ({
  invoke: vi.fn(async () => null),
  getPersonsPage: vi.fn(async () => ({ persons: [], has_more: false, total: 0 })),
  hasPersonMergeUndo: vi.fn(async () => false),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke, Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@/common/config', () => ({
  config: { main: { sidebarIndex: 6 }, settings: { personSort: 0 } },
  libConfig: { person: { id: null, name: null }, _libraryId: 'lib-a' },
}));
vi.mock('@/common/api', () => ({
  getPersonsPage,
  hasPersonMergeUndo,
  undoLastPersonMerge: async () => 0,
  mergePersonsBatch: async () => null,
}));

import { usePersonBrowse } from '@/composables/usePersonBrowse';
import PersonGrid from '@/components/PersonGrid.vue';

const CLUSTER = {
  id: 7,
  name: 'Person 7',
  count: 12,
  thumbnail: null,
};

function mountGrid() {
  return shallowMount(PersonGrid, {
    global: {
      mocks: {
        $t: (key, params) => (params ? key + ':' + JSON.stringify(params) : key),
      },
    },
  });
}

describe('PersonGrid', () => {
  beforeEach(() => {
    getPersonsPage.mockReset();
    getPersonsPage.mockResolvedValue({ persons: [CLUSTER], has_more: false, total: 1 });
    hasPersonMergeUndo.mockResolvedValue(false);
    usePersonBrowse().reset();
  });

  it('loads the first page of clusters on mount', async () => {
    mountGrid();
    await flushPromises();
    expect(getPersonsPage).toHaveBeenCalled();
    const request = getPersonsPage.mock.calls[0][0];
    expect(request.offset).toBe(0);
    expect(request.limit).toBe(100);
    expect(request.search).toBe('');
  });

  it('reloads from the first page when the shared search term changes', async () => {
    mountGrid();
    await flushPromises();
    getPersonsPage.mockClear();
    usePersonBrowse().search.value = 'ann';
    await flushPromises();
    await flushPromises();
    expect(getPersonsPage).toHaveBeenCalled();
    const request = getPersonsPage.mock.calls[0][0];
    expect(request.search).toBe('ann');
    expect(request.offset).toBe(0);
  });

  it('emits open-person when a cluster cell is clicked', async () => {
    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-cell-7"]').trigger('click');
    expect(wrapper.emitted('open-person')).toBeTruthy();
    expect(wrapper.emitted('open-person')[0][0]).toEqual({
      personId: 7,
      personName: 'Person 7',
    });
  });

  it('does not drill down when the checkbox is clicked', async () => {
    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-check-7"]').trigger('click');
    await flushPromises();
    expect(wrapper.emitted('open-person')).toBeFalsy();
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(true);
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component -- personGrid
```
Expected: FAIL —— 找不到模块 `@/components/PersonGrid.vue`。

- [ ] **Step 3: 实现网格组件**

创建 `src-vite/src/components/PersonGrid.vue`：

```vue
<template>
  <div class="relative flex-1 flex flex-col overflow-hidden bg-base-200">
    <!-- selection toolbar -->
    <div
      v-if="selectedIds.size"
      data-testid="selection-toolbar"
      class="flex-none flex items-center gap-2 px-3 py-2 border-b border-base-content/10 bg-base-200/90 backdrop-blur"
    >
      <span class="text-xs text-base-content/70">
        {{ $t('menu.person.grid_selected_count', { count: selectedIds.size }) }}
      </span>
      <button
        class="btn btn-xs btn-primary"
        :disabled="selectedIds.size < 2"
        @click="mergeDialogOpen = true"
      >
        {{ $t('menu.person.grid_merge') }}
      </button>
      <button class="btn btn-xs btn-ghost" @click="clearSelection()">
        {{ $t('menu.person.grid_clear_selection') }}
      </button>
      <button class="btn btn-xs btn-ghost" :disabled="!canUndo" @click="undoMerge()">
        {{ $t('menu.person.undo_merge') }}
      </button>
    </div>

    <!-- cluster grid -->
    <div class="grow overflow-y-auto px-3 pb-6 pt-3" @scroll="handleScroll">
      <div
        class="grid gap-3"
        style="grid-template-columns: repeat(auto-fill, minmax(160px, 1fr))"
      >
        <div v-for="cluster in clusters" :key="cluster.id" class="min-w-0">
          <div
            :data-testid="'cluster-cell-' + cluster.id"
            class="relative aspect-square rounded overflow-hidden bg-base-300/40 cursor-pointer"
            :class="selectedIds.has(cluster.id) ? 'ring-2 ring-primary' : ''"
            @click="openCluster(cluster)"
          >
            <img
              v-if="cluster.thumbnail"
              :src="'data:image/jpeg;base64,' + cluster.thumbnail"
              class="w-full h-full object-cover"
              loading="lazy"
              alt=""
            />
            <div v-else class="w-full h-full flex items-center justify-center">
              <IconPerson class="w-8 h-8 text-base-content/30" />
            </div>
            <button
              :data-testid="'cluster-check-' + cluster.id"
              class="absolute top-1 right-1 w-5 h-5 rounded flex items-center justify-center bg-base-100/80 text-[10px] opacity-0 hover:opacity-100 focus:opacity-100"
              :class="selectedIds.has(cluster.id) ? 'opacity-100 bg-primary text-primary-content' : ''"
              :aria-pressed="selectedIds.has(cluster.id)"
              @click.stop="toggleSelected(cluster.id)"
            >
              <span v-if="selectedIds.has(cluster.id)">✓</span>
            </button>
          </div>
          <div class="mt-1 flex items-baseline gap-2 min-w-0">
            <span class="text-xs truncate">
              {{ cluster.name || $t('menu.person.unnamed') }}
            </span>
            <span class="text-[10px] text-base-content/40 shrink-0">
              {{ (cluster.count || 0).toLocaleString() }}
            </span>
          </div>
        </div>
      </div>

      <div
        v-if="!clusters.length && !loading"
        class="py-10 text-center text-sm text-base-content/40"
      >
        {{ search.trim() ? $t('menu.person.grid_empty_search') : $t('menu.person.grid_empty') }}
      </div>
      <div v-if="hasMore" class="py-2 text-center">
        <button
          class="btn btn-xs btn-ghost"
          :disabled="loadingMore"
          @click="loadClusters(false)"
        >
          {{ $t('menu.person.grid_load_more') }}
        </button>
      </div>
    </div>

    <PersonMergeDialog
      v-if="mergeDialogOpen"
      :clusters="selectedClusters"
      :busy="merging"
      @confirm="confirmMerge"
      @cancel="mergeDialogOpen = false"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { IconPerson } from '@/common/icons';
import { PERSON_PAGE_SIZE } from '@/common/constants';
import { config } from '@/common/config';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
import {
  getPersonsPage,
  hasPersonMergeUndo,
  mergePersonsBatch,
  undoLastPersonMerge,
} from '@/common/api';
import { useToast } from '@/common/toast';
import PersonMergeDialog from '@/components/PersonMergeDialog.vue';

type Cluster = {
  id: number;
  name: string | null;
  count: number | null;
  thumbnail: string | null;
};

const emit = defineEmits<{
  (event: 'open-person', payload: { personId: number; personName: string | null }): void;
  (event: 'merged', payload: {
    batch_id: string;
    target_id: number;
    merged_persons: number;
    moved_faces: number;
  }): void;
}>();

const toast = useToast();
const { search } = usePersonBrowse();

const clusters = ref<Cluster[]>([]);
const total = ref(0);
const hasMore = ref(false);
const loading = ref(false);
const loadingMore = ref(false);
const selectedIds = ref<Set<number>>(new Set());
const mergeDialogOpen = ref(false);
const merging = ref(false);
const canUndo = ref(false);

const selectedClusters = computed(() =>
  clusters.value.filter((cluster) => selectedIds.value.has(cluster.id)),
);

let loadToken = 0;

async function loadClusters(reset = true) {
  if (!reset && (!hasMore.value || loadingMore.value)) return;
  const token = ++loadToken;
  if (reset) {
    loading.value = true;
  } else {
    loadingMore.value = true;
  }
  try {
    const page = await getPersonsPage({
      sort: config.settings.personSort,
      offset: reset ? 0 : clusters.value.length,
      limit: PERSON_PAGE_SIZE,
      search: search.value.trim(),
      refreshSummary: null,
    });
    if (token !== loadToken || !page) return;
    const rows = (page.persons || []) as Cluster[];
    clusters.value = reset ? rows : [...clusters.value, ...rows];
    total.value = page.total || 0;
    hasMore.value = Boolean(page.has_more);
  } finally {
    if (token === loadToken) {
      loading.value = false;
      loadingMore.value = false;
    }
  }
}

function handleScroll(event: Event) {
  const element = event.target as HTMLElement;
  if (element.scrollHeight - element.scrollTop - element.clientHeight < 400) {
    void loadClusters(false);
  }
}

function toggleSelected(clusterId: number) {
  const next = new Set(selectedIds.value);
  if (next.has(clusterId)) {
    next.delete(clusterId);
  } else {
    next.add(clusterId);
  }
  selectedIds.value = next;
}

function clearSelection() {
  selectedIds.value = new Set();
}

function openCluster(cluster: Cluster) {
  emit('open-person', { personId: cluster.id, personName: cluster.name });
}

async function refreshUndoState() {
  canUndo.value = await hasPersonMergeUndo();
}

async function undoMerge() {
  const restored = await undoLastPersonMerge();
  if (restored > 0) {
    toast.success(String(restored));
    await loadClusters(true);
    await refreshUndoState();
  }
}

async function confirmMerge(payload: { targetId: number; newName: string | null }) {
  const targetId = payload.targetId;
  const sourceIds = [...selectedIds.value].filter((id) => id !== targetId);
  if (!sourceIds.length) return;
  merging.value = true;
  try {
    const outcome = await mergePersonsBatch(sourceIds, targetId, payload.newName);
    if (!outcome) return;
    mergeDialogOpen.value = false;
    clearSelection();
    await loadClusters(true);
    await refreshUndoState();
    emit('merged', outcome);
  } catch (error) {
    toast.error(String(error));
  } finally {
    merging.value = false;
  }
}

watch(
  () => search.value,
  () => {
    void loadClusters(true);
  },
);

onMounted(() => {
  void loadClusters(true);
  void refreshUndoState();
});
</script>
```

- [ ] **Step 4: 运行测试确认通过**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component -- personGrid
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck:vue
```
Expected: PASS —— 4 个测试全绿。

- [ ] **Step 5: 提交**

```powershell
git add src-vite/src/components/PersonGrid.vue src-vite/tests/components/personGrid.test.js
git commit -m "feat(person): add the cluster grid with multi-select"
```

---

### Task 5: 合并弹框与合并/撤销接线

**Files:**
- Create: `src-vite/src/components/PersonMergeDialog.vue`
- Create: `src-vite/tests/components/personMergeDialog.test.js`
- Modify: `src-vite/src/components/PersonGrid.vue`（接上弹框的合并执行与撤销）

**Interfaces:**
- Consumes: Task 4 的 `PersonGrid`（`selectedClusters`、`confirmMerge`、`undoMerge`）；Task 2 的 `mergePersonsBatch` / `undoLastPersonMerge`；Task 3 的 `invalidateClusters()`
- Produces:
  - `PersonMergeDialog.vue`
    - Props: `clusters: Array<{ id: number; name: string | null; count: number | null; thumbnail: string | null }>`、`busy?: boolean`
    - Emits: `confirm(payload: { targetId: number; newName: string | null })`、`cancel`

- [ ] **Step 1: 写失败的测试**

创建 `src-vite/tests/components/personMergeDialog.test.js`：

```javascript
import { describe, expect, it } from 'vitest';
import { shallowMount } from '@vue/test-utils';
import PersonMergeDialog from '@/components/PersonMergeDialog.vue';

const CLUSTERS = [
  { id: 1, name: 'Person 1', count: 3, thumbnail: null },
  { id: 2, name: 'Person 2', count: 42, thumbnail: null },
];

function mountDialog(clusters = CLUSTERS) {
  return shallowMount(PersonMergeDialog, {
    props: { clusters, busy: false },
    global: { mocks: { $t: (key) => key } },
  });
}

describe('PersonMergeDialog', () => {
  it('keeps the cluster with the most faces by default', () => {
    const wrapper = mountDialog();
    const checked = wrapper
      .findAll('input[type="radio"]')
      .filter((radio) => radio.element.checked);
    expect(checked).toHaveLength(1);
    expect(checked[0].attributes('data-testid')).toBe('merge-target-2');
  });

  it('emits the chosen target and no name when the field stays empty', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-name-input"]').setValue('');
    await wrapper.find('[data-testid="merge-confirm"]').trigger('click');
    const emitted = wrapper.emitted('confirm');
    expect(emitted).toBeTruthy();
    expect(emitted[0][0]).toEqual({ targetId: 2, newName: null });
  });

  it('emits the new name when the field is filled', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-name-input"]').setValue('Alice');
    await wrapper.find('[data-testid="merge-confirm"]').trigger('click');
    const emitted = wrapper.emitted('confirm');
    expect(emitted[0][0]).toEqual({ targetId: 2, newName: 'Alice' });
  });

  it('emits cancel without confirming', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-cancel"]').trigger('click');
    expect(wrapper.emitted('cancel')).toBeTruthy();
    expect(wrapper.emitted('confirm')).toBeFalsy();
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component -- personMergeDialog
```
Expected: FAIL —— 找不到模块 `@/components/PersonMergeDialog.vue`。

- [ ] **Step 3: 实现弹框**

创建 `src-vite/src/components/PersonMergeDialog.vue`：

```vue
<template>
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-4">
    <div class="w-full max-w-md rounded-box bg-base-100 p-4 shadow-xl">
      <h3 class="text-sm font-medium mb-3">{{ $t('menu.person.merge_dialog_title') }}</h3>

      <div class="max-h-64 overflow-y-auto flex flex-col gap-1">
        <label
          v-for="cluster in clusters"
          :key="cluster.id"
          class="flex items-center gap-2 px-2 py-1 rounded cursor-pointer hover:bg-base-200"
        >
          <input
            type="radio"
            name="merge-target"
            :value="cluster.id"
            v-model="targetId"
            :data-testid="'merge-target-' + cluster.id"
          />
          <span class="text-xs truncate">
            {{ cluster.name || $t('menu.person.unnamed') }}
          </span>
          <span class="ml-auto text-[10px] text-base-content/40 shrink-0">
            {{ (cluster.count || 0).toLocaleString() }}
          </span>
        </label>
      </div>

      <div class="mt-3">
        <label class="text-xs text-base-content/60">
          {{ $t('menu.person.merge_dialog_name') }}
        </label>
        <input
          data-testid="merge-name-input"
          type="text"
          class="input input-sm w-full mt-1"
          :placeholder="currentName"
          v-model="name"
          maxlength="255"
        />
        <p class="mt-1 text-[10px] text-base-content/40">
          {{ $t('menu.person.merge_dialog_name_hint') }}
        </p>
      </div>

      <div class="mt-4 flex justify-end gap-2">
        <button
          data-testid="merge-cancel"
          class="btn btn-xs btn-ghost"
          :disabled="busy"
          @click="emit('cancel')"
        >
          {{ $t('menu.person.merge_dialog_cancel') }}
        </button>
        <button
          data-testid="merge-confirm"
          class="btn btn-xs btn-primary"
          :disabled="busy || targetId === null"
          @click="confirm()"
        >
          {{ $t('menu.person.merge_dialog_confirm') }}
        </button>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue';

type Cluster = {
  id: number;
  name: string | null;
  count: number | null;
  thumbnail: string | null;
};

const props = defineProps<{
  clusters: Cluster[];
  busy?: boolean;
}>();

const emit = defineEmits<{
  (event: 'confirm', payload: { targetId: number; newName: string | null }): void;
  (event: 'cancel'): void;
}>();

const targetId = ref<number | null>(null);
const name = ref('');

// The cluster with the most faces is the natural survivor, so it is the
// default choice.
const suggestedTargetId = computed(() => {
  let best: number | null = props.clusters[0]?.id ?? null;
  let bestCount = -1;
  for (const cluster of props.clusters) {
    const count = cluster.count || 0;
    if (count > bestCount) {
      bestCount = count;
      best = cluster.id;
    }
  }
  return best;
});

const currentName = computed(() => {
  const target = props.clusters.find((cluster) => cluster.id === targetId.value);
  return target?.name || '';
});

watch(
  () => props.clusters,
  () => {
    targetId.value = suggestedTargetId.value;
    name.value = '';
  },
  { immediate: true },
);

function confirm() {
  if (targetId.value === null) return;
  const trimmed = name.value.trim();
  // An empty field keeps the inherited name; only a real rename marks the
  // survivor as user authored.
  const newName = trimmed || null;
  emit('confirm', { targetId: targetId.value, newName });
}
</script>
```

**与设计文档 §6.3 的差异（有意为之）**：设计文档写的是「名称输入框**预填**保留者当前名」，本实现改为**留空 + 用 placeholder 显示当前名**。原因：预填会让「没改名」与「显式改成同名」无法区分，而设计文档真正的意图是「留空＝沿用继承规则，填了＝用户命名（`name_source = 0`）」。留空版本让这条规则可以直接实现。

- [ ] **Step 4: 接上合并与撤销**

在 `src-vite/src/components/PersonGrid.vue` 里：

(a) 把 `const { search } = usePersonBrowse();` 改成 `const { search, invalidateClusters } = usePersonBrowse();`

(b) 把 `confirmMerge` 改成：

```typescript
async function confirmMerge(payload: { targetId: number; newName: string | null }) {
  const targetId = payload.targetId;
  const sourceIds = [...selectedIds.value].filter((id) => id !== targetId);
  if (!sourceIds.length) return;
  merging.value = true;
  try {
    const outcome = await mergePersonsBatch(sourceIds, targetId, payload.newName);
    if (!outcome) return;
    mergeDialogOpen.value = false;
    clearSelection();
    await loadClusters(true);
    await refreshUndoState();
    // The sidebar lists the same persons, so it has to reload too.
    invalidateClusters();
    emit('merged', outcome);
  } catch (error) {
    toast.error(String(error));
  } finally {
    merging.value = false;
  }
}
```

(c) 把 `undoMerge` 改成：

```typescript
async function undoMerge() {
  const restored = await undoLastPersonMerge();
  if (restored > 0) {
    await loadClusters(true);
    await refreshUndoState();
    invalidateClusters();
    emit('undone', { restored });
  }
}
```

(d) 在 `defineEmits` 里加上 `undone`，并把弹框绑定改成：

```vue
    <PersonMergeDialog
      v-if="mergeDialogOpen"
      :clusters="selectedClusters"
      :busy="merging"
      @confirm="confirmMerge"
      @cancel="mergeDialogOpen = false"
    />
```

emits 的完整类型：

```typescript
const emit = defineEmits<{
  (event: 'open-person', payload: { personId: number; personName: string | null }): void;
  (event: 'merged', payload: {
    batch_id: string;
    target_id: number;
    merged_persons: number;
    moved_faces: number;
  }): void;
  (event: 'undone', payload: { restored: number }): void;
}>();
```

- [ ] **Step 5: 运行测试确认通过**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component -- personMergeDialog
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component -- personGrid
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck:vue
```
Expected: PASS —— 弹框 4 个测试 + 网格 4 个测试全绿。

- [ ] **Step 6: 提交**

```powershell
git add src-vite/src/components/PersonMergeDialog.vue src-vite/src/components/PersonGrid.vue src-vite/tests/components/personMergeDialog.test.js
git commit -m "feat(person): add the merge dialog and wire up merge and undo"
```

---

### Task 6: 主区与左栏接线

**Files:**
- Modify: `src-vite/src/components/Content.vue`
- Modify: `src-vite/src/components/Person.vue`

**Interfaces:**
- Consumes: Task 3 的 `usePersonBrowse()`；Task 4/5 的 `PersonGrid`
- Produces: 主区在 `level === 'grid'` 时渲染簇网格；左栏点名字进入照片层；合并后左栏列表刷新

- [ ] **Step 1: 在 Content.vue 接入 PersonGrid**

(a) 在 `<script setup>` 的 import 区加上：

```typescript
import PersonGrid from '@/components/PersonGrid.vue';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
```

(b) 在 `<script setup>` 里取状态（放在 `const uiStore = useUIStore();` 附近）：

```typescript
const personBrowse = usePersonBrowse();
```

(c) 模板里，在文件网格容器之前插入网格，并把容器的 `v-if` 收紧：

```vue
        <PersonGrid
          v-if="personBrowse.showGrid"
          @open-person="handleOpenPersonFromGrid"
          @merged="handleGridMerged"
          @undone="handleGridUndone"
        />
        <div v-if="!isMapContentVisible && !personBrowse.showGrid" ref="gridViewDiv"
```

（原文件里是 `<div v-if="!isMapContentVisible" ref="gridViewDiv"`，只改这一处 `v-if`。）

(d) 标题栏加「← 返回网格」按钮。在 `<slot name="title-leading" />` 之后插入：

```vue
        <TButton
          v-if="personBrowse.level === 'photos' && tempViewMode === 'none' && config.main.sidebarIndex === SIDEBAR.PERSON"
          :icon="IconPrev"
          :buttonSize="'medium'"
          :tooltip="$t('menu.person.back_to_grid')"
          :selected="true"
          @click="personBrowse.backToGrid()"
        />
```

(e) 在 `<script setup>` 里新增三个处理函数：

```typescript
function handleOpenPersonFromGrid(payload: { personId: number; personName: string | null }) {
  const personId = Number(payload.personId || 0);
  if (!personId) return;
  // The scope watcher only reloads when the id changes, so opening the same
  // person again after another view replaced the file list needs an explicit
  // load.
  const changed = libConfig.person?.id !== personId;
  personBrowse.openPerson(personId, payload.personName);
  if (changed) return;
  const requestId = ++currentContentRequestId;
  showLoadingContent(requestId);
  contentTitle.value = payload.personName || localeMsg.value.sidebar.people;
  getFileList({ personId }, requestId);
}

function handleGridMerged(payload: { target_id: number; merged_persons: number }) {
  toast.success(t('menu.person.grid_merged', { count: payload.merged_persons }));
}

function handleGridUndone(payload: { restored: number }) {
  toast.success(t('menu.person.grid_undone', { count: payload.restored }));
}
```

说明：`toast` 与 `t` 在 `Content.vue` 里已经可用（`const { locale, messages, t } = useI18n();`、`useToast()`）。

- [ ] **Step 2: 在 Person.vue 接入共享搜索与层级**

(a) import 区加上：

```typescript
import { usePersonBrowse } from '@/composables/usePersonBrowse';
```

(b) 把 `const personSearch = ref('');` 换成共享状态（删掉原来那一行，避免重复声明）：

```typescript
const { search: personSearch, openPerson, revision } = usePersonBrowse();
```

(c) 把 `selectPerson` 里写 `libConfig.person` 的部分换成 composable：

```typescript
function selectPerson(person: any) {
  if (isRenamingPerson.value) return;
  selectedPerson.value = person;
  openPerson(person.id, person.name);
}
```

(d) 修正撤销返回值：

```typescript
async function clickUndoMerge() {
  const undone = await undoLastPersonMerge();
  if (undone > 0) {
    await refreshUnassignedCount();
    await loadPersons();
  }
}
```

(e) **关键：取消「进入 People 就自动选中第一个人」对层级的影响。** 现在 `loadPersons()` 末尾会自动调用 `selectPerson(...)`，那会把层级推到照片层，主区就不会停在簇网格。改成只高亮、不切换层级：

```typescript
      if (allPersons.value.length > 0 && !selectedPerson.value && !selectedPersonWasFiltered) {
        const index = allPersons.value.findIndex(p => p.id === libConfig.person?.id);
        // Highlight the remembered person, but stay on the cluster grid: the
        // grid is the default view of the people section.
        selectedPerson.value = allPersons.value[index >= 0 ? index : 0];
      }
```

(f) 合并后左栏要刷新。在 `<script setup>` 里加：

```typescript
watch(
  () => revision.value,
  () => {
    void loadPersons(true, true);
  },
);
```

- [ ] **Step 3: 跑前端门禁**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck:js
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck:vue
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:all
```
Expected: 全部通过。

- [ ] **Step 4: 提交**

```powershell
git add src-vite/src/components/Content.vue src-vite/src/components/Person.vue
git commit -m "feat(person): show the cluster grid in the content area"
```

---

### Task 7: 19 个 locale 的新文案

**Files:**
- Modify: `src-vite/src/locales/*.json`（19 个文件）

**Interfaces:**
- Consumes: Task 4 / Task 5 / Task 6 用到的文案 key
- Produces: `menu.person.*` 下的一组新 key，19 个语言文件全部齐全

新增 key（放在 `menu.person` 对象下）：

| key | 英文值 |
|---|---|
| `grid_empty` | `No people found` |
| `grid_empty_search` | `No matching people` |
| `grid_load_more` | `Load more` |
| `grid_selected_count` | `{count} selected` |
| `grid_merge` | `Merge` |
| `grid_clear_selection` | `Clear selection` |
| `grid_merged` | `Merged {count} people` |
| `grid_undone` | `Restored {count} people` |
| `merge_dialog_title` | `Merge people` |
| `merge_dialog_name` | `Name` |
| `merge_dialog_name_hint` | `Leave empty to keep the inherited name` |
| `merge_dialog_confirm` | `Merge` |
| `merge_dialog_cancel` | `Cancel` |
| `back_to_grid` | `Back to grid` |

已存在的 key 直接复用，不要新增同义 key：`menu.person.undo_merge`（左栏已有）、`menu.person.unassigned`、`menu.person.search`、`menu.person.unnamed`。

> **执行后修订（2026-12-25）**：本表原列的 `grid_unnamed` 在评审修复轮里被删掉（它与既有 `menu.person.unnamed` 是同义 key，违反上面那条规则），网格与合并弹框改用 `menu.person.unnamed`；`back_to_grid` 的英文值从 `Back to people` 改为 `Back to grid`（它与既有的 `menu.person.back_to_people` 是两个不同动作），同时 17 个非中文 locale 的 `back_to_people` 补上了真实翻译。详见 `.superpowers/sdd/2026-12-25-person-cluster-grid-merge/progress.md`。

> **执行后修订（2026-12-26）**：P0-1 的计划（`docs/superpowers/plans/2026-12-25-p0-1-human-annotation-eval.md`）已按 A 重写：它的迁移**顺延为 39**（迁移 38 的 `batch_id` 归 A），并且**复用** A 的合并原语（`Person::merge_batch_with_conn` / `Person::undo_last_merge_batch_with_conn` / `merge_persons_batch`）——**不会有第二份合并实现**。

- [ ] **Step 1: 给 19 个 locale 加 key**

对 `src-vite/src/locales/` 下的每个 json 文件，在 `menu.person` 对象里插入上面 15 个 key，值按语言翻译。**必须 19 个文件全部有**，`test:locales` 会检查 key 集合一致。

- [ ] **Step 2: 跑 locale 门禁**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:locales
```
Expected: PASS —— 19 个 locale 的 key 集合一致。

- [ ] **Step 3: 提交**

```powershell
git add src-vite/src/locales
git commit -m "feat(i18n): add the person grid and merge dialog strings"
```

---

### Task 8: 端到端冒烟与全量门禁

**Files:**
- Modify: `PROJECT_STATUS.md`（记录 A 已落地、B/C 待排期）
- Modify: `docs/superpowers/specs/2026-12-25-person-cluster-grid-merge-design.md`（把 §6.3 的「预填」改成「留空 + placeholder」，与实现一致）

**Interfaces:**
- Consumes: Task 1–7 的全部产出
- Produces: 通过全部门禁的本地提交

- [ ] **Step 1: 修正设计文档与实现的一处差异**

在设计文档 §6.3 里，把

> 「名称」输入框预填保留者当前名；**留空＝沿用继承规则**，填了＝用户命名（写 `name_source = 0`，重聚类保留）

改成

> 「名称」输入框**留空**，用 placeholder 显示保留者当前名；**留空＝沿用继承规则**，填了＝用户命名（写 `name_source = 0`，重聚类保留）。留空而非预填，是为了让「没改名」与「显式改名」可区分。

- [ ] **Step 2: 更新 PROJECT_STATUS.md**

在 `PROJECT_STATUS.md` 里记录：A（人物簇网格 + 多选批量合并）已实现；B（3D 球形）与 C（情景聚类）待排期；P0-1 的迁移顺延为 39。

- [ ] **Step 3: 跑全量门禁**

Run:
```powershell
cd C:\Users\Admin\Desktop\lap-dev
. .\.tools\pcargo.ps1
cargo test --lib -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
python scripts\count_unwraps.py --check
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_cast_ratchet.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_frontend_gates.ps1
```
Expected: 全部通过。unwrap 棘轮不得上升（基线 154，上限 166）；cast 棘轮不得上升（基线 34/36/53）。

- [ ] **Step 4: 端到端冒烟（人工）**

```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-tauri
cargo build --release
```
然后在**测试图库**（不是真实 profile）上人工确认：

1. 切到 People 栏 → 主区出现簇网格（不是空白），每格是一张大脸 + 名字 + 脸数
2. 点格子主体 → 进入该人物的照片层，标题栏左侧出现「← 返回网格」
3. 点「← 返回网格」→ 回到网格
4. 勾选 2 个以上簇 → 顶部出现「已选 N」工具条 → 点「合并」→ 弹框默认选中脸数最多的簇 → 确认 → 网格刷新，被合并的簇消失，左栏列表也刷新
5. 点「撤销上次合并」→ 网格恢复，簇回到原样
6. 左栏点人物名字 → 直接进照片层
7. 左栏搜索框输入关键词 → 网格同步过滤；切走再切回，搜索词仍在
8. 合并失败场景（后端报错）→ 弹出错误提示，不静默

**不得在真实 profile 上执行任何写操作**；真实图库文件只读。

- [ ] **Step 5: 提交**

```powershell
git add PROJECT_STATUS.md docs/superpowers/specs/2026-12-25-person-cluster-grid-merge-design.md
git commit -m "docs(status): record the person cluster grid as implemented"
```

---

## 自查记录

- **规格覆盖**：设计文档 §4（层级模型）→ Task 3 + Task 6；§5（文件清单）→ Task 1–7；§6.1（网格）→ Task 4；§6.2（照片层）→ Task 6；§6.3（多选与合并）→ Task 4 + Task 5；§6.4（renderer 边界）→ Task 4 的 `PersonGrid` 只消费 `clusters`/`selectedIds`/事件；§6.5（搜索排序）→ Task 3 + Task 4；§6.6（未分组与噪声簇）→ Task 4（未分组不进网格，靠 `getPersonsPage` 的既有可见性过滤）；§7（后端）→ Task 1 + Task 2；§8（错误处理）→ Task 1 的校验 + Task 4 的 `catch`；§10（测试门禁）→ 各 Task 的测试步骤 + Task 8；§11（P0-1 关系）→ Task 1 拥有迁移 38，Task 8 记录 P0-1 顺延为 39。
- **占位符扫描**：无 TBD/TODO；每个代码步骤都给出可直接粘贴的代码。
- **类型一致性**：`PersonMergeOutcome` 的字段名 `batch_id` / `target_id` / `merged_persons` / `moved_faces` 在 Rust、api.js、PersonGrid、PersonMergeDialog、Content.vue 之间一致；`mergePersonsBatch(sourceIds, targetId, newName)` 的参数名与 Tauri 的 camelCase 转换一致；弹框 emit 的 payload 形状 `{ targetId, newName }` 与 `confirmMerge` 的入参一致。
- **已知不一致（有意）**：设计文档 §6.3 的「预填」→ 改为「留空 + placeholder」（Task 5 记录一次，Task 8 改文档一次）。




