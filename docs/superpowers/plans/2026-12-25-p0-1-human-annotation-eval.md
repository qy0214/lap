# P0-1 人工纠错与评测 实现计划（v2）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把「聚类把一个人拆成几个」这件事变成一个产品里可闭环的人工纠错流程，并让人工纠错的结果**自动派生**成这个仓库唯一合法的准确率来源。

**Architecture:** 一条链路，两端。产品侧只补一件事（**确认簇**——人物多选批量合并与整批撤销已由 A 落地并在本计划里**复用**，拖拽合并按 A 的产品决定**不做**）；度量侧从「聚类快照 + 当前人脸归属 + 确认标记」派生评测集，不再要求人维护任何标签文件。新增的持久状态只有三处（一张快照表、两个可空列：`persons.reviewed_at` 与 `person_merge_history.source_reviewed_at`），全部是**加法**。

**Tech Stack:** Rust 2024 edition、rusqlite 0.44、serde_json、sha2、image、rand 0.8、walkdir；Vue 3 + Vite（前端）；PowerShell 5.1（门禁脚本）。**不新增任何依赖**。

## 与 A 的关系（2026-12-26 更新）

**A 已经落地**（已并入本地 `main`；设计文档 `docs/superpowers/specs/2026-12-25-person-cluster-grid-merge-design.md`，实现计划 `docs/superpowers/plans/2026-12-25-person-cluster-grid-merge.md`）：

- **迁移 38 归 A**：`person_merge_history.batch_id`（可空，历史行保持 NULL）由 A 的迁移 38 加入，**本计划的迁移顺延为 39**。
- **多选合并与整批撤销归 A**：`Person::merge_batch_with_conn` / `Person::undo_last_merge_batch_with_conn` / `Person::has_merge_undo` 与命令 `merge_persons_batch` / `undo_last_person_merge` / `has_person_merge_undo`；前端是 `PersonGrid.vue`（格子右上角复选框多选）+ `PersonMergeDialog.vue` + `api.js` 的 `mergePersonsBatch` / `undoLastPersonMerge` / `hasPersonMergeUndo`。旧的 `Person::merge` / `Person::undo_last_merge` 已被 A 删除，**现在只有一份合并实现**。
- **产品决定**：A 的设计文档 §3 非目标写明「**拖拽合并：不做，用复选框**」。本计划**沿用这个决定**，删除原先的拖拽合并步骤；只有产品负责人**明确重新打开**这个决定时才做。

**本计划因此只做剩下的事**：

1. **迁移 39**：`persons.reviewed_at`（可空）、`person_merge_history.source_reviewed_at`（可空）与 `cluster_snapshots` 表。
2. **确认标记**（左栏人物项上的「确认」动作）与从产品状态派生评测集的整条度量链路。
3. **补 A 留下的一个洞**：合并历史记了源人物的 `name` 与 `name_source`，**没记 `reviewed_at`**，所以撤销一次合并会把源人物重建为「未确认」——Task 2 用迁移 39 的 `source_reviewed_at` 把它补上。

> **不要重写 A 的东西**：本计划**复用** A 的合并原语，不新增第二份合并实现，也不新增 `merge_persons_many` / `mergePersonsMany` 之类的命令或封装。`merge_batch` 是唯一的合并入口。

## Global Constraints

- **零新依赖**：不得修改 `src-tauri/Cargo.toml` 的 `[dependencies]`。
- **迁移只做加法**：新表 + 可空列，不改写任何既有行，不删除任何列。
- **`reviewed_at` 靠「重聚类会重建人物」自动复位**：不要为它写额外的清理逻辑，也不要用 `name_source` 代替它（`t_cluster.rs:2143` 会把旧名继承给新簇并写成 0，与 `rename()` 撞车）。
- **评测永远走精确 CPU 路径**：`t_cluster::evaluate_embedding_dataset` 内部已固定 `auto_calibrate = false` 与 RNG seed `0x1A9F_E8A1`，不得绕过它自己写聚类。
- **阈值是距离阈值，不是相似度**：生产语义见 `t_cluster.rs:413`（`neighbor.distance < merge_epsilon`）。默认 `t_common::DEFAULT_EPSILON_ACC = 0.45`。
- **真实 profile 不碰**：评测工作用 debug 构建（profile 目录自动为 `com.julyx10.lap.debug`，`t_config.rs:476`）。
- **真实图库只读**：评测用的库是副本；真实图库不得注册为 App 的库。
- **`source != "human"` 拒绝出准确率**：口径的机器可校验形式。
- **门禁只降不升**：准确率类指标只降不升；干预率只降不升；kappa 只升不降。失败时**不得**改基线数字来通过。
- **cast 棘轮只降不升**（基线 33/36/53）：新代码禁止 `as` 转换，用 `u32::try_from(x).unwrap_or(u32::MAX)` 这类显式形式。
- **unwrap 棘轮**（基线 154 ≤ 166）：生产代码不得新增 `.unwrap()`；测试不受限。
- **Rust 单测必须单线程**：`cargo test --lib -- --test-threads=1`。
- **clippy 必须零告警**：`cargo clippy --all-targets -- -D warnings`。
- **前端 locale 必须同步**：19 个 `src-vite/src/locales/*.json` 全部补齐，`test:locales` 必须通过。
- **不推送、不发布**：每个提交都只落在本地。
- **commit message 用英文**，仓库风格 `type(scope): 描述`。
- **不重复实现合并**：**A 已落地**了唯一的合并实现（`Person::merge_batch_with_conn` / `Person::undo_last_merge_batch_with_conn` / `merge_persons_batch`），本计划**复用**它们；任何「再来一份合并逻辑」的改动都是回归。
- **迁移编号 39**：**A 已落地**并占用迁移 38（`person_merge_history.batch_id`），本计划的迁移是 **39**（`persons.reviewed_at` + `person_merge_history.source_reviewed_at` + `cluster_snapshots`）。

## File Structure

| 文件 | 职责 |
|---|---|
| `src-tauri/src/t_migration.rs` | 迁移 39：快照表 + `reviewed_at` + `source_reviewed_at`（版本 38 归 A） |
| `src-tauri/src/t_sqlite/person.rs` | 确认标记、聚类快照读写、撤销时恢复确认标记（批量合并与批次撤销归 A，此处只复用） |
| `src-tauri/src/t_cluster.rs` | 聚类完成后写快照 |
| `src-tauri/src/t_cmds.rs` | `confirm_person` 命令（批量合并命令 `merge_persons_batch` 归 A，此处只复用） |
| `src-tauri/src/t_face/eval_set/mod.rs` | `lap eval-set` CLI 解析与分派 |
| `src-tauri/src/t_face/eval_set/export.rs` | 从产品状态派生评测集 |
| `src-tauri/src/t_face/eval_set/score.rs` | F1 类指标 + 干预率/误合并/漏合并 |
| `src-tauri/src/t_face/eval_set/agree.rs` | 双标注 Cohen's kappa |
| `src-vite/src/components/Person.vue` | 左栏人物项上的确认按钮（多选合并归 A 的 `PersonGrid.vue`，拖拽合并不做） |
| `src-vite/src/common/api.js` | `confirmPerson` 封装（合并封装 `mergePersonsBatch` 归 A） |
| `src-vite/src/locales/*.json` | 19 个 locale 的新文案 |
| `.verify/run_p0_gate.ps1` | 门禁脚本 |
| `scripts/p0_baseline.json` | 门禁基线（进 git） |
| `docs/P0_1_ANNOTATION_GUIDE.md` | 人工纠错操作手册 |

---

### Task 1: 迁移、聚类快照与确认标记

**Files:**
- Modify: `src-tauri/src/t_migration.rs`（迁移 39；紧跟迁移 38 的分支，那条分支是 **A 已落地**的 `batch_id` 迁移，约 1013 行之后）
- Modify: `src-tauri/src/t_sqlite/person.rs`（新增确认与快照读写）
- Modify: `src-tauri/src/t_cluster.rs`（`cluster_faces` 在分配事务 COMMIT 之后写快照，约 2163 行之后）
- Modify: `src-tauri/src/t_cmds.rs`（新增 `confirm_person` 命令，约 6688 行 `rename_person` 附近）
- Modify: `src-tauri/src/lib.rs`（注册新命令）

**Interfaces:**
- Produces:
  - `t_sqlite::Person::confirm_with_conn(conn: &Connection, person_id: i64) -> Result<usize, String>`
  - `t_sqlite::Person::confirm(person_id: i64) -> Result<usize, String>`（开连接的薄封装）
  - `t_sqlite::Person::reviewed_at_with_conn(conn: &Connection, person_id: i64) -> Result<Option<i64>, String>`
  - `t_sqlite::Person::reviewed_at(person_id: i64) -> Result<Option<i64>, String>`
  - `t_sqlite::Person::store_cluster_snapshot_with_conn(conn: &Connection, threshold: f32) -> Result<i64, String>`（返回快照 id）
  - `t_sqlite::Person::store_cluster_snapshot(threshold: f32) -> Result<i64, String>`
  - `t_sqlite::Person::latest_cluster_snapshot_with_conn(conn: &Connection) -> Result<Option<ClusterSnapshot>, String>`
  - `t_sqlite::Person::latest_cluster_snapshot() -> Result<Option<ClusterSnapshot>, String>`

> 每个函数拆成 `_with_conn` 与薄封装两层的理由：`person.rs` 里的函数都走 `open_conn()`（App 的当前库），直接测不了。把纯逻辑拆成接受 `&Connection` 的版本，公开的那层只负责开连接，测试就能用内存库跑。**动手前先看 `t_sqlite.rs` 里其他测试是怎么建隔离库的**（有一个 `TEST_DB_PATH` 测试覆盖机制），跟着那个模式走。
  - `t_sqlite::ClusterSnapshot { id: i64, created_at: i64, threshold: f32, embedding_model: String, face_count: usize, assignment: Vec<(i64, i64)> }`（`assignment` = face_id → 聚类簇 id）
  - `t_cmds::confirm_person(person_id: i64) -> Result<usize, String>`

- [ ] **Step 1: 写失败测试**

```rust
// in src-tauri/src/t_sqlite/person.rs tests
#[test]
fn confirming_a_person_marks_it_reviewed() {
    let conn = fixture();
    let id = insert_person(&conn, "Person 1");
    assert_eq!(Person::reviewed_at_with_conn(&conn, id).expect("read"), None);
    assert_eq!(Person::confirm_with_conn(&conn, id).expect("confirm"), 1);
    assert!(Person::reviewed_at_with_conn(&conn, id).expect("read").is_some());
}

#[test]
fn a_cluster_snapshot_records_the_face_to_cluster_mapping() {
    let conn = fixture();
    let person_a = insert_person(&conn, "Person 1");
    let person_b = insert_person(&conn, "Person 2");
    insert_face(&conn, 1, person_a);
    insert_face(&conn, 2, person_a);
    insert_face(&conn, 3, person_b);
    let id = Person::store_cluster_snapshot_with_conn(&conn, 0.45).expect("snapshot");
    let snapshot = Person::latest_cluster_snapshot_with_conn(&conn).expect("read");
    let snapshot = snapshot.expect("a snapshot exists");
    assert_eq!(snapshot.id, id);
    assert_eq!(snapshot.face_count, 3);
    assert_eq!(snapshot.assignment.len(), 3);
    assert_eq!(snapshot.assignment[0].0, 1);
    assert_eq!(snapshot.assignment[0].1, person_a);
    assert_eq!(snapshot.assignment[2].1, person_b);
}

#[test]
fn only_the_five_newest_snapshots_are_kept() {
    let conn = fixture();
    for _ in 0..7 {
        Person::store_cluster_snapshot_with_conn(&conn, 0.45).expect("snapshot");
    }
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM cluster_snapshots", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 5);
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-tauri; . ..\.tools\pcargo.ps1
cargo test --lib t_sqlite::person -- --test-threads=1
```

Expected: FAIL —— `Person::confirm` / `store_cluster_snapshot` 未定义。

- [ ] **Step 3: 加迁移 39**

在 `t_migration.rs` 的迁移分支链里，紧跟 `else if migration.version == 38 { ... }`（**A 已落地**的那条）之后加：

```rust
} else if migration.version == 39 {
    // The review marker is additive: a NULL reviewed_at means "not
    // reviewed yet". The merge batch id belongs to migration 38, which
    // A already shipped - this plan must not create a second migration
    // 38.
    let persons_exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='persons')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if persons_exists != 0 && !table_has_column(conn, "persons", "reviewed_at")? {
        conn.execute("ALTER TABLE persons ADD COLUMN reviewed_at INTEGER", [])
            .map_err(|e| format!("Migration 39 failed adding reviewed_at: {e}"))?;
    }
    // The merge history has to remember whether the merged source had
    // been confirmed, so the undo can restore the marker instead of
    // recreating the source as "not reviewed".
    let history_exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='person_merge_history')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if history_exists != 0 && !table_has_column(conn, "person_merge_history", "source_reviewed_at")? {
        conn.execute("ALTER TABLE person_merge_history ADD COLUMN source_reviewed_at INTEGER", [])
            .map_err(|e| format!("Migration 39 failed adding source_reviewed_at: {e}"))?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS cluster_snapshots (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            created_at INTEGER NOT NULL,
            threshold REAL NOT NULL,
            embedding_model TEXT NOT NULL,
            face_count INTEGER NOT NULL,
            assignment TEXT NOT NULL
        )",
    )
    .map_err(|e| format!("Migration 39 failed creating cluster_snapshots: {e}"))?;
}
```

同时把迁移列表里的版本号加到 39（找到当前最高版本 38 的那一条，按同样的结构加一条 `version: 39`）。**A 已落地**并占用了迁移 38（`person_merge_history.batch_id`）：不要再动它，也不要出现第二个迁移 38。

- [ ] **Step 4: 实现确认与快照读写**（`src-tauri/src/t_sqlite/person.rs`）

```rust
/// A stored clustering result: the state before human correction.
#[derive(Debug, Clone)]
pub struct ClusterSnapshot {
    pub id: i64,
    pub created_at: i64,
    pub threshold: f32,
    pub embedding_model: String,
    pub face_count: usize,
    /// face_id → cluster id (the person the clustering put it in).
    pub assignment: Vec<(i64, i64)>,
}

impl Person {
    /// Mark a person as reviewed by a human. A NULL reviewed_at means the
    /// person is still a machine proposal.
    pub fn confirm(person_id: i64) -> Result<usize, String> {
        let conn = open_conn()?;
        Self::confirm_with_conn(&conn, person_id)
    }

    /// Mark a person as reviewed by a human.
    pub fn confirm_with_conn(conn: &Connection, person_id: i64) -> Result<usize, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let changed = conn
            .execute(
                "UPDATE persons SET reviewed_at = ?1 WHERE id = ?2 AND reviewed_at IS NULL",
                params![now, person_id],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            // Either the person does not exist or it was already confirmed.
            let exists: i64 = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM persons WHERE id = ?1)",
                    params![person_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if exists == 0 {
                return Err(format!("Person {person_id} not found"));
            }
        }
        Ok(changed)
    }

    /// When the person was confirmed, if it ever was.
    pub fn reviewed_at(person_id: i64) -> Result<Option<i64>, String> {
        let conn = open_conn()?;
        Self::reviewed_at_with_conn(&conn, person_id)
    }

    /// When the person was confirmed, if it ever was.
    pub fn reviewed_at_with_conn(conn: &Connection, person_id: i64) -> Result<Option<i64>, String> {
        conn.query_row(
            "SELECT reviewed_at FROM persons WHERE id = ?1",
            params![person_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()
        .map_err(|e| e.to_string())
        .map(|value| value.flatten())
    }

    /// Store the current clustering result as a snapshot. Only the five
    /// newest snapshots are kept.
    pub fn store_cluster_snapshot(threshold: f32) -> Result<i64, String> {
        let conn = open_conn()?;
        Self::store_cluster_snapshot_with_conn(&conn, threshold)
    }

    /// Store the current clustering result as a snapshot.
    pub fn store_cluster_snapshot_with_conn(
        conn: &Connection,
        threshold: f32,
    ) -> Result<i64, String> {
        let mut statement = conn
            .prepare(
                "SELECT f.id, f.person_id, f.embedding_model
                 FROM faces f
                 WHERE f.person_id IS NOT NULL
                 ORDER BY f.id",
            )
            .map_err(|e| e.to_string())?;
        let rows: Vec<(i64, i64, String)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let embedding_model = rows
            .first()
            .map(|row| row.2.clone())
            .unwrap_or_default();
        let assignment: Vec<(i64, i64)> = rows.iter().map(|row| (row.0, row.1)).collect();
        let assignment_json = serde_json::to_string(&assignment)
            .map_err(|e| format!("serialize the snapshot: {e}"))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        conn.execute(
            "INSERT INTO cluster_snapshots (created_at, threshold, embedding_model, face_count, assignment)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![now, threshold, embedding_model, assignment.len(), assignment_json],
        )
        .map_err(|e| e.to_string())?;
        let id = conn.last_insert_rowid();
        // Keep only the five newest snapshots.
        conn.execute(
            "DELETE FROM cluster_snapshots
             WHERE id NOT IN (SELECT id FROM cluster_snapshots ORDER BY id DESC LIMIT 5)",
            [],
        )
        .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// The newest stored clustering result.
    pub fn latest_cluster_snapshot() -> Result<Option<ClusterSnapshot>, String> {
        let conn = open_conn()?;
        Self::latest_cluster_snapshot_with_conn(&conn)
    }

    /// The newest stored clustering result.
    pub fn latest_cluster_snapshot_with_conn(
        conn: &Connection,
    ) -> Result<Option<ClusterSnapshot>, String> {
        let row: Option<(i64, i64, f32, String, i64, String)> = conn
            .query_row(
                "SELECT id, created_at, threshold, embedding_model, face_count, assignment
                 FROM cluster_snapshots ORDER BY id DESC LIMIT 1",
                [],
                |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((id, created_at, threshold, embedding_model, face_count, assignment)) = row else {
            return Ok(None);
        };
        let assignment: Vec<(i64, i64)> = serde_json::from_str(&assignment)
            .map_err(|e| format!("read the snapshot: {e}"))?;
        Ok(Some(ClusterSnapshot {
            id,
            created_at,
            threshold,
            embedding_model,
            face_count: usize::try_from(face_count).unwrap_or(0),
            assignment,
        }))
    }
}
```

> `store_cluster_snapshot` 的实现放在 `Person` impl 里是为了复用 `open_conn()`；如果 `person.rs` 已经过大，把这三段挪到 `src-tauri/src/t_sqlite/snapshot.rs` 并在 `t_sqlite.rs` 里 `mod snapshot;` 也可以——但**不要**新建 crate 依赖。

**让人物列表带出 `reviewed_at`**：确认标记要能在前端显示，所以人物载荷里必须带 `reviewed_at`。给 `Person` 结构体加一个字段，并把两条查询都带上它：

```rust
pub struct Person {
    pub id: i64,
    pub name: Option<String>,
    pub count: Option<i64>,
    pub thumbnail: Option<String>, // Base64 encoded face thumbnail
    /// When a human confirmed this cluster. NULL means "not reviewed yet".
    pub reviewed_at: Option<i64>,
}
```

```rust
    // get_all
    let query = "
        SELECT p.id, p.name, COUNT(f.id) as count, p.thumbnail, p.reviewed_at
        FROM persons p
        LEFT JOIN faces f ON f.person_id = p.id
        GROUP BY p.id
        ORDER BY {order_clause}
    ";
```

分页查询同理（`SELECT p.id, p.name, COUNT(DISTINCT a.id) as count, p.thumbnail, p.reviewed_at`）。**两处都要改**，否则左栏列表和簇网格会给出不一样的确认状态。

- [ ] **Step 5: 在聚类完成后写快照**（`src-tauri/src/t_cluster.rs`）

在 `cluster_faces` 里，分配事务 `COMMIT` 之后（`total_assigned = assigned;` 那一行之后、生成缩略图之前）加：

```rust
    // The clustering result is the state before any human correction. The
    // evaluation set is derived from it, so it has to be stored before the
    // user starts merging and splitting.
    if let Err(error) = crate::t_sqlite::Person::store_cluster_snapshot(threshold) {
        crate::t_log::lap_warn!("could not store the cluster snapshot: {error}");
    }
```

> `threshold` 用 `cluster_faces` 里传给 `cluster_embeddings_core` 的同一个值（`t_cluster.rs:2049` 那一处）。`embedding_model` 不需要新增参数：快照从 `faces.embedding_model` 读。

- [ ] **Step 6: 加 `confirm_person` 命令**（`src-tauri/src/t_cmds.rs`）

```rust
/// mark a person as reviewed by a human
#[tauri::command]
pub fn confirm_person(person_id: i64) -> Result<usize, String> {
    t_sqlite::Person::confirm(person_id)
        .map_err(|e| format!("Error while confirming the person: {e}"))
}
```

并在 `src-tauri/src/lib.rs` 的 `invoke_handler` 列表里，紧跟 `t_cmds::rename_person,` 之后加 `t_cmds::confirm_person,`。

- [ ] **Step 7: 跑测试与 clippy**

```powershell
cargo test --lib t_sqlite -- --test-threads=1
cargo test --lib t_migration -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
```

Expected: 0 failed；clippy 0 告警。

- [ ] **Step 8: 提交**

```powershell
git add src-tauri/src/t_migration.rs src-tauri/src/t_sqlite/person.rs src-tauri/src/t_cluster.rs src-tauri/src/t_cmds.rs src-tauri/src/lib.rs
git commit -m "feat(face): store the clustering snapshot and the human review marker"
```

---

### Task 2: 复用 A 的批量合并与批次撤销（补上确认标记的撤销）

**Files:**
- Modify: `src-tauri/src/t_sqlite/person.rs`（`merge_batch_with_conn` 写历史时多记一列；`undo_last_merge_batch_with_conn` 还原时把它写回）

**Interfaces:**
- Reuses（**A 已落地，不要重写**）：`t_sqlite::Person::merge_batch_with_conn(conn, source_ids, target_id, new_name)`、`t_sqlite::Person::undo_last_merge_batch_with_conn(conn)`、`t_sqlite::Person::has_merge_undo()`、`t_cmds::merge_persons_batch(source_ids, target_id, new_name)`
- Consumes: Task 1 的迁移 39（`person_merge_history.source_reviewed_at`）
- Produces: 合并历史行多一列 `source_reviewed_at`；撤销时还原出来的源人物带着原来的确认标记

> **A 已落地，不要重写**：多选合并与整批撤销的**唯一实现**是 A 的 `Person::merge_batch_with_conn` / `Person::undo_last_merge_batch_with_conn` / `has_merge_undo` 与命令 `merge_persons_batch`。本任务**不新增第二份合并实现**，也不新增 `merge_persons_many` 之类的命令或前端封装。
>
> **A 留下的洞**：合并历史记了源人物的 `name` 与 `name_source`，**没记 `reviewed_at`**。撤销一次合并会用新 id 重建源人物，于是**一个确认过的簇被撤销后变成「未确认」**——评测集里它就不再计入已标注的脸。本任务用迁移 39 的 `source_reviewed_at` 把它补上。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn undoing_a_merge_restores_the_reviewed_marker() {
    let conn = fixture();
    let target = insert_person(&conn, "Alice");
    let source = insert_person(&conn, "Bob");
    insert_face(&conn, 1, source);
    conn.execute("UPDATE persons SET reviewed_at = 1 WHERE id = ?1", params![source])
        .expect("confirm");
    Person::merge_batch_with_conn(&conn, &[source], target, None).expect("merge");
    let restored = Person::undo_last_merge_batch_with_conn(&conn).expect("undo");
    assert_eq!(restored, 1);
    let reviewed: Option<i64> = conn
        .query_row(
            "SELECT reviewed_at FROM persons WHERE name = 'Bob'",
            [],
            |row| row.get(0),
        )
        .expect("read");
    assert_eq!(
        reviewed,
        Some(1),
        "a confirmed cluster keeps its confirmation after an undo"
    );
}
```

> 测试夹具的 `persons` 表要有 `reviewed_at` 列（跟 Task 1 用同一套隔离库模式）。

- [ ] **Step 2: 运行测试确认失败**

```powershell
cargo test --lib t_sqlite::person -- --test-threads=1
```

Expected: FAIL —— 还原出来的人物 `reviewed_at` 是 NULL（历史行里根本没有这一列）。

- [ ] **Step 3: 让历史行记住源人物的确认标记**

`merge_batch_with_conn` 读源人物时多读一列 `reviewed_at`，写历史行时多写一列：

```rust
    // The source's review marker travels with the history row: without it
    // the undo would recreate the source as "not reviewed".
    let source_reviewed_at: Option<i64> = tx
        .query_row(
            "SELECT reviewed_at FROM persons WHERE id = ?1",
            params![source_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .flatten();
```

`SourceInfo` 结构体多一个 `reviewed_at: Option<i64>` 字段，写历史的那条 INSERT 变成：

```sql
INSERT INTO person_merge_history (source_id, source_name, source_name_source, source_reviewed_at, target_id, face_ids, merged_at, batch_id)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
```

- [ ] **Step 4: 让撤销把它写回去**

`undo_last_merge_batch_with_conn` 读历史行时多读一列，重建人物时写回：

```rust
    // The restored person keeps the review marker it had before the merge.
    let restored_id: i64 = tx
        .query_row(
            "INSERT INTO persons (id, name, name_source, reviewed_at, created_at)
             VALUES ((SELECT MAX(id) + 1 FROM persons), ?1, ?2, ?3, ?4)
             RETURNING id",
            params![source_name, source_name_source, source_reviewed_at, now],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
```

`HistoryRow` 元组与 `SELECT id, source_id, source_name, source_name_source, source_reviewed_at, target_id, face_ids` 的读法同步加一位。**迁移 39 之前写的历史行** `source_reviewed_at` 是 NULL，还原出来就是「未确认」——与合并前一致，行为不回退。

- [ ] **Step 5: 跑测试与 clippy**

```powershell
cargo test --lib t_sqlite -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
```

Expected: 0 failed；clippy 0 告警。

- [ ] **Step 6: 提交**

```powershell
git add src-tauri/src/t_sqlite/person.rs
git commit -m "fix(person): keep the review marker when a merge is undone"
```

---

### Task 3: 前端的确认标记（确认簇）

**Files:**
- Modify: `src-vite/src/components/Person.vue`（左栏人物项加确认按钮与确认标记）
- Modify: `src-vite/src/common/api.js`（`confirmPerson` 封装）

**Interfaces:**
- Consumes: `confirm_person` 命令（Task 1）与人物载荷里的 `reviewed_at`（Task 1）
- Produces: `api.js` 的 `confirmPerson(personId)`；左栏人物项上的确认按钮与已确认标记

> **A 已落地，不要重做**：多选与整批合并（`PersonGrid.vue` 的复选框 + `PersonMergeDialog.vue`）是 A 的产物，前端封装 `mergePersonsBatch` / `undoLastPersonMerge` / `hasPersonMergeUndo` 已经在 `api.js` 里；本任务**不碰**它们，也**不新增** `mergePersonsMany` 之类的封装。
>
> **拖拽合并不做**：A 的设计文档 §3 非目标写明「拖拽合并：不做，用复选框」。本计划**沿用这个决定**，原先的拖拽合并步骤就此删除；只有产品负责人**明确重新打开**这个决定时，才把它写回本任务并写明理由。

- [ ] **Step 1: 加 API 封装**（`src-vite/src/common/api.js`）

```javascript
// mark a person as reviewed by a human
export async function confirmPerson(personId) {
  try {
    return await invoke('confirm_person', { personId });
  } catch (error) {
    console.error('Failed to confirm person:', error);
    throw error;
  }
}
```

> 批量合并不要在这里加封装：A 的 `mergePersonsBatch(sourceIds, targetId, newName)`（`api.js`）已经在了，再加一个 `mergePersonsMany` 只会让人不知道该调哪个。

- [ ] **Step 2: 写确认动作**（`src-vite/src/components/Person.vue`）

左栏每个人物项上放一个确认位：**未确认**时是一个可点的空框，**已确认**时是一个实心确认标记：

```html
<!-- Confirmation marker and action on a sidebar person item -->
<button
  v-if="!person.reviewed_at"
  class="btn btn-xs btn-ghost shrink-0"
  :disabled="confirmBusy === person.id"
  :title="$t('menu.person.confirm_cluster')"
  @click.stop="confirmPersonNow(person)"
>
  <IconUnChecked class="w-3.5 h-3.5" />
</button>
<span
  v-else
  class="shrink-0 text-primary"
  :title="$t('menu.person.cluster_confirmed')"
>
  <IconChecked class="w-3.5 h-3.5" />
</span>
```

```javascript
// The confirm action on a sidebar person item.
const confirmBusy = ref<number | null>(null);

async function confirmPersonNow(person: any) {
  confirmBusy.value = person.id;
  try {
    await confirmPerson(person.id);
    // The marker lives on the person, so the sidebar list has to reload.
    await loadPersons(true, true);
    toast.success(translate('menu.person.cluster_confirmed'));
  } catch (error) {
    console.error('confirmPerson error:', error);
    toast.error(String(error));
  } finally {
    confirmBusy.value = null;
  }
}
```

> `Person.vue` 里还要补三处 import：`confirmPerson`（`@/common/api`）、`IconChecked` 与 `IconUnChecked`（`@/common/icons`）。`loadPersons` 与 `toast` 已经在文件里了。

「确认」= 人已经看过这个簇，里面是同一个人。它是评测集里「这个人脸归属是人工判断」的来源。**确认标记只放左栏**（A 的设计文档 §2 决定 1：确认标记留在左栏，簇网格只管浏览与多选合并）。

- [ ] **Step 3: 跑前端门禁**

```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run typecheck
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:component
```

Expected: 0 类型错误；组件用例全绿。

- [ ] **Step 4: 提交**

```powershell
git add src-vite/src/components/Person.vue src-vite/src/common/api.js
git commit -m "feat(person): mark a cluster as reviewed by a human"
```

---

### Task 4: 新文案的 19 个 locale

**Files:**
- Modify: `src-vite/src/locales/*.json`（19 个文件）

**Interfaces:**
- Consumes: Task 3 用到的新 key：`menu.person.confirm_cluster`、`menu.person.cluster_confirmed`
- Produces: 19 个 locale 都有这两个 key

> **A 已落地，不要重复加**：网格与合并弹框的文案（`menu.person.grid_*`、`menu.person.merge_dialog_*`）已由 A 加进 19 个 locale。本任务**只加确认标记的文案**，不要再造同义 key。

- [ ] **Step 1: 找齐 locale 文件**

```powershell
Get-ChildItem C:\Users\Admin\Desktop\lap-dev\src-vite\src\locales\*.json | Select-Object -ExpandProperty Name
```

- [ ] **Step 2: 给每个文件补两个 key**

在每个 `src/locales/<lang>.json` 的 `menu.person` 对象内补：

```json
"confirm_cluster": "Mark as reviewed",
"cluster_confirmed": "Reviewed"
```

每个语言用**该语言的实际文案**，不要照抄英文；至少 zh-CN、zh-TW、ja、de、fr、es 要真的翻过。

- [ ] **Step 3: 跑 locale 门禁**

```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-vite
& 'C:\Program Files\nodejs\corepack.cmd' pnpm run test:locales
```

Expected: 通过——`localeKeys` 的棘轮已经收紧到 **0**（每个 locale 都必须带齐英文的全部 key），所以新增 key 之后**不需要**改基线数字；`zh-CN` / `zh-TW` 必须一个 key 都不差。

- [ ] **Step 4: 提交**

```powershell
git add src-vite/src/locales
git commit -m "feat(locales): add the cluster confirmation strings"
```

---

### Task 5: 从产品状态派生评测集

**Files:**
- Create: `src-tauri/src/t_face/eval_set/mod.rs`
- Create: `src-tauri/src/t_face/eval_set/export.rs`
- Modify: `src-tauri/src/t_face.rs`（加 `pub mod eval_set;`）
- Modify: `src-tauri/src/lib.rs`（CLI 接线）

**Interfaces:**
- Consumes: `t_sqlite::Person::{latest_cluster_snapshot, reviewed_at}`、`t_face::dump::{write_dataset, DumpFace}`、`t_face::{align_face_to_template, load_for_face_analysis, FaceBox}`、`t_cluster::parse_face_quality`
- Produces: `lap eval-set export --db <db> --out <workspace>`，写出 `dataset.bin` / `snapshot.json` / `labels.tsv` / `manifest.tsv` / `labels.meta.json` / `interventions.json`

> 模块必须放在 `t_face` 之下：`align_face_to_template`（`t_face.rs:217`）与 `load_for_face_analysis`（`t_face.rs:276`）是 `t_face` 的私有函数，只有后代模块能调用。

- [ ] **Step 1: 写失败测试**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// A library with two clusters, one of them reviewed.
    fn fixture() -> (rusqlite::Connection, i64) {
        let conn = rusqlite::Connection::open_in_memory().expect("memory db");
        conn.execute_batch(
            "CREATE TABLE albums (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT);
             CREATE TABLE afolders (id INTEGER PRIMARY KEY AUTOINCREMENT, album_id INTEGER, name TEXT, path TEXT);
             CREATE TABLE afiles (id INTEGER PRIMARY KEY AUTOINCREMENT, folder_id INTEGER, name TEXT);
             CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0, reviewed_at INTEGER);
             CREATE TABLE faces (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER, bbox TEXT, embedding BLOB, person_id INTEGER, embedding_model TEXT);
             CREATE TABLE cluster_snapshots (id INTEGER PRIMARY KEY AUTOINCREMENT, created_at INTEGER NOT NULL, threshold REAL NOT NULL, embedding_model TEXT NOT NULL, face_count INTEGER NOT NULL, assignment TEXT NOT NULL);",
        )
        .expect("schema");
        conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'lib', 'D:/eval/library')", [])
            .expect("album");
        conn.execute("INSERT INTO afolders (id, album_id, name, path) VALUES (1, 1, 'shoot', 'D:/eval/library/shoot')", [])
            .expect("folder");
        conn.execute("INSERT INTO afiles (id, folder_id, name) VALUES (1, 1, 'a.jpg')", [])
            .expect("file");
        conn.execute("INSERT INTO persons (id, name, name_source) VALUES (1, 'Person 1', 1)", [])
            .expect("person");
        conn.execute("INSERT INTO persons (id, name, name_source) VALUES (2, 'Person 2', 1)", [])
            .expect("person");
        let bbox = r#"{"x":1.0,"y":2.0,"width":10.0,"height":20.0,"confidence":0.9,"landmarks":null}"#;
        let embedding: Vec<u8> = [0.1f32, 0.2, 0.3, 0.4]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        for (index, person) in [(1i64, 1i64), (2, 1), (3, 2)] {
            conn.execute(
                "INSERT INTO faces (id, file_id, bbox, embedding, person_id, embedding_model) VALUES (?1, 1, ?2, ?3, ?4, 'r50')",
                rusqlite::params![index, bbox, embedding, person],
            )
            .expect("face");
        }
        // The snapshot says face 3 was in cluster 1 with the others.
        conn.execute(
            "INSERT INTO cluster_snapshots (created_at, threshold, embedding_model, face_count, assignment) VALUES (1, 0.45, 'r50', 3, ?1)",
            rusqlite::params![r#"[{"face_id":1,"cluster":1},{"face_id":2,"cluster":1},{"face_id":3,"cluster":1}]"#],
        )
        .expect("snapshot");
        (conn, 1)
    }

    #[test]
    fn a_split_is_reported_as_an_over_merge_event() {
        let (conn, _) = fixture();
        let report = collect(&conn).expect("collect");
        // Person 2 holds a face that the clustering put in cluster 1, so the
        // human split one cluster into two: the algorithm over-merged.
        assert_eq!(report.over_merge_events, 1);
        assert_eq!(report.under_merge_events, 0);
    }

    #[test]
    fn an_unreviewed_person_is_not_scored() {
        let (conn, _) = fixture();
        let report = collect(&conn).expect("collect");
        assert_eq!(report.scored_faces, 0, "nobody confirmed a cluster yet");
        assert_eq!(report.unreviewed_faces, 3);
    }

    #[test]
    fn a_confirmed_person_is_scored() {
        let (conn, _) = fixture();
        conn.execute("UPDATE persons SET reviewed_at = 1 WHERE id = 1", [])
            .expect("confirm");
        let report = collect(&conn).expect("collect");
        assert_eq!(report.scored_faces, 2);
        assert_eq!(report.unreviewed_faces, 1);
        assert_eq!(report.source, "human");
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cargo test --lib t_face::eval_set -- --test-threads=1
```

Expected: FAIL —— `collect` 未定义。

- [ ] **Step 3: 实现派生逻辑**（`export.rs`）

```rust
//! Derive the evaluation set from the product state.
//!
//! There is no hand-written label file: the ground truth is the person
//! assignment a human arrived at, and only the clusters a human confirmed
//! count as labelled. The clustering snapshot says what the machine
//! proposed, so the difference between the two is the human intervention.

use serde_json::json;

/// One face as the evaluation set sees it.
#[derive(Debug, Clone)]
pub struct EvaluationFace {
    pub face_index: usize,
    pub file_id: i64,
    pub embedding: Vec<f32>,
    pub quality: f32,
    pub confidence: f32,
    pub person_id: i64,
    pub person_name: String,
    pub reviewed: bool,
    pub snapshot_cluster: Option<i64>,
}

/// What the export derived.
#[derive(Debug, Clone)]
pub struct EvaluationReport {
    pub faces: Vec<EvaluationFace>,
    pub scored_faces: usize,
    pub unreviewed_faces: usize,
    pub unassigned_faces: usize,
    pub over_merge_events: usize,
    pub under_merge_events: usize,
    pub source: String,
}

/// Derive the evaluation set from the database.
pub fn collect(conn: &rusqlite::Connection) -> Result<EvaluationReport, String> {
    // 1. The newest snapshot: what the machine proposed.
    let snapshot = read_snapshot(conn)?;
    // 2. The faces and the person a human assigned them to.
    let mut statement = conn
        .prepare(
            "SELECT f.id, f.file_id, f.embedding, f.bbox, f.person_id, p.name, p.reviewed_at
             FROM faces f
             LEFT JOIN persons p ON p.id = f.person_id
             ORDER BY f.id",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<Vec<u8>>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<i64>>(6)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    // ... build the faces, count the reviewed ones ...
    // 3. The cross of snapshot clusters against the current persons:
    //    a person holding faces from two snapshot clusters is an
    //    over-merge the human split; a snapshot cluster spread over two
    //    persons is an under-merge the human merged.
    // 4. source = "human" only when every scored face belongs to a
    //    reviewed person; otherwise "partial".
    Ok(report)
}
```

第 3 步的具体算法（写在 `collect` 里，用 `BTreeMap` 保证确定性）：

```rust
    // cluster id → the people its faces ended up in
    let mut cluster_to_people: std::collections::BTreeMap<i64, std::collections::BTreeSet<i64>> =
        std::collections::BTreeMap::new();
    // person id → the snapshot clusters its faces came from
    let mut person_to_clusters: std::collections::BTreeMap<i64, std::collections::BTreeSet<i64>> =
        std::collections::BTreeMap::new();
    for face in &faces {
        let Some(cluster) = face.snapshot_cluster else { continue };
        cluster_to_people.entry(cluster).or_default().insert(face.person_id);
        person_to_clusters.entry(face.person_id).or_default().insert(cluster);
    }
    let under_merge_events = cluster_to_people.values().filter(|people| people.len() > 1).count();
    let over_merge_events = person_to_clusters.values().filter(|clusters| clusters.len() > 1).count();
```

- [ ] **Step 4: 写文件**

`export.rs` 再加一个 `write_evaluation_set(out, report, snapshot)`，写出：

- `dataset.bin`：用 `t_face::dump::write_dataset`，`group`/`identity` 写人物的稠密编号（按人物名排序），`file_index` 写 `file_id`（用 `u32::try_from`）。
- `labels.tsv`：`face_index → person_id → status(ok|skip) → source(reviewed|unreviewed)`，**派生**，人不写。
- `manifest.tsv`：`face_index → 原图相对路径 / bbox / crop 路径 / 人物 / 快照簇`。
- `snapshot.json`：本次使用的快照（id、created_at、threshold、embedding_model、face_count、assignment）。
- `labels.meta.json`：`source`（`human` / `partial`）、dataset SHA-256、快照 id、模型、阈值、`coverage` 声明（`detector_found_faces_only: true`、`detection_recall_measured: false`）。
- `interventions.json`：误合并/漏合并事件明细 + 每千张脸干预率。

干预率的定义（**不要**改口径）：

```rust
    let interventions = over_merge_events + under_merge_events;
    let per_thousand = if report.scored_faces + report.unreviewed_faces > 0 {
        (interventions as f64 * 1000.0) / (report.scored_faces + report.unreviewed_faces) as f64
    } else {
        0.0
    };
```

- [ ] **Step 5: CLI 接线**

在 `src-tauri/src/lib.rs` 里照着既有的 `t_face::eval::parse_cli` 分支加一个 `t_face::eval_set::parse_cli` 分支，退出码约定：0 = 成功，1 = 运行失败，2 = 参数错误。**必须**用 `attach_bench_console()`（release 是 GUI subsystem，没有它输出会消失）。

- [ ] **Step 6: 跑测试与 clippy**

```powershell
cargo test --lib t_face::eval_set -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
```

- [ ] **Step 7: 提交**

```powershell
git add src-tauri/src/t_face/eval_set src-tauri/src/t_face.rs src-tauri/src/lib.rs
git commit -m "feat(eval-set): derive the evaluation set from the product state"
```

---

### Task 6: 评测指标与人工干预率

**Files:**
- Create: `src-tauri/src/t_face/eval_set/score.rs`
- Modify: `src-tauri/src/t_face/eval_set/mod.rs`

**Interfaces:**
- Consumes: Task 5 写出的 `dataset.bin` + `labels.tsv` + `labels.meta.json` + `interventions.json`
- Produces: `lap eval-set score --dataset --labels --meta --out <report.json>`

- [ ] **Step 1: 写失败测试**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_refuses_a_label_file_that_is_not_human() {
        let (dir, _) = fixture();
        std::fs::write(dir.join("labels.meta.json"), r#"{"schema":1,"source":"partial"}"#)
            .expect("meta");
        let error = run(&ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        })
        .expect_err("a partial label file must be refused");
        assert!(error.contains("human"), "the error must say what is missing: {error}");
    }

    #[test]
    fn score_is_reproducible_byte_for_byte() {
        let (dir, _) = fixture();
        let first = serde_json::to_string(&run(&ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        }).expect("first")).expect("json");
        let second = serde_json::to_string(&run(&ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        }).expect("second")).expect("json");
        assert_eq!(first, second, "the same input must produce the same report");
    }

    #[test]
    fn score_reports_the_intervention_rate_separately_from_the_accuracy() {
        let (dir, _) = fixture();
        let report = run(&ScoreOptions {
            dataset: dir.join("dataset.bin"),
            labels: dir.join("labels.tsv"),
            meta: dir.join("labels.meta.json"),
            threshold: 0.45,
        })
        .expect("score");
        assert!(report.get("intervention").is_some(), "the intervention block is present");
        assert!(report.get("metrics").is_some(), "the accuracy block is present");
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

```powershell
cargo test --lib t_face::eval_set -- --test-threads=1
```

- [ ] **Step 3: 实现 `score`**

```rust
//! Score the derived evaluation set.
//!
//! Two blocks, never mixed: the accuracy metrics (which need a human
//! confirmed ground truth) and the intervention metrics (which only need
//! the clustering snapshot and the current person assignment).

pub fn run(options: &ScoreOptions) -> Result<serde_json::Value, String> {
    // The provenance file is mandatory: a score without proof that the
    // labels are human is not an accuracy number.
    let meta_text = std::fs::read_to_string(&options.meta)
        .map_err(|e| format!("read {}: {e}", options.meta.display()))?;
    let meta = LabelsMeta::parse(&meta_text)?;
    if !meta.is_human() {
        return Err(format!(
            "{} declares source {:?}: only a human annotation is an accuracy source",
            options.meta.display(),
            meta.source
        ));
    }
    // Read the dataset and the labels, build the truth vector, and call
    // `t_cluster::evaluate_embedding_dataset` — the exact CPU path with a
    // fixed RNG seed. Never re-implement the clustering here.
    // Then read interventions.json and put it in its own block.
    Ok(json!({
        "faces_scored": faces.len(),
        "threshold": options.threshold,
        "threshold_kind": "distance",
        "metrics": metrics,
        "intervention": intervention,
    }))
}
```

> `intervention` 直接来自 `interventions.json`（Task 5 写的），**不要**在 score 里重新计算——口径只有一处。

- [ ] **Step 4: 跑测试与 clippy**

```powershell
cargo test --lib t_face::eval_set -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
```

- [ ] **Step 5: 提交**

```powershell
git add src-tauri/src/t_face/eval_set
git commit -m "feat(eval-set): score the accuracy and the human intervention separately"
```

---

### Task 7: 双标注一致率、门禁脚本、基线与手册

**Files:**
- Create: `src-tauri/src/t_face/eval_set/agree.rs`
- Create: `.verify/run_p0_gate.ps1`
- Create: `scripts/p0_baseline.json`
- Create: `docs/P0_1_ANNOTATION_GUIDE.md`
- Modify: `.gitignore`

**Interfaces:**
- Produces: `lap eval-set agree --a <labels.tsv> --b <labels.tsv>`（Cohen's kappa）、门禁脚本、基线文件、手册

- [ ] **Step 1: 实现 `agree`**

kappa 定义在**成对决策**上（两个人是否认为两张脸是同一人）：

```rust
//! Measure how two annotations of the same set agree.
//!
//! Cohen's kappa is computed over the same/different decision on every
//! pair of faces both annotators labelled. Relabelling p001 to p002 is
//! the same clustering and must not count as a disagreement; splitting a
//! pair that the other annotator keeps together must lower the kappa.

pub fn agree(left_text: &str, right_text: &str) -> Result<serde_json::Value, String> {
    // ... build both label sets ...
    // ... count true_same / false_same / true_different / false_different
    //     over the face pairs both annotators labelled ...
    // kappa = (observed - expected) / (1 - expected), with the
    // degenerate case (expected == 1) reported as 1.0.
    Ok(json!({
        "faces_compared": compared,
        "agreement": (agreement * 10000.0).round() / 10000.0,
        "kappa": (kappa * 10000.0).round() / 10000.0,
    }))
}
```

测试必须覆盖三个事实：两份完全相同的标注 → kappa 1.0；**只改了身份编号**（p001↔p002 互换）→ 脸级 agreement 0.0 但 kappa 1.0（同一个聚类）；一个把另一人合并的对拆开 → kappa < 1.0。

- [ ] **Step 2: 写门禁脚本**

```powershell
# P0-1 gate: the derived evaluation set must not regress.
#
# The metrics are accuracy numbers, so they may only improve. A missing
# evaluation set is a skip, not a failure: CI has no dataset.
$ErrorActionPreference = 'Stop'

$Repo = Split-Path -Parent $PSScriptRoot
$Evalset = Join-Path $Repo '.verify\evalset'
$Baseline = Join-Path $Repo 'scripts\p0_baseline.json'
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
$Threshold = 0.45

if (-not (Test-Path (Join-Path $Evalset 'dataset.bin'))) {
    Write-Output 'P0-1 gate skipped: no evaluation set in .verify\evalset'
    exit 0
}
if (-not (Test-Path $Binary)) {
    Write-Error "release binary missing: $Binary"
    exit 1
}

$Report = Join-Path $Evalset 'report.json'
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --out $Report
if ($LASTEXITCODE -ne 0) { Write-Error "eval-set score failed"; exit 1 }

$Current = Get-Content $Report -Raw | ConvertFrom-Json
$Base = Get-Content $Baseline -Raw | ConvertFrom-Json
$Failures = @()
foreach ($Property in $Base.metrics.PSObject.Properties) {
    $Name = $Property.Name
    $Expected = [double]$Property.Value
    $Actual = [double]$Current.metrics.$Name
    if ($Actual -lt $Expected) { $Failures += "$Name dropped: $Actual < $Expected" }
}
if ($Base.PSObject.Properties.Name -contains 'intervention_rate_per_1000') {
    $Expected = [double]$Base.intervention_rate_per_1000
    $Actual = [double]$Current.intervention.intervention_rate_per_1000
    if ($Actual -gt $Expected) { $Failures += "intervention rate rose: $Actual > $Expected" }
}
if ($Failures.Count -gt 0) {
    foreach ($Failure in $Failures) { Write-Output $Failure }
    Write-Error 'P0-1 gate failed: the evaluation set regressed'
    exit 1
}
Write-Output 'P0-1 gate passed'
exit 0
```

- [ ] **Step 3: 写基线**

```json
{
  "schema": 1,
  "source": "human",
  "threshold": 0.45,
  "threshold_kind": "distance",
  "metrics": {},
  "intervention_rate_per_1000": null
}
```

`metrics` 初始为空、`intervention_rate_per_1000` 初始为 `null`：**评测集还没建起来，基线必须是空的**。不得用代理标签的数字填进去。

- [ ] **Step 4: 写手册**（`docs/P0_1_ANNOTATION_GUIDE.md`）

1. **准备**：debug 构建（`com.julyx10.lap.debug` profile）；把**副本**库注册进去；扫描；建高精度人脸索引；跑一次聚类。
2. **看**：人物列表里逐个看脸图网格。合并用**簇网格的复选框**多选（A 已落地；没有拖拽合并——见设计文档 §3 的非目标）。
3. **确认**：左栏人物项上点一下空框＝「这个簇我看过了，里面是同一个人」，确认过的簇显示确认标记。**只有确认过的簇才会进入 F1 类指标**。
4. **未分组脸**：聚类后 `person_id` 为空的脸要逐张处理（归入某人）。它们不参与计分，但会在报告里计数。
5. **导出**：`lap eval-set export --db <db> --out .verify\evalset`。
6. **不要做的事**：不要在导出前重新聚类（会覆盖人工结果，也会换掉快照）；不要把目录名当身份；不要跳过确认就期待出现准确率数字。
7. **双标注**：第二位标注者独立标 20% 的子集 → `lap eval-set agree`，把 kappa 记进 `labels.meta.json`。

- [ ] **Step 5: 更新 `.gitignore`**

```
# P0-1 evaluation set: the dataset and the crops are large and
# reproducible from the labels, so only the labels and the baseline
# live in git.
.verify/evalset/
```

- [ ] **Step 6: 跑测试并提交**

```powershell
cargo test --lib t_face::eval_set -- --test-threads=1
git add src-tauri/src/t_face/eval_set .verify/run_p0_gate.ps1 scripts/p0_baseline.json docs/P0_1_ANNOTATION_GUIDE.md .gitignore
git commit -m "docs(eval-set): add the agreement check, the gate script and the correction guide"
```

---

### Task 8: 端到端冒烟与全量门禁

**Files:**
- Create: `.verify/run_p0_smoke.ps1`
- Create: `.verify/p0_smoke_fixture.py`
- Modify: `PROJECT_STATUS.md`（记录结论）

- [ ] **Step 1: 写夹具脚本**

`.verify/p0_smoke_fixture.py` 造一个假图库和一份带快照、人物、确认标记与人脸的评测库：

```python
"""Build the P0-1 smoke fixture: a fake library and an evaluation database."""
import json
import pathlib
import sqlite3
import struct
import sys

root = pathlib.Path(sys.argv[1])
library = root / "library"
library.mkdir(parents=True, exist_ok=True)

for index in range(6):
    path = library / f"shoot{index % 3}" / f"{index:03}.jpg"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(f"fixture-{index}".encode())

db_path = root / "eval.db"
if db_path.exists():
    db_path.unlink()
conn = sqlite3.connect(db_path)
conn.executescript(
    """
    CREATE TABLE albums (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT);
    CREATE TABLE afolders (id INTEGER PRIMARY KEY AUTOINCREMENT, album_id INTEGER, name TEXT, path TEXT);
    CREATE TABLE afiles (id INTEGER PRIMARY KEY AUTOINCREMENT, folder_id INTEGER, name TEXT);
    CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0, reviewed_at INTEGER);
    CREATE TABLE faces (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER, bbox TEXT, embedding BLOB, person_id INTEGER, embedding_model TEXT);
    CREATE TABLE cluster_snapshots (id INTEGER PRIMARY KEY AUTOINCREMENT, created_at INTEGER NOT NULL, threshold REAL NOT NULL, embedding_model TEXT NOT NULL, face_count INTEGER NOT NULL, assignment TEXT NOT NULL);
    """
)
root_path = str(library).replace("\\", "/")
conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'eval', ?)", (root_path,))
conn.execute(
    "INSERT INTO afolders (id, album_id, name, path) VALUES (1, 1, 'shoot0', ?)",
    (f"{root_path}/shoot0",),
)
for index in range(6):
    conn.execute(
        "INSERT INTO afiles (id, folder_id, name) VALUES (?1, 1, ?2)",
        (index + 1, f"{index:03}.jpg"),
    )
bbox = json.dumps(
    {"x": 1.0, "y": 2.0, "width": 10.0, "height": 20.0, "confidence": 0.9, "landmarks": None}
)
embedding = struct.pack("<4f", 0.1, 0.2, 0.3, 0.4)
# Faces 1-3 are one cluster, faces 4-6 the other.
for index in range(6):
    cluster = 1 if index < 3 else 2
    person = cluster
    conn.execute(
        "INSERT INTO faces (id, file_id, bbox, embedding, person_id, embedding_model)"
        " VALUES (?1, ?2, ?3, ?4, ?5, 'r50')",
        (index + 1, index + 1, bbox, embedding, person),
    )
conn.execute("INSERT INTO persons (id, name, name_source) VALUES (1, 'Person 1', 1)")
conn.execute("INSERT INTO persons (id, name, name_source) VALUES (2, 'Person 2', 1)")
# One person is confirmed, the other is not.
conn.execute("UPDATE persons SET reviewed_at = 1 WHERE id = 1")
# The human split cluster 2: face 6 now belongs to person 3.
conn.execute("INSERT INTO persons (id, name, name_source) VALUES (3, 'Person 3', 1)")
conn.execute("UPDATE faces SET person_id = 3 WHERE id = 6")
assignment = json.dumps(
    [{"face_id": i + 1, "cluster": 1 if i < 3 else 2} for i in range(6)]
)
conn.execute(
    "INSERT INTO cluster_snapshots (created_at, threshold, embedding_model, face_count, assignment)"
    " VALUES (1, 0.45, 'r50', 6, ?1)",
    (assignment,),
)
conn.commit()
conn.close()
print(json.dumps({"library": str(library), "db": str(db_path)}))
```

- [ ] **Step 2: 写冒烟脚本**

```powershell
# P0-1 smoke test: the whole chain on a synthetic fixture.
# It never touches a real photo library.
$ErrorActionPreference = 'Stop'

$Repo = Split-Path -Parent $PSScriptRoot
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
$Work = Join-Path $Repo '.verify\p0_smoke'
if (Test-Path $Work) { Remove-Item -Recurse -Force $Work }
New-Item -ItemType Directory -Path $Work | Out-Null

python (Join-Path $PSScriptRoot 'p0_smoke_fixture.py') $Work
$Db = Join-Path $Work 'eval.db'
$Evalset = Join-Path $Work 'evalset'

# 1. export derives the set and reports the intervention.
& $Binary eval-set export --db $Db --out $Evalset | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'export failed' }
foreach ($File in @('dataset.bin', 'labels.tsv', 'manifest.tsv', 'labels.meta.json', 'interventions.json')) {
    if (-not (Test-Path (Join-Path $Evalset $File))) { throw "export did not write $File" }
}
$Meta = Get-Content (Join-Path $Evalset 'labels.meta.json') -Raw | ConvertFrom-Json
if ($Meta.source -ne 'partial') { throw "an unreviewed cluster must make the source partial, got $($Meta.source)" }

# 2. score refuses a partial label file.
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --out (Join-Path $Work 'report.json') | Out-Null
if ($LASTEXITCODE -eq 0) { throw 'score must refuse a partial label file' }

# 3. after confirming the remaining clusters the score works and is stable.
python -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('UPDATE persons SET reviewed_at = 1'); c.commit()" $Db
& $Binary eval-set export --db $Db --out $Evalset | Out-Null
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --out (Join-Path $Work 'report1.json') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'score failed' }
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --out (Join-Path $Work 'report2.json') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'second score failed' }
if ((Get-FileHash (Join-Path $Work 'report1.json')).Hash -ne (Get-FileHash (Join-Path $Work 'report2.json')).Hash) {
    throw 'the two reports differ'
}
$Report = Get-Content (Join-Path $Work 'report1.json') -Raw | ConvertFrom-Json
if ($Report.intervention.over_merge_events -lt 1) { throw 'the split must show up as an over-merge event' }

Write-Output 'P0-1 smoke passed'
```

- [ ] **Step 3: 跑冒烟**

```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-tauri
cargo build --release
cd ..
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_p0_smoke.ps1
```

- [ ] **Step 4: 跑 Rust 全量门禁**

```powershell
cd C:\Users\Admin\Desktop\lap-dev\src-tauri; . ..\.tools\pcargo.ps1
$env:RUST_TEST_THREADS = '1'
cargo test --lib -- --test-threads=1
cargo clippy --all-targets --message-format short -- -D warnings
```

Expected: 0 failed；clippy 0 告警。

- [ ] **Step 5: 跑棘轮与前端门禁**

```powershell
cd C:\Users\Admin\Desktop\lap-dev
python scripts\count_unwraps.py --check
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_cast_ratchet.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\.verify\run_frontend_gates.ps1
```

Expected: unwrap ≤ 166；cast 不高于 33/36/53；前端三套 typecheck 0 错误、`test:all` 全绿、`test:locales` 通过。

- [ ] **Step 6: 确认隔离没破**

```powershell
cd C:\Users\Admin\Desktop\lap-dev
& src-tauri\target\release\Lap.exe ep-status
```

Expected: `decided:false`。

- [ ] **Step 7: 写进 `PROJECT_STATUS.md`**

在 §9 追加一段「P0-1 工具链已落地、人工标注待做」，写明：命令清单、门禁脚本位置、**评测集尚未建立**（因此仍无任何准确率数字）。不要写任何未实测的数字。

- [ ] **Step 8: 提交**

```powershell
git add .verify/run_p0_smoke.ps1 .verify/p0_smoke_fixture.py PROJECT_STATUS.md
git commit -m "docs(status): record the P0-1 tooling and the remaining annotation work"
```

---

## Self-Review

**1. Spec coverage**

| 设计文档章节 | 对应任务 |
|---|---|
| §2.1 多选合并 | **A 已落地**（`PersonGrid.vue` 复选框 + `merge_persons_batch`），本计划复用，不重做 |
| §2.1 拖拽合并 | **不做**——A 的产品决定是「用复选框，不用拖拽」（设计文档 §3 非目标） |
| §2.1 确认 | Task 1（`reviewed_at` + `confirm_person` 命令）、Task 3（左栏确认按钮）、Task 4（文案） |
| §3.1 `persons.reviewed_at` | Task 1（迁移 39 + `Person::confirm` + `confirm_person` 命令） |
| §3.2 `cluster_snapshots` | Task 1（迁移 39 + `store_cluster_snapshot` + 聚类后写入） |
| §4.1 干预率 / 误合并 / 漏合并 | Task 5（交叉计算 + `interventions.json`）、Task 6（读进独立的 block） |
| §4.2 F1 类指标 | Task 6（复用 `evaluate_embedding_dataset`） |
| §4.3 不可用脸的处理 | Task 5（未归组/未确认的脸不参与计分但计数上报） |
| §5 评测集文件 | Task 5（全部由工具生成） |
| §6 指标与门禁 | Task 6（两个 block）、Task 7（门禁脚本 + 基线） |
| §7 隔离与安全 | Task 8（debug profile、库是副本、快照失效校验、迁移只做加法） |
| §8 风险与对策 | Task 1（`reviewed_at` 靠重建自动复位）、Task 5（`source` 判定）、Task 7（kappa 量化标签噪声） |
| §9 实现清单 | Task 1–8 的文件清单一一对应 |
| §10 验收标准 | Task 1/2/5/6/7/8 的测试与检查 |
| §11 未决项 | Task 7 手册第 7 条 + Task 8 的文档记录 |

**2. Placeholder scan**：全文无 TBD / 「类似 Task N」/ 「补充错误处理」；每个代码步骤都给出可粘贴的代码。

**3. Type consistency**：
- `t_sqlite::Person::{confirm, reviewed_at, store_cluster_snapshot, latest_cluster_snapshot}` —— Task 1 定义，后续任务按这些名字调用；`merge_batch` / `undo_last_merge_batch` / `has_merge_undo` 是 **A 已落地**的，本计划只复用（Task 2 只在它们上面补 `source_reviewed_at`）。
- `ClusterSnapshot { id, created_at, threshold, embedding_model, face_count, assignment }` —— Task 1 定义，Task 5 读取。
- `EvaluationFace` / `EvaluationReport` —— Task 5 定义，Task 6 消费。
- `ScoreOptions { dataset, labels, meta, threshold }` —— Task 6 定义，`meta` 是**必填**路径（不是 Option）：没有来源证明就没有准确率。
- `lap eval-set` 子命令：`export`（Task 5）、`score`（Task 6）、`agree`（Task 7）；**没有** `sample` / `number` —— 那是 v1 的设计，已删。

**4. 已知取舍**
- 快照只保留最近 5 份：导出必须用**最新**那份；要评估更早的一次聚类得先保留它。
- 批次撤销是 **A 的实现**（`Person::undo_last_merge_batch_with_conn`）：一次多选合并记一个 `batch_id`，撤销按批次回滚；历史遗留的单次合并（`batch_id` 为 NULL）仍然一次撤销一条。本计划只在同一条路径上补 `source_reviewed_at`。
- 干预率的分母是「快照覆盖的脸数」，不是「已确认的脸数」——否则人工少确认几个簇就会让干预率虚高。
- 双标注的 kappa 用成对决策：只改身份编号不算分歧，拆开一对才算。
