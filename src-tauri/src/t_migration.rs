use rusqlite::Connection;

struct Migration {
    version: i32,
    description: &'static str,
    sql: &'static str,
}

fn get_migrations() -> Vec<Migration> {
    vec![
        // v0.1.0 — initial release schema
        Migration {
            version: 1,
            description: "Create deduplication tables",
            sql: "
                CREATE TABLE IF NOT EXISTS file_hashes (
                    file_id INTEGER PRIMARY KEY,
                    hash TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    mtime INTEGER NOT NULL,
                    computed_at INTEGER NOT NULL,
                    FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_file_hashes_hash_size ON file_hashes(hash, file_size);
                CREATE INDEX IF NOT EXISTS idx_file_hashes_mtime ON file_hashes(mtime);

                CREATE TABLE IF NOT EXISTS duplicate_groups (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    hash TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    file_count INTEGER NOT NULL,
                    total_size INTEGER NOT NULL,
                    reviewed INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL
                );
                CREATE UNIQUE INDEX IF NOT EXISTS uidx_duplicate_groups_hash_size ON duplicate_groups(hash, file_size);

                CREATE TABLE IF NOT EXISTS duplicate_group_items (
                    group_id INTEGER NOT NULL,
                    file_id INTEGER NOT NULL,
                    is_keep INTEGER NOT NULL DEFAULT 0,
                    is_selected INTEGER NOT NULL DEFAULT 0,
                    score REAL NOT NULL DEFAULT 0,
                    PRIMARY KEY (group_id, file_id),
                    FOREIGN KEY (group_id) REFERENCES duplicate_groups(id) ON DELETE CASCADE,
                    FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_dup_items_group ON duplicate_group_items(group_id);
                CREATE INDEX IF NOT EXISTS idx_dup_items_file ON duplicate_group_items(file_id);
            ",
        },
        // v0.1.x — RAW / format_label support
        Migration {
            version: 2,
            description: "Add afiles.format_label column",
            sql: "",
        },
        // v0.2.2 — thumbnail cache
        Migration {
            version: 3,
            description: "Add thumbnail cache metadata columns",
            sql: "",
        },
        // v0.2.2 — incremental scan foundation
        Migration {
            version: 4,
            description: "Add last_scan_time for file and album sync",
            sql: "",
        },
        // v0.2.4 — folder exclusion, inode, search exclusion
        Migration {
            version: 5,
            description: "Post v0.2.2 schema updates",
            sql: "",
        },
        // Post v0.2.4 — collections, unique folder names, Live Photo,
        // case-insensitive index, folder scan state
        Migration {
            version: 9,
            description: "Post v0.2.4 schema updates",
            sql: "",
        },
        Migration {
            version: 10,
            description: "Create visual similarity review tables",
            sql: "
                CREATE TABLE IF NOT EXISTS similarity_scans (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    scope_key TEXT NOT NULL UNIQUE,
                    source_version INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    file_count INTEGER NOT NULL DEFAULT 0,
                    group_count INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL,
                    completed_at INTEGER
                );
                CREATE TABLE IF NOT EXISTS similarity_groups (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    scan_id INTEGER NOT NULL,
                    representative_file_id INTEGER NOT NULL,
                    file_count INTEGER NOT NULL,
                    latest_taken_date INTEGER NOT NULL DEFAULT 0,
                    min_score REAL NOT NULL DEFAULT 0,
                    max_score REAL NOT NULL DEFAULT 0,
                    FOREIGN KEY (scan_id) REFERENCES similarity_scans(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_similarity_groups_scan ON similarity_groups(scan_id);
                CREATE TABLE IF NOT EXISTS similarity_group_items (
                    group_id INTEGER NOT NULL,
                    file_id INTEGER NOT NULL,
                    score REAL NOT NULL,
                    is_keep INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (group_id, file_id),
                    FOREIGN KEY (group_id) REFERENCES similarity_groups(id) ON DELETE CASCADE,
                    FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_similarity_items_group ON similarity_group_items(group_id);
                CREATE INDEX IF NOT EXISTS idx_similarity_items_file ON similarity_group_items(file_id);
            ",
        },
        Migration {
            version: 11,
            description: "Add file culling status",
            sql: "",
        },
        Migration {
            version: 12,
            description: "Cache direct subfolder state on folders",
            sql: "",
        },
        Migration {
            version: 13,
            description: "Persist folder filesystem identity",
            sql: "",
        },
        Migration {
            version: 14,
            description: "Store scan totals",
            sql: "",
        },
        Migration {
            version: 15,
            description: "Persist visual similarity keep state",
            sql: "",
        },
        Migration {
            version: 16,
            description: "Add motion photo offset",
            sql: "",
        },
        Migration {
            version: 17,
            description: "Add tag groups and persistent ordering",
            sql: "",
        },
        Migration {
            version: 18,
            description: "Album scan scope and pixel filters",
            sql: "",
        },
        Migration {
            version: 19,
            description: "Cloud-only file state",
            sql: "",
        },
        Migration {
            version: 20,
            description: "Stored image color profile, color space and bit depth",
            sql: "",
        },
        Migration {
            version: 21,
            description: "Replace tag groups with hierarchical tags",
            sql: "",
        },
        Migration {
            version: 22,
            description: "Stored metadata title and headline",
            sql: "",
        },
        Migration {
            version: 23,
            description: "Record tag creation source",
            sql: "",
        },
        Migration {
            version: 24,
            description: "Index search exclusions by album",
            sql: "CREATE INDEX IF NOT EXISTS idx_afolders_excluded_album
                  ON afolders(album_id) WHERE is_excluded_from_search = 1;",
        },
        Migration {
            version: 25,
            description: "Track first library insertion time",
            sql: "",
        },
        Migration {
            version: 26,
            description: "Store per-directory scan counts",
            sql: "",
        },
        Migration {
            version: 27,
            description: "Mark legacy directory statistics for backfill",
            sql: "",
        },
        Migration {
            version: 28,
            description: "Index the list sort keys so deep OFFSET pages stay cheap",
            sql: "",
        },
        Migration {
            version: 29,
            description: "FTS5 trigram index over the searchable text columns",
            sql: "",
        },
        Migration {
            version: 30,
            description: "Only refresh the FTS index when a searchable column changes",
            sql: "",
        },
        Migration {
            version: 31,
            description: "Stored IPTC Core location metadata",
            sql: "",
        },
        Migration {
            version: 32,
            description: "Invalidate colliding legacy thumbnail keys",
            sql: "",
        },
        Migration {
            version: 33,
            description: "Persist resumable album scan checkpoints",
            sql: "CREATE TABLE IF NOT EXISTS album_scan_checkpoints (
                    album_id INTEGER NOT NULL,
                    folder_path TEXT NOT NULL,
                    modified_at INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (album_id, folder_path)
                 );
                 CREATE INDEX IF NOT EXISTS idx_album_scan_checkpoints_album
                    ON album_scan_checkpoints(album_id);",
        },
        Migration {
            version: 34,
            description: "Persist overflow thumbnail backfill jobs",
            sql: "CREATE TABLE IF NOT EXISTS thumb_backfill_queue (
                    library_id TEXT NOT NULL,
                    file_id INTEGER NOT NULL,
                    album_id INTEGER NOT NULL DEFAULT 0,
                    kind INTEGER NOT NULL,
                    thumbnail_size INTEGER NOT NULL DEFAULT 512,
                    raw_mode INTEGER NOT NULL DEFAULT 0,
                    prefer_pair INTEGER NOT NULL DEFAULT 0,
                    auto_bright INTEGER NOT NULL DEFAULT 0,
                    orientation INTEGER NOT NULL DEFAULT 1,
                    invalidate INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL,
                    PRIMARY KEY (library_id, file_id)
                 );
                 CREATE INDEX IF NOT EXISTS idx_thumb_backfill_created
                    ON thumb_backfill_queue(library_id, created_at);",
        },
        Migration {
            version: 35,
            description: "Track person name origin (user, auto, folder)",
            sql: "",
        },
        Migration {
            version: 36,
            description: "Person merge history so the last merge can be undone",
            sql: "CREATE TABLE IF NOT EXISTS person_merge_history (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    source_id INTEGER NOT NULL,
                    source_name TEXT,
                    source_name_source INTEGER NOT NULL DEFAULT 0,
                    target_id INTEGER NOT NULL,
                    face_ids TEXT NOT NULL,
                    merged_at INTEGER NOT NULL
                 );",
        },
        Migration {
            version: 37,
            description: "Tag face embeddings with the embedding model that produced them",
            sql: "ALTER TABLE faces ADD COLUMN embedding_model TEXT NOT NULL DEFAULT 'mbf';
                 CREATE INDEX IF NOT EXISTS idx_faces_embedding_model ON faces(embedding_model);",
        },
        Migration {
            version: 38,
            description: "Group person merges into undoable batches",
            sql: "ALTER TABLE person_merge_history ADD COLUMN batch_id TEXT;",
        },
        Migration {
            version: 39,
            description: "Human review markers and clustering snapshots for the evaluation set",
            sql: "",
        },
        Migration {
            version: 40,
            description: "Snapshot the merge target's review marker so an undo can restore it",
            sql: "ALTER TABLE person_merge_history ADD COLUMN target_reviewed_at INTEGER;",
        },
        Migration {
            version: 41,
            description: "Scene clusters: photo-level semantic groups over CLIP embeddings",
            sql: "",
        },
        Migration {
            version: 42,
            description: "Scene labels: the taxonomy key and score a machine scene was built from",
            sql: "",
        },
        Migration {
            version: 43,
            description: "Scene membership table so one photo can belong to several scenes",
            sql: "",
        },
        Migration {
            version: 44,
            description: "Per-model scene embeddings (enhanced SigLIP tier) in file_embeddings",
            sql: "",
        },
        Migration {
            version: 45,
            description: "Covering index for folder grouping aggregates",
            sql: "",
        },
        Migration {
            version: 46,
            description: "Thumbnail average-color placeholder column",
            sql: "",
        },
        Migration {
            version: 47,
            description: "Covering index for timeline date buckets",
            sql: "",
        },
        Migration {
            version: 48,
            description: "Reset stale scan checkpoints after the unified scan/video fix",
            sql: "",
        },
        Migration {
            version: 49,
            description: "Partial index for deferred-metadata sweep lookups",
            sql: "",
        },
        Migration {
            version: 50,
            description: "Partial index for missing-embedding sweep lookups",
            sql: "",
        },
    ]
}

fn migrate_unique_album_files(conn: &Connection) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Migration 9 (deduplicate album files) failed starting transaction: {e}"))?;

    tx.execute_batch(
        "
        CREATE TEMP TABLE duplicate_afile_map (
            old_id INTEGER PRIMARY KEY,
            new_id INTEGER NOT NULL
        );

        INSERT INTO duplicate_afile_map (old_id, new_id)
        SELECT a.id, duplicates.new_id
        FROM afiles a
        JOIN (
            SELECT folder_id, name, MAX(id) AS new_id
            FROM afiles
            GROUP BY folder_id, name
            HAVING COUNT(*) > 1
        ) duplicates
          ON duplicates.folder_id = a.folder_id
         AND duplicates.name = a.name
        WHERE a.id <> duplicates.new_id;

        UPDATE albums
        SET cover_file_id = (
            SELECT new_id
            FROM duplicate_afile_map
            WHERE old_id = albums.cover_file_id
        )
        WHERE cover_file_id IN (SELECT old_id FROM duplicate_afile_map);

        UPDATE persons
        SET cover_face_id = NULL
        WHERE cover_face_id IN (
            SELECT faces.id
            FROM faces
            JOIN duplicate_afile_map ON duplicate_afile_map.old_id = faces.file_id
        );

        DELETE FROM afiles
        WHERE id IN (SELECT old_id FROM duplicate_afile_map);

        DROP INDEX IF EXISTS idx_afiles_folder_id_name;
        DROP INDEX IF EXISTS uidx_afiles_folder_id_name;
        CREATE UNIQUE INDEX uidx_afiles_folder_id_name
            ON afiles(folder_id, name);

        DROP TABLE duplicate_afile_map;
        ",
    )
    .map_err(|e| format!("Migration 9 (deduplicate album files) failed: {e}"))?;

    tx.commit()
        .map_err(|e| format!("Migration 9 (deduplicate album files) failed committing transaction: {e}"))
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, String> {
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma).map_err(|e| e.to_string())?;
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;

    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let name: String = row.get(1).map_err(|e| e.to_string())?;
        if name.eq_ignore_ascii_case(column) {
            return Ok(true);
        }
    }

    Ok(false)
}


/// Composite (sort_key, id) indexes that make deep `OFFSET` pages cheap.
///
/// Each index is created only when its columns exist: migration fixtures and
/// very old catalogs may lack them, and a missing column must not abort the
/// whole migration chain.
fn migrate_sort_indexes(conn: &Connection) -> Result<(), String> {
    let wanted: [(&str, &str, &[&str]); 8] = [
        ("idx_afiles_sort_added_at", "afiles(added_at, id)", &["added_at"]),
        ("idx_afiles_sort_created_at", "afiles(created_at, id)", &["created_at"]),
        ("idx_afiles_sort_modified_at", "afiles(modified_at, id)", &["modified_at"]),
        ("idx_afiles_sort_taken_date", "afiles(taken_date, id)", &["taken_date"]),
        ("idx_afiles_sort_name", "afiles(name COLLATE NOCASE, id)", &["name"]),
        ("idx_afiles_sort_name_pinyin", "afiles(name_pinyin, id)", &["name_pinyin"]),
        ("idx_afiles_sort_size", "afiles(size, id)", &["size"]),
        ("idx_afiles_sort_file_type", "afiles(file_type, id)", &["file_type"]),
    ];
    for (name, definition, columns) in wanted {
        let mut ready = true;
        for column in columns {
            if !table_has_column(conn, "afiles", column)? {
                ready = false;
                break;
            }
        }
        if ready {
            conn.execute(&format!("CREATE INDEX IF NOT EXISTS {name} ON {definition}"), [])
                .map_err(|e| format!("Migration 28 failed creating {name}: {e}"))?;
        }
    }
    Ok(())
}

/// Columns the quick search looks at, in search-index order.
const SEARCH_INDEX_COLUMNS: [&str; 12] = [
    "name",
    "comments",
    "e_title",
    "e_headline",
    "e_artist",
    "e_copyright",
    "e_software",
    "e_sublocation",
    "e_city",
    "e_state",
    "e_country",
    "e_country_code",
];

fn search_index_values(alias: &str) -> String {
    let columns = SEARCH_INDEX_COLUMNS
        .iter()
        .map(|column| format!("{alias}.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{alias}.id, {columns}")
}

fn has_search_index(conn: &Connection) -> Result<bool, String> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'afiles_fts')",
        [],
        |row| row.get(0),
    )
    .map_err(|e| e.to_string())
}

/// Rows inserted between two progress callbacks during an index rebuild.
const SEARCH_INDEX_REBUILD_CHUNK: i64 = 5_000;

/// (Re)create the trigram index and its triggers over [`SEARCH_INDEX_COLUMNS`].
fn rebuild_search_index(conn: &Connection) -> Result<(), String> {
    rebuild_search_index_with_progress(conn, SEARCH_INDEX_REBUILD_CHUNK, &|_, _| {})
}

/// Rebuild the index in id-range chunks, reporting `(done, total)` after each.
///
/// FTS5's `'rebuild'` command indexes the whole catalog in one statement, so a
/// 400k-row library looks frozen for the entire rebuild. Inserting the same rows
/// by id range keeps the work synchronous (a half-built index would make search
/// silently return nothing) while giving the caller a hook between chunks.
fn rebuild_search_index_with_progress(
    conn: &Connection,
    chunk: i64,
    on_progress: &dyn Fn(i64, i64),
) -> Result<(), String> {
    let columns = SEARCH_INDEX_COLUMNS.join(", ");
    let names = format!("rowid, {columns}");
    let new_values = search_index_values("new");
    let old_values = search_index_values("old");
    conn.execute_batch(&format!(
        "DROP TRIGGER IF EXISTS afiles_fts_ai;
         DROP TRIGGER IF EXISTS afiles_fts_ad;
         DROP TRIGGER IF EXISTS afiles_fts_au;
         DROP TABLE IF EXISTS afiles_fts;
         CREATE VIRTUAL TABLE afiles_fts USING fts5(
             {columns}, content='afiles', content_rowid='id', tokenize='trigram'
         );"
    ))
    .map_err(|e| e.to_string())?;

    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM afiles", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    let mut done: i64 = 0;
    on_progress(done, total);

    let mut last_id: i64 = 0;
    loop {
        let chunk_max: Option<i64> = conn
            .query_row(
                "SELECT MAX(id) FROM (SELECT id FROM afiles WHERE id > ?1 ORDER BY id LIMIT ?2)",
                rusqlite::params![last_id, chunk],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        let Some(chunk_max) = chunk_max else {
            break;
        };
        let selected = search_index_values("afiles");
        conn.execute(
            &format!(
                "INSERT INTO afiles_fts(rowid, {columns})
                 SELECT {selected} FROM afiles WHERE id > ?1 AND id <= ?2"
            ),
            rusqlite::params![last_id, chunk_max],
        )
        .map_err(|e| e.to_string())?;
        done = done.saturating_add(i64::try_from(conn.changes()).unwrap_or(i64::MAX));
        last_id = chunk_max;
        on_progress(done, total);
    }

    conn.execute_batch(&format!(
        "CREATE TRIGGER afiles_fts_ai AFTER INSERT ON afiles BEGIN
             INSERT INTO afiles_fts({names}) VALUES ({new_values});
         END;
         CREATE TRIGGER afiles_fts_ad AFTER DELETE ON afiles BEGIN
             INSERT INTO afiles_fts(afiles_fts, {names}) VALUES ('delete', {old_values});
         END;
         CREATE TRIGGER afiles_fts_au
         AFTER UPDATE OF {columns} ON afiles BEGIN
             INSERT INTO afiles_fts(afiles_fts, {names}) VALUES ('delete', {old_values});
             INSERT INTO afiles_fts({names}) VALUES ({new_values});
         END;"
    ))
    .map_err(|e| e.to_string())?;
    crate::t_sqlite::invalidate_search_index_cache();
    Ok(())
}

/// FTS5 trigram index over the columns the quick search looks at.
///
/// The search used to OR `LIKE '%term%'` predicates, which cannot use an index,
/// so every keystroke scanned the whole catalog. A trigram FTS5 table answers
/// substring queries from an index instead. It uses external content, so the
/// text stays in `afiles` and only trigrams are stored in the index.
fn migrate_search_index(conn: &Connection) -> Result<(), String> {
    for column in SEARCH_INDEX_COLUMNS {
        if !table_has_column(conn, "afiles", column)? {
            return Ok(());
        }
    }
    rebuild_search_index(conn)
        .map_err(|e| format!("Migration 29 failed building the search index: {e}"))
}

/// Replace the FTS update trigger with one scoped to the searchable columns.
///
/// The original trigger fired on every `UPDATE afiles`, so a scan touching
/// `last_scan_time` (or a thumbnail flag) re-indexed the row's text for nothing.
fn scope_fts_update_trigger(conn: &Connection) -> Result<(), String> {
    if !has_search_index(conn)? {
        return Ok(());
    }
    let columns = SEARCH_INDEX_COLUMNS.join(", ");
    let names = format!("rowid, {columns}");
    let new_values = search_index_values("new");
    let old_values = search_index_values("old");
    conn.execute_batch(&format!(
        "DROP TRIGGER IF EXISTS afiles_fts_au;
         CREATE TRIGGER afiles_fts_au
         AFTER UPDATE OF {columns} ON afiles BEGIN
             INSERT INTO afiles_fts(afiles_fts, {names}) VALUES ('delete', {old_values});
             INSERT INTO afiles_fts({names}) VALUES ({new_values});
         END;"
    ))
    .map_err(|e| format!("Migration 30 failed: {e}"))?;
    Ok(())
}

pub fn check_and_migrate(conn: &Connection) -> Result<(), String> {
    let current_version: i32 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;

    println!("Current DB version: {current_version}");

    let migrations = get_migrations();
    let mut new_version = current_version;

    for migration in &migrations {
        if migration.version > current_version {
            println!(
                "Applying migration {}: {}",
                migration.version, migration.description
            );

            // Execute the migration logic
            if migration.version == 2 {
                if !table_has_column(conn, "afiles", "format_label")? {
                    conn.execute("ALTER TABLE afiles ADD COLUMN format_label TEXT", [])
                        .map_err(|e| format!("Migration {} failed: {}", migration.version, e))?;
                }
            } else if migration.version == 3 {
                if !table_has_column(conn, "athumbs", "thumb_key")? {
                    conn.execute("ALTER TABLE athumbs ADD COLUMN thumb_key TEXT", [])
                        .map_err(|e| format!("Migration {} failed: {}", migration.version, e))?;
                }
                if !table_has_column(conn, "athumbs", "thumb_mtime")? {
                    conn.execute("ALTER TABLE athumbs ADD COLUMN thumb_mtime INTEGER", [])
                        .map_err(|e| format!("Migration {} failed: {}", migration.version, e))?;
                }
                if !table_has_column(conn, "athumbs", "thumb_size")? {
                    conn.execute("ALTER TABLE athumbs ADD COLUMN thumb_size INTEGER", [])
                        .map_err(|e| format!("Migration {} failed: {}", migration.version, e))?;
                }
                if !table_has_column(conn, "athumbs", "updated_at")? {
                    conn.execute("ALTER TABLE athumbs ADD COLUMN updated_at INTEGER", [])
                        .map_err(|e| format!("Migration {} failed: {}", migration.version, e))?;
                }
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_athumbs_thumb_key ON athumbs(thumb_key)",
                    [],
                )
                .map_err(|e| format!("Migration {} failed: {}", migration.version, e))?;
            } else if migration.version == 4 {
                if !table_has_column(conn, "afiles", "last_scan_time")? {
                    conn.execute(
                        "ALTER TABLE afiles ADD COLUMN last_scan_time INTEGER DEFAULT 0",
                        [],
                    )
                    .map_err(|e| {
                        format!(
                            "Migration {} failed adding last_scan_time: {}",
                            migration.version, e
                        )
                    })?;
                }
                if !table_has_column(conn, "albums", "last_scan_time")? {
                    conn.execute(
                        "ALTER TABLE albums ADD COLUMN last_scan_time INTEGER DEFAULT 0",
                        [],
                    )
                    .map_err(|e| {
                        format!(
                            "Migration {} failed adding last_scan_time: {}",
                            migration.version, e
                        )
                    })?;
                }
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_afiles_last_scan_time ON afiles(last_scan_time)",
                    [],
                )
                .map_err(|e| format!("Migration {} failed adding last_scan_time index: {}", migration.version, e))?;
            } else if migration.version == 5 {
                if !table_has_column(conn, "afolders", "is_excluded_from_search")? {
                    conn.execute(
                        "ALTER TABLE afolders ADD COLUMN is_excluded_from_search INTEGER DEFAULT 0",
                        [],
                    )
                    .map_err(|e| {
                        format!(
                            "Migration {} failed adding is_excluded_from_search: {}",
                            migration.version, e
                        )
                    })?;
                }
                if !table_has_column(conn, "afiles", "inode")? {
                    conn.execute("ALTER TABLE afiles ADD COLUMN inode INTEGER", [])
                        .map_err(|e| {
                            format!("Migration {} failed adding inode: {}", migration.version, e)
                        })?;
                }
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_afolders_is_excluded_from_search ON afolders(is_excluded_from_search)",
                    [],
                )
                .map_err(|e| {
                    format!(
                        "Migration {} failed adding is_excluded_from_search index: {}",
                        migration.version, e
                    )
                })?;
            } else if migration.version == 9 {
                // --- collections ---
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS acollections (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        name TEXT NOT NULL,
                        sort_order INTEGER NOT NULL DEFAULT 0,
                        created_at INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS idx_acollections_sort ON acollections(sort_order, id);

                    CREATE TABLE IF NOT EXISTS acollections_files (
                        collection_id INTEGER NOT NULL,
                        file_id INTEGER NOT NULL,
                        added_at INTEGER NOT NULL,
                        PRIMARY KEY (collection_id, file_id),
                        FOREIGN KEY (collection_id) REFERENCES acollections(id) ON DELETE CASCADE,
                        FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE
                    );
                    CREATE INDEX IF NOT EXISTS idx_acollections_files_file ON acollections_files(file_id);
                    CREATE INDEX IF NOT EXISTS idx_acollections_files_collection_added
                        ON acollections_files(collection_id, added_at DESC, file_id);",
                )
                .map_err(|e| format!("Migration 9 failed creating collections: {e}"))?;

                // --- deduplicate album files ---
                migrate_unique_album_files(conn)?;

                // --- Live Photo pairing columns ---
                if !table_has_column(conn, "afiles", "content_identifier")? {
                    conn.execute("ALTER TABLE afiles ADD COLUMN content_identifier TEXT", [])
                        .map_err(|e| format!("Migration 9 failed adding content_identifier: {e}"))?;
                }
                if !table_has_column(conn, "afiles", "media_subtype")? {
                    conn.execute("ALTER TABLE afiles ADD COLUMN media_subtype TEXT", [])
                        .map_err(|e| format!("Migration 9 failed adding media_subtype: {e}"))?;
                }
                if !table_has_column(conn, "afiles", "live_photo_video_id")? {
                    conn.execute("ALTER TABLE afiles ADD COLUMN live_photo_video_id INTEGER", [])
                        .map_err(|e| format!("Migration 9 failed adding live_photo_video_id: {e}"))?;
                }
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_afiles_content_identifier ON afiles(content_identifier)",
                    [],
                ).map_err(|e| format!("Migration 9 failed adding content_identifier index: {e}"))?;
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_afiles_live_photo_video_id ON afiles(live_photo_video_id)",
                    [],
                ).map_err(|e| format!("Migration 9 failed adding live_photo_video_id index: {e}"))?;

                // --- case-insensitive filename index ---
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_afiles_folder_name_nocase
                     ON afiles(folder_id, name COLLATE NOCASE)",
                    [],
                ).map_err(|e| format!("Migration 9 failed adding case-insensitive index: {e}"))?;

                // --- per-folder scan state ---
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS folder_scan_state (
                        folder_id INTEGER NOT NULL,
                        scanner TEXT NOT NULL,
                        version INTEGER NOT NULL DEFAULT 0,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (folder_id, scanner),
                        FOREIGN KEY (folder_id) REFERENCES afolders(id) ON DELETE CASCADE
                    );
                    CREATE INDEX IF NOT EXISTS idx_folder_scan_state_scanner_version
                        ON folder_scan_state(scanner, version);",
                ).map_err(|e| format!("Migration 9 failed creating folder scan state: {e}"))?;
            } else if migration.version == 11 {
                if !table_has_column(conn, "afiles", "culling_flag")? {
                    conn.execute(
                        "ALTER TABLE afiles ADD COLUMN culling_flag INTEGER NOT NULL DEFAULT 0",
                        [],
                    )
                    .map_err(|e| format!("Migration 11 failed adding culling_flag: {e}"))?;
                }
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_afiles_culling_flag ON afiles(culling_flag)",
                    [],
                )
                .map_err(|e| format!("Migration 11 failed adding culling_flag index: {e}"))?;
            } else if migration.version == 12 {
                if !table_has_column(conn, "afolders", "has_subfolders")? {
                    conn.execute("ALTER TABLE afolders ADD COLUMN has_subfolders INTEGER", [])
                        .map_err(|e| format!("Migration 12 failed adding has_subfolders: {e}"))?;
                }
            } else if migration.version == 13 {
                if !table_has_column(conn, "afolders", "inode")? {
                    conn.execute("ALTER TABLE afolders ADD COLUMN inode INTEGER", [])
                        .map_err(|e| format!("Migration 13 failed adding inode: {e}"))?;
                }
                conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_afolders_album_inode ON afolders(album_id, inode)",
                    [],
                )
                .map_err(|e| format!("Migration 13 failed creating inode index: {e}"))?;
            } else if migration.version == 14 {
                for column in ["skipped_count", "skipped_size", "failed_count", "failed_size", "merged_count", "merged_size"] {
                    if !table_has_column(conn, "albums", column)? {
                        conn.execute(
                            &format!("ALTER TABLE albums ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"),
                            [],
                        )
                        .map_err(|e| format!("Migration 14 failed adding {column}: {e}"))?;
                    }
                }
            } else if migration.version == 15 {
                if !table_has_column(conn, "similarity_group_items", "is_keep")? {
                    conn.execute(
                        "ALTER TABLE similarity_group_items ADD COLUMN is_keep INTEGER NOT NULL DEFAULT 0",
                        [],
                    )
                    .map_err(|e| format!("Migration 15 failed adding is_keep: {e}"))?;
                    conn.execute_batch(
                        "UPDATE similarity_group_items
                         SET is_keep = 1
                         WHERE EXISTS (
                             SELECT 1
                             FROM similarity_groups g
                             WHERE g.id = similarity_group_items.group_id
                               AND g.representative_file_id = similarity_group_items.file_id
                         );",
                    )
                    .map_err(|e| format!("Migration 15 failed initializing keep state: {e}"))?;
                }
            } else if migration.version == 16 {
                if !table_has_column(conn, "afiles", "motion_photo_offset")? {
                    conn.execute("ALTER TABLE afiles ADD COLUMN motion_photo_offset INTEGER", [])
                        .map_err(|e| {
                            format!("Migration 16 failed adding motion_photo_offset: {e}")
                        })?;
                }
            } else if migration.version == 17 {
                migrate_tag_groups(conn)?;
            } else if migration.version == 18 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                for (column, definition) in [
                    ("file_types", "INTEGER NOT NULL DEFAULT 7"),
                    ("small_image_filter", "INTEGER NOT NULL DEFAULT 0"),
                    ("excluded_folders", "TEXT NOT NULL DEFAULT '[]'"),
                ] {
                    if !table_has_column(&tx, "albums", column)? {
                        tx.execute(&format!("ALTER TABLE albums ADD COLUMN {column} {definition}"), [])
                            .map_err(|e| e.to_string())?;
                    }
                }
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 19 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                for column in ["cloud_only", "metadata_pending"] {
                    if !table_has_column(&tx, "afiles", column)? {
                        tx.execute(&format!("ALTER TABLE afiles ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"), [])
                            .map_err(|e| e.to_string())?;
                    }
                }
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 20 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                for (column, definition) in [("icc_profile", "TEXT"), ("color_space", "TEXT"), ("bit_depth", "INTEGER")] {
                    if !table_has_column(&tx, "afiles", column)? {
                        tx.execute(&format!("ALTER TABLE afiles ADD COLUMN {column} {definition}"), [])
                            .map_err(|e| format!("Migration {} failed adding {column}: {e}", migration.version))?;
                    }
                }
                // Schedule one content read; empty color fields are valid after extraction.
                tx.execute("UPDATE afiles SET metadata_pending=1 WHERE file_type IN (1,3)", [])
                    .map_err(|e| format!("Migration 20 failed marking metadata pending: {e}"))?;
                // Schema, pending markers and version advance together.
                tx.pragma_update(None, "user_version", migration.version).map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 22 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                for column in ["e_title", "e_headline"] {
                    if !table_has_column(&tx, "afiles", column)? {
                        tx.execute(&format!("ALTER TABLE afiles ADD COLUMN {column} TEXT"), []).map_err(|e| e.to_string())?;
                    }
                }
                tx.pragma_update(None, "user_version", migration.version).map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 23 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                if !table_has_column(&tx, "atags", "source")? {
                    tx.execute("ALTER TABLE atags ADD COLUMN source TEXT", [])
                        .map_err(|e| format!("Migration 23 failed: {e}"))?;
                }
                tx.pragma_update(None, "user_version", migration.version).map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 25 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                if !table_has_column(&tx, "afiles", "added_at")? {
                    tx.execute(
                        "ALTER TABLE afiles ADD COLUMN added_at INTEGER NOT NULL DEFAULT 0",
                        [],
                    )
                    .map_err(|e| e.to_string())?;
                }
                // Existing insertion dates are unknown; only new rows receive a timestamp.
                tx.execute_batch("CREATE INDEX IF NOT EXISTS idx_afiles_added_at ON afiles(added_at);
                    CREATE TRIGGER IF NOT EXISTS afiles_set_added_at AFTER INSERT ON afiles
                    WHEN NEW.added_at = 0
                    BEGIN
                        UPDATE afiles SET added_at = CAST(strftime('%s','now') AS INTEGER) WHERE id = NEW.id;
                    END;")
                    .map_err(|e| e.to_string())?;
                tx.pragma_update(None, "user_version", migration.version)
                    .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 26 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                for column in ["skipped_count", "skipped_size", "failed_count", "failed_size"] {
                    if !table_has_column(&tx, "folder_scan_state", column)? {
                        tx.execute(&format!("ALTER TABLE folder_scan_state ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"), [])
                            .map_err(|e| e.to_string())?;
                    }
                }
                tx.pragma_update(None, "user_version", migration.version).map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 27 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                if table_has_column(&tx, "albums", "last_scan_time")? {
                    tx.execute(
                        "INSERT OR IGNORE INTO folder_scan_state (folder_id,scanner,version,updated_at)
                         SELECT f.id,?1,?2,0 FROM afolders f JOIN albums a ON a.id=f.album_id
                         WHERE COALESCE(a.last_scan_time,0)>0",
                        rusqlite::params![crate::t_sqlite::FolderScanState::DIRECTORY_CONTENTS,
                            crate::t_sqlite::FolderScanState::LEGACY_DIRECTORY_COUNTS],
                    ).map_err(|e| e.to_string())?;
                }
                tx.pragma_update(None, "user_version", migration.version).map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 28 {
                migrate_sort_indexes(conn)?;
            } else if migration.version == 29 {
                migrate_search_index(conn)?;
            } else if migration.version == 30 {
                scope_fts_update_trigger(conn)?;
            } else if migration.version == 31 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                let mut added_location_column = false;
                for column in ["e_sublocation", "e_city", "e_state", "e_country", "e_country_code"] {
                    if !table_has_column(&tx, "afiles", column)? {
                        tx.execute(&format!("ALTER TABLE afiles ADD COLUMN {column} TEXT"), []).map_err(|e| e.to_string())?;
                        added_location_column = true;
                    }
                }
                if added_location_column && table_has_column(&tx, "afiles", "metadata_pending")? {
                    tx.execute("UPDATE afiles SET metadata_pending=1 WHERE metadata_pending=0", []).map_err(|e| e.to_string())?;
                }
                // The search index was built before these columns existed, so it
                // has to be widened to cover them.
                if added_location_column && has_search_index(&tx)? {
                    let on_progress = |done: i64, total: i64| {
                        crate::t_log::lap_info!("search index rebuild {done}/{total} rows");
                    };
                    rebuild_search_index_with_progress(
                        &tx,
                        SEARCH_INDEX_REBUILD_CHUNK,
                        &on_progress,
                    )?;
                }
                tx.pragma_update(None, "user_version", migration.version).map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 32 {
                // Legacy v2 keys hashed (size, mtime seconds, tier, orientation)
                // without the file id, so two different photos could share one
                // key and one file could display the other's thumbnail. v3 keys
                // are always unique; rows sharing a key are ambiguous, so drop
                // them and let the next scan/read regenerate them.
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                let has_athumbs: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='athumbs')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if has_athumbs && table_has_column(&tx, "athumbs", "thumb_key")? {
                    tx.execute(
                        "DELETE FROM athumbs
                         WHERE thumb_key IS NOT NULL
                           AND thumb_key IN (
                               SELECT thumb_key FROM athumbs
                               WHERE thumb_key IS NOT NULL
                               GROUP BY thumb_key
                               HAVING COUNT(*) > 1
                           )",
                        [],
                    )
                    .map_err(|e| format!("Migration 32 failed: {e}"))?;
                }
                tx.pragma_update(None, "user_version", migration.version)
                    .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 35 {
                let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                let persons_exists: i64 = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='persons')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if persons_exists != 0 && !table_has_column(&tx, "persons", "name_source")? {
                    tx.execute(
                        "ALTER TABLE persons ADD COLUMN name_source INTEGER NOT NULL DEFAULT 0",
                        [],
                    )
                    .map_err(|e| format!("Migration 35 failed adding name_source: {e}"))?;
                }
                tx.pragma_update(None, "user_version", migration.version)
                    .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            } else if migration.version == 21 {
                migrate_tag_tree(conn)?;
            } else if migration.version == 37 {
                if table_has_column(conn, "faces", "id")?
                    && !table_has_column(conn, "faces", "embedding_model")?
                {
                    conn.execute(
                        "ALTER TABLE faces ADD COLUMN embedding_model TEXT NOT NULL DEFAULT 'mbf'",
                        [],
                    )
                    .map_err(|e| format!("Migration 37 failed adding embedding_model: {e}"))?;
                    conn.execute(
                        "CREATE INDEX IF NOT EXISTS idx_faces_embedding_model ON faces(embedding_model)",
                        [],
                    )
                    .map_err(|e| format!("Migration 37 failed adding embedding_model index: {e}"))?;
                }
            } else if migration.version == 38 {
                let history_exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='person_merge_history')",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .map_err(|e| e.to_string())?
                    != 0;
                if history_exists && !table_has_column(conn, "person_merge_history", "batch_id")? {
                    conn.execute(
                        "ALTER TABLE person_merge_history ADD COLUMN batch_id TEXT",
                        [],
                    )
                    .map_err(|e| format!("Migration 38 failed adding batch_id: {e}"))?;
                }
            } else if migration.version == 40 {
                let history_exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='person_merge_history')",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .map_err(|e| e.to_string())?
                    != 0;
                if history_exists
                    && !table_has_column(conn, "person_merge_history", "target_reviewed_at")?
                {
                    conn.execute(
                        "ALTER TABLE person_merge_history ADD COLUMN target_reviewed_at INTEGER",
                        [],
                    )
                    .map_err(|e| format!("Migration 40 failed adding target_reviewed_at: {e}"))?;
                }
            } else if migration.version == 39 {
                // The review marker is additive: a NULL reviewed_at means the
                // person is still a machine proposal. Migration 38 (owned by A)
                // added batch_id; do not create a second migration 38.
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
                // The merge history remembers whether a merged source had
                // been confirmed, so undo restores the marker instead of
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
            } else if migration.version == 41 {
                // Restartable: every statement tolerates a re-run (the
                // restartable tests replay migrations after resetting the
                // user_version marker). The column must exist before the
                // index that references it, so the ALTER runs first.
                if !table_has_column(conn, "afiles", "scene_id")? {
                    conn.execute("ALTER TABLE afiles ADD COLUMN scene_id INTEGER", [])
                        .map_err(|e| format!("Migration 41 failed adding scene_id: {e}"))?;
                }
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS scenes (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        name TEXT,
                        name_source INTEGER NOT NULL DEFAULT 1,
                        reviewed_at INTEGER,
                        cover_file_id INTEGER,
                        created_at INTEGER NOT NULL DEFAULT 0
                     );
                     CREATE INDEX IF NOT EXISTS idx_afiles_scene_id ON afiles(scene_id);
                     CREATE INDEX IF NOT EXISTS idx_scenes_reviewed ON scenes(reviewed_at);",
                )
                .map_err(|e| format!("Migration 41 failed: {e}"))?;
            } else if migration.version == 42 {
                // Restartable: the full row read in `scenes` is only built
                // after both columns exist, so each ALTER is guarded.
                if !table_has_column(conn, "scenes", "label_key")? {
                    conn.execute("ALTER TABLE scenes ADD COLUMN label_key TEXT", [])
                        .map_err(|e| format!("Migration 42 failed adding label_key: {e}"))?;
                }
                if !table_has_column(conn, "scenes", "label_score")? {
                    conn.execute("ALTER TABLE scenes ADD COLUMN label_score REAL", [])
                        .map_err(|e| format!("Migration 42 failed adding label_score: {e}"))?;
                }
            } else if migration.version == 44 {
                // Restartable: CREATE TABLE IF NOT EXISTS. Enhanced-tier
                // embeddings live apart from the bundled CLIP vectors in
                // afiles.embeds, keyed by model so tiers never overwrite
                // each other.
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS file_embeddings (
                        model TEXT NOT NULL,
                        file_id INTEGER NOT NULL,
                        embeds BLOB NOT NULL,
                        PRIMARY KEY (model, file_id)
                     );
                     CREATE INDEX IF NOT EXISTS idx_file_embeddings_file ON file_embeddings(file_id);",
                )
                .map_err(|e| format!("Migration 44 failed: {e}"))?;
            } else if migration.version == 46 {
                // Restartable: guarded by table/column presence so the
                // minimal migration fixtures (which build schemas piecemeal)
                // skip it like every other additive athumbs change.
                if !table_has_column(conn, "athumbs", "avg_color")?
                    && table_has_column(conn, "athumbs", "file_id")?
                {
                    conn.execute("ALTER TABLE athumbs ADD COLUMN avg_color INTEGER", [])
                        .map_err(|e| format!("Migration 46 failed: {e}"))?;
                }
            } else if migration.version == 47 {
                // Restartable: guarded by column presence for minimal fixtures.
                let mut ready = true;
                for column in ["taken_date", "created_at", "modified_at", "folder_id", "file_type"] {
                    if !table_has_column(conn, "afiles", column)? {
                        ready = false;
                        break;
                    }
                }
                if ready {
                    conn.execute(
                        "CREATE INDEX IF NOT EXISTS idx_afiles_timeline_cover
                         ON afiles(taken_date, created_at, modified_at, folder_id, file_type, id)",
                        [],
                    )
                    .map_err(|e| format!("Migration 47 failed: {e}"))?;
                }
            } else if migration.version == 49 {
                // Restartable: guarded by column presence for minimal fixtures.
                // The XMP sweep queries `metadata_pending = 1 AND id > ?` every
                // idle tick; without this partial index a clean library pays a
                // rowid scan to the end of `afiles` per worker per tick.
                if table_has_column(conn, "afiles", "metadata_pending")? {
                    conn.execute(
                        "CREATE INDEX IF NOT EXISTS idx_afiles_metadata_pending
                         ON afiles(id) WHERE metadata_pending != 0",
                        [],
                    )
                    .map_err(|e| format!("Migration 49 failed: {e}"))?;
                }
            } else if migration.version == 50 {
                // Restartable: guarded by column presence for minimal fixtures.
                // The embed sweep queries `embeds IS NULL AND id > ?` every
                // idle tick; without this partial index a fully-embedded
                // library pays a rowid scan for nothing.
                if table_has_column(conn, "afiles", "embeds")? {
                    conn.execute(
                        "CREATE INDEX IF NOT EXISTS idx_afiles_embeds_missing
                         ON afiles(id) WHERE embeds IS NULL",
                        [],
                    )
                    .map_err(|e| format!("Migration 50 failed: {e}"))?;
                }
            } else if migration.version == 48 {
                // The previous scan pipeline dropped every video with
                // "No runtime handle" while still persisting its directory as
                // completed. Clear stale directory checkpoints once on upgrade
                // so the next scan re-enumerates those folders and imports the
                // missed videos (and any other files skipped for the same
                // reason); the incremental snapshot path keeps this cheap.
                let checkpoints_exist: i64 = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='album_scan_checkpoints')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| format!("Migration 48 failed probing checkpoints: {e}"))?;
                if checkpoints_exist != 0 {
                    conn.execute("DELETE FROM album_scan_checkpoints", [])
                        .map_err(|e| format!("Migration 48 failed clearing scan checkpoints: {e}"))?;
                }
            } else if migration.version == 45 {
                // Restartable: guarded by column presence for minimal fixtures.
                let mut ready = true;
                for column in ["folder_id", "file_type", "size", "live_photo_video_id"] {
                    if !table_has_column(conn, "afiles", column)? {
                        ready = false;
                        break;
                    }
                }
                if ready {
                    conn.execute(
                        "CREATE INDEX IF NOT EXISTS idx_afiles_folder_agg
                         ON afiles(folder_id, file_type, size, live_photo_video_id)",
                        [],
                    )
                    .map_err(|e| format!("Migration 45 failed: {e}"))?;
                }
            } else if migration.version == 43 {
                // Restartable: CREATE IF NOT EXISTS + INSERT OR IGNORE. The
                // existing single-scene assignments become the first
                // membership rows, so upgraded libraries keep their scenes
                // (reviewed ones included) until the next re-cluster.
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS scene_members (
                        scene_id INTEGER NOT NULL,
                        file_id INTEGER NOT NULL,
                        PRIMARY KEY (scene_id, file_id)
                     );
                     CREATE INDEX IF NOT EXISTS idx_scene_members_file ON scene_members(file_id);
                     INSERT OR IGNORE INTO scene_members (scene_id, file_id)
                        SELECT scene_id, id FROM afiles
                        WHERE scene_id IS NOT NULL
                          AND scene_id IN (SELECT id FROM scenes);",
                )
                .map_err(|e| format!("Migration 43 failed: {e}"))?;
            } else if !migration.sql.trim().is_empty() {
                conn.execute_batch(migration.sql)
                    .map_err(|e| format!("Migration {} failed: {}", migration.version, e))?;
            }

            new_version = migration.version;
        }
    }

    if new_version > current_version {
        let update_version_sql = format!("PRAGMA user_version = {new_version};");
        conn.execute_batch(&update_version_sql)
            .map_err(|e| format!("Failed to update user_version: {e}"))?;

        println!("Database successfully migrated to version {new_version}");
    } else {
        println!("Database is up to date.");
    }

    Ok(())
}

// Idempotent and atomic, including when a previous migration run was interrupted.
pub(crate) fn migrate_tag_groups(conn: &Connection) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS atag_groups (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL COLLATE NOCASE UNIQUE,
        sort_order INTEGER NOT NULL DEFAULT 0,
        is_default INTEGER NOT NULL DEFAULT 0 CHECK(is_default IN (0, 1))
    );
    CREATE UNIQUE INDEX IF NOT EXISTS idx_atag_groups_default
        ON atag_groups(is_default) WHERE is_default = 1;
    INSERT INTO atag_groups(name, is_default)
        SELECT 'Default', 1 WHERE NOT EXISTS (SELECT 1 FROM atag_groups WHERE is_default = 1);")
        .map_err(|e| e.to_string())?;
    if !table_has_column(&tx, "atags", "group_id")? {
        tx.execute_batch("ALTER TABLE atags ADD COLUMN group_id INTEGER REFERENCES atag_groups(id);")
            .map_err(|e| e.to_string())?;
    }
    tx.execute_batch("UPDATE atags SET group_id = (SELECT id FROM atag_groups WHERE is_default = 1)
        WHERE group_id IS NULL;
        CREATE INDEX IF NOT EXISTS idx_atags_group_id ON atags(group_id);
        CREATE TRIGGER IF NOT EXISTS protect_default_tag_group_delete BEFORE DELETE ON atag_groups
        WHEN OLD.is_default = 1 BEGIN SELECT RAISE(ABORT, 'Cannot delete Default'); END;
        CREATE TRIGGER IF NOT EXISTS protect_default_tag_group_update BEFORE UPDATE ON atag_groups
        WHEN NEW.is_default != OLD.is_default OR (OLD.is_default = 1 AND NEW.name != OLD.name)
        BEGIN SELECT RAISE(ABORT, 'Cannot rename or replace Default'); END;
        CREATE TRIGGER IF NOT EXISTS assign_default_tag_group AFTER INSERT ON atags
        WHEN NEW.group_id IS NULL BEGIN UPDATE atags
        SET group_id = (SELECT id FROM atag_groups WHERE is_default = 1) WHERE id = NEW.id; END;
        CREATE TRIGGER IF NOT EXISTS require_tag_group BEFORE UPDATE OF group_id ON atags
        WHEN NEW.group_id IS NULL BEGIN SELECT RAISE(ABORT, 'Tag group is required'); END;")
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

#[cfg(test)]
mod added_at_migration_tests {
    use super::*;

    #[test]
    fn recently_added_migration_preserves_unknown_history_and_stamps_only_new_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE folder_scan_state(folder_id INTEGER,scanner TEXT,version INTEGER,updated_at INTEGER);
            CREATE TABLE afiles(id INTEGER PRIMARY KEY, last_scan_time INTEGER);
            INSERT INTO afiles VALUES(1,100); PRAGMA user_version=24;",
        )
        .unwrap();
        check_and_migrate(&conn).unwrap();
        let stamp = |id| {
            conn.query_row("SELECT added_at FROM afiles WHERE id=?", [id], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!(stamp(1), 0);
        conn.execute("INSERT INTO afiles(id,last_scan_time) VALUES(2,0)", [])
            .unwrap();
        let added = stamp(2);
        assert!(added > 0);
        conn.execute("UPDATE afiles SET last_scan_time=999 WHERE id=2", [])
            .unwrap();
        assert_eq!(stamp(2), added);
        conn.execute("INSERT INTO afiles(id,added_at) VALUES(3,123)", [])
            .unwrap();
        assert_eq!(stamp(3), 123);
        check_and_migrate(&conn).unwrap();
        assert_eq!(stamp(1), 0);
        assert_eq!(stamp(2), added);
    }
}

#[cfg(test)]
mod album_filter_migration_tests {
    use super::*;

    /// Folders hidden from search: an excluded folder hides itself and its
    /// subfolders, only within its own album.
    const VISIBLE_FOLDERS: &str = "SELECT b.id FROM afolders b WHERE NOT EXISTS (
        SELECT 1 FROM afolders xf
        WHERE xf.is_excluded_from_search = 1 AND xf.album_id = b.album_id
          AND (xf.path = b.path OR instr(b.path, xf.path || '/') = 1)
    ) ORDER BY b.id";

    fn exclusion_fixture(rows: &str) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE folder_scan_state(folder_id INTEGER,scanner TEXT,version INTEGER,updated_at INTEGER);
             CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, inode INTEGER,
                                   path TEXT, is_excluded_from_search INTEGER);
             CREATE INDEX idx_afolders_album_inode ON afolders(album_id, inode);
             CREATE INDEX idx_afolders_is_excluded_from_search ON afolders(is_excluded_from_search);
             {rows}
             CREATE TABLE afiles(id INTEGER PRIMARY KEY);
             PRAGMA user_version=23;"
        ))
        .unwrap();
        conn
    }

    fn visible(conn: &Connection) -> Vec<i64> {
        conn.prepare(VISIBLE_FOLDERS).unwrap()
            .query_map([], |row| row.get::<_, i64>(0)).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap()
    }

    fn has_exclusion_index(conn: &Connection) -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_afolders_excluded_album'",
            [], |row| row.get::<_, i64>(0)).unwrap() == 1
    }

    #[test]
    fn upgrading_from_version_23_creates_the_exclusion_index() {
        let conn = exclusion_fixture("");
        assert!(!has_exclusion_index(&conn));
        check_and_migrate(&conn).unwrap();
        assert!(has_exclusion_index(&conn));
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 50);
        // Running again changes nothing.
        check_and_migrate(&conn).unwrap();
        assert!(has_exclusion_index(&conn));
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 50);
    }

    #[test]
    fn migration_47_creates_timeline_covering_index() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afiles(id INTEGER PRIMARY KEY, folder_id INTEGER, file_type INTEGER,
                taken_date INTEGER, created_at INTEGER, modified_at INTEGER);
             PRAGMA user_version=46;",
        )
        .unwrap();
        check_and_migrate(&conn).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_afiles_timeline_cover'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 50);
    }

    #[test]
    fn exclusion_index_restricts_the_search_to_excluded_folders_in_the_same_album() {
        // Album 1 excludes /photos/skip (and so its child); a neighbour with a
        // similar name and the same path in album 2 stay visible.
        let conn = exclusion_fixture(
            "INSERT INTO afolders VALUES
                 (1, 1, 1, '/photos/skip', 1), (2, 1, 2, '/photos/skip/child', 0),
                 (3, 1, 3, '/photos/skip-neighbor', 0), (4, 2, 4, '/photos/skip/child', 0);",
        );
        assert_eq!(visible(&conn), [3, 4]);
        check_and_migrate(&conn).unwrap();
        assert_eq!(visible(&conn), [3, 4]);
        let plan = format!("EXPLAIN QUERY PLAN {VISIBLE_FOLDERS}");
        let details = conn.prepare(&plan).unwrap().query_map([], |row| row.get::<_, String>(3))
            .unwrap().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(details.iter().any(|line| line.contains("idx_afolders_excluded_album")
            && line.contains("album_id=?")), "{details:?}");
    }

    #[test]
    fn with_no_excluded_folders_every_folder_stays_visible() {
        let conn = exclusion_fixture(
            "INSERT INTO afolders VALUES
                 (1, 1, 1, '/photos/a', 0), (2, 1, 2, '/photos/a/b', 0), (3, 2, 3, '/other', 0);",
        );
        check_and_migrate(&conn).unwrap();
        assert_eq!(visible(&conn), [1, 2, 3]);
    }

    #[test]
    fn image_properties_schedule_one_backfill_without_clearing_other_pending_work() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE folder_scan_state(folder_id INTEGER,scanner TEXT,version INTEGER,updated_at INTEGER);").unwrap();
        conn.execute_batch("CREATE TABLE atags(id INTEGER PRIMARY KEY,name TEXT NOT NULL UNIQUE);").unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER PRIMARY KEY, file_type INTEGER, metadata_pending INTEGER NOT NULL DEFAULT 0);
            INSERT INTO afiles VALUES(1,1,0),(2,3,0),(3,2,0),(4,2,1);
            CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER); 
            PRAGMA user_version=19;").unwrap();
        simulate_existing_iptc_columns(&conn);
        check_and_migrate(&conn).unwrap();
        let pending: Vec<i64> = conn.prepare("SELECT metadata_pending FROM afiles ORDER BY id").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(pending, vec![1, 1, 0, 1]);
        conn.execute("UPDATE afiles SET metadata_pending=0", []).unwrap();
        check_and_migrate(&conn).unwrap();
        assert_eq!(conn.query_row("SELECT SUM(metadata_pending) FROM afiles", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn album_filter_migration_is_restartable_and_defaults_to_off() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE folder_scan_state(folder_id INTEGER,scanner TEXT,version INTEGER,updated_at INTEGER);").unwrap();
        conn.execute_batch("CREATE TABLE atags(id INTEGER PRIMARY KEY,name TEXT NOT NULL UNIQUE);").unwrap();
        conn.execute_batch("CREATE TABLE albums(id INTEGER PRIMARY KEY); CREATE TABLE afiles(id INTEGER PRIMARY KEY, file_type INTEGER); INSERT INTO albums VALUES(1); CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER); PRAGMA user_version=17;").unwrap();
        check_and_migrate(&conn).unwrap();
        let settings: (i64, Option<i64>, String) = conn.query_row(
            "SELECT file_types,small_image_filter,excluded_folders FROM albums", [],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
        assert_eq!(settings, (7,Some(0),"[]".into()));
        // Simulate migration completing before the version was persisted.
        conn.execute_batch("PRAGMA user_version=17;").unwrap();
        check_and_migrate(&conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 50);
    }

    #[test]
    fn cloud_state_migration_is_restartable_and_defaults_to_local() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE folder_scan_state(folder_id INTEGER,scanner TEXT,version INTEGER,updated_at INTEGER);").unwrap();
        conn.execute_batch("CREATE TABLE atags(id INTEGER PRIMARY KEY,name TEXT NOT NULL UNIQUE);").unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER PRIMARY KEY, file_type INTEGER); INSERT INTO afiles(id) VALUES(1); CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER); PRAGMA user_version=18;").unwrap();
        simulate_existing_iptc_columns(&conn);
        check_and_migrate(&conn).unwrap();
        let state: (i64, i64) = conn.query_row("SELECT cloud_only, metadata_pending FROM afiles", [],
            |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(state, (0, 0));
        // Simulate migration completing before the version was persisted.
        conn.execute_batch("PRAGMA user_version=18;").unwrap();
        check_and_migrate(&conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 50);
    }

    #[test]
    fn title_migration_is_restartable_without_scheduling_thumbnail_work() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE folder_scan_state(folder_id INTEGER,scanner TEXT,version INTEGER,updated_at INTEGER);").unwrap();
        conn.execute_batch("CREATE TABLE atags(id INTEGER PRIMARY KEY); CREATE TABLE afiles(id INTEGER PRIMARY KEY,metadata_pending INTEGER DEFAULT 0); INSERT INTO afiles(id) VALUES(1); CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER); PRAGMA user_version=21;").unwrap();
        simulate_existing_iptc_columns(&conn);
        check_and_migrate(&conn).unwrap();
        let values: (Option<String>,Option<String>,i32) = conn.query_row(
            "SELECT e_title,e_headline,metadata_pending FROM afiles", [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(values, (None,None,0));
        conn.execute_batch("UPDATE afiles SET e_title='Existing'; PRAGMA user_version=21;").unwrap();
        check_and_migrate(&conn).unwrap();
        assert_eq!(conn.query_row("SELECT e_title FROM afiles", [], |r| r.get::<_,String>(0)).unwrap(), "Existing");
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_,i32>(0)).unwrap(), 50);
    }

    #[test]
    fn iptc_location_migration_schedules_metadata_backfill() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER PRIMARY KEY,metadata_pending INTEGER DEFAULT 0); INSERT INTO afiles(id) VALUES(1); PRAGMA user_version=27;").unwrap();
        check_and_migrate(&conn).unwrap();
        let pending_location_rows: i64 = conn.query_row(
            "SELECT COUNT(*) FROM afiles WHERE e_sublocation IS NULL AND e_city IS NULL
                AND e_state IS NULL AND e_country IS NULL AND e_country_code IS NULL
                AND metadata_pending = 1",
            [], |r| r.get(0),
        ).unwrap();
        assert_eq!(pending_location_rows, 1);
        conn.execute_batch("UPDATE afiles SET e_city='Kyoto', e_country_code='JP', metadata_pending=0; PRAGMA user_version=27;").unwrap();
        check_and_migrate(&conn).unwrap();
        assert_eq!(conn.query_row("SELECT e_city, e_country_code FROM afiles", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap(), ("Kyoto".into(), "JP".into()));
        assert_eq!(conn.query_row("SELECT metadata_pending FROM afiles", [], |r| r.get::<_, i32>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0)).unwrap(), 50);
    }

    fn simulate_existing_iptc_columns(conn: &Connection) {
        // Isolate earlier migrations from the v31 metadata backfill.
        for column in crate::metadata::schema::IPTC_LOCATION_COLUMNS {
            conn.execute(&format!("ALTER TABLE afiles ADD COLUMN {column} TEXT"), []).unwrap();
        }
    }

    #[test]
    fn duplicate_legacy_thumb_keys_are_dropped_and_unique_rows_kept() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afiles(id INTEGER PRIMARY KEY, metadata_pending INTEGER DEFAULT 0);
             CREATE TABLE athumbs(id INTEGER PRIMARY KEY, file_id INTEGER, thumb_key TEXT, thumb_data BLOB);
             INSERT INTO athumbs VALUES
                 (1, 1, 'colliding-key', NULL), (2, 2, 'colliding-key', NULL),
                 (3, 3, 'unique-key', NULL), (4, 4, NULL, NULL);
             PRAGMA user_version=31;",
        )
        .unwrap();
        check_and_migrate(&conn).unwrap();
        let rows: Vec<i64> = conn
            .prepare("SELECT id FROM athumbs ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows, vec![3, 4]);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 50);
        // A catalog without athumbs (old/minimal fixture) migrates without error.
        let minimal = Connection::open_in_memory().unwrap();
        minimal.execute_batch("CREATE TABLE afiles(id INTEGER PRIMARY KEY); PRAGMA user_version=31;").unwrap();
        check_and_migrate(&minimal).unwrap();
        assert_eq!(minimal.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 50);
    }

    #[test]
    fn merge_history_gains_the_batch_id_column() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afiles(id INTEGER PRIMARY KEY, file_type INTEGER);
             CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER);
             CREATE TABLE person_merge_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source_id INTEGER NOT NULL,
                source_name TEXT,
                source_name_source INTEGER NOT NULL DEFAULT 0,
                target_id INTEGER NOT NULL,
                face_ids TEXT NOT NULL,
                merged_at INTEGER NOT NULL
             );
             PRAGMA user_version=37;",
        )
        .unwrap();
        check_and_migrate(&conn).unwrap();
        assert!(table_has_column(&conn, "person_merge_history", "batch_id").unwrap());
        assert_eq!(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 50);
    }

    #[test]
    fn review_markers_and_cluster_snapshots_are_additive_from_38() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afiles(id INTEGER PRIMARY KEY, file_type INTEGER);
             CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER);
             CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE person_merge_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source_id INTEGER NOT NULL,
                source_name TEXT,
                source_name_source INTEGER NOT NULL DEFAULT 0,
                target_id INTEGER NOT NULL,
                face_ids TEXT NOT NULL,
                merged_at INTEGER NOT NULL,
                batch_id TEXT
             );
             INSERT INTO persons (id, name) VALUES (1, 'Alice');
             PRAGMA user_version=38;",
        )
        .unwrap();
        check_and_migrate(&conn).unwrap();
        assert!(table_has_column(&conn, "persons", "reviewed_at").unwrap());
        assert!(table_has_column(&conn, "person_merge_history", "source_reviewed_at").unwrap());
        let snapshots: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='cluster_snapshots')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(snapshots, 1);
        let reviewed: Option<i64> = conn
            .query_row("SELECT reviewed_at FROM persons WHERE id = 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(reviewed, None, "existing persons stay unreviewed");
        assert_eq!(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 50);
    }
}


/// Rebuild only the tag table: preserve IDs, spelling and every file association.
pub(crate) fn migrate_tag_tree(conn: &Connection) -> Result<(), String> {
    if table_has_column(conn, "atags", "parent_id")? {
        return crate::t_tags::initialize(conn);
    }
    let foreign_keys: bool = conn
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "foreign_keys", false)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let has_file_tags: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='afile_tags')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        tx.execute_batch(
            "CREATE TABLE atags_tree (
            id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL,
            parent_id INTEGER REFERENCES atags(id) ON DELETE CASCADE);
            INSERT INTO atags_tree(id,name) SELECT id,name FROM atags;
            CREATE TEMP TABLE _tag_dedup AS
            SELECT t.id AS dup_id, k.keep_id
            FROM atags_tree t
            JOIN (
                SELECT MIN(id) AS keep_id, name COLLATE NOCASE AS kname
                FROM atags_tree
                GROUP BY name COLLATE NOCASE
                HAVING COUNT(*) > 1
            ) k ON t.name = k.kname COLLATE NOCASE
            WHERE t.id != k.keep_id;",
        )
        .map_err(|e| e.to_string())?;
        if has_file_tags {
            tx.execute_batch(
                "INSERT OR IGNORE INTO afile_tags(file_id, tag_id)
                SELECT ft.file_id, d.keep_id
                FROM afile_tags ft
                JOIN _tag_dedup d ON ft.tag_id = d.dup_id;
                DELETE FROM afile_tags WHERE tag_id IN (SELECT dup_id FROM _tag_dedup);",
            )
            .map_err(|e| e.to_string())?;
        }
        tx.execute_batch(
            "DELETE FROM atags_tree WHERE id IN (SELECT dup_id FROM _tag_dedup);
            DROP TABLE _tag_dedup;
            UPDATE sqlite_sequence SET seq=MAX(seq,COALESCE(
                (SELECT seq FROM sqlite_sequence WHERE name='atags'),0)) WHERE name='atags_tree';
            DROP TABLE atags;
            ALTER TABLE atags_tree RENAME TO atags;
            DROP TRIGGER IF EXISTS protect_default_tag_group_delete;
            DROP TRIGGER IF EXISTS protect_default_tag_group_update;
            DROP TABLE IF EXISTS atag_groups;",
        )
        .map_err(|e| e.to_string())?;
        crate::t_tags::initialize(&tx)?;
        tx.pragma_update(None, "user_version", 21)
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    })();
    conn.pragma_update(None, "foreign_keys", foreign_keys)
        .map_err(|e| e.to_string())?;
    result
}

#[cfg(test)]
mod tag_tree_migration_tests {
    use super::*;

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;
            CREATE TABLE atag_groups(id INTEGER PRIMARY KEY,name TEXT);
            INSERT INTO atag_groups VALUES(1,'Default'),(2,'Travel');
            CREATE TABLE atags(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL UNIQUE,group_id INTEGER REFERENCES atag_groups(id));
            INSERT INTO atags VALUES(10,'Paris',2),(20,'literal|text',1);
            UPDATE sqlite_sequence SET seq=99 WHERE name='atags';
            CREATE TABLE afiles(id INTEGER PRIMARY KEY);INSERT INTO afiles VALUES(1);
            CREATE TABLE afile_tags(file_id INTEGER REFERENCES afiles(id) ON DELETE CASCADE,tag_id INTEGER REFERENCES atags(id) ON DELETE CASCADE,PRIMARY KEY(file_id,tag_id));
            INSERT INTO afile_tags VALUES(1,10),(1,20);
            CREATE TABLE axmp_imports(file_id INTEGER PRIMARY KEY,dirty INTEGER);INSERT INTO axmp_imports VALUES(1,0);
            PRAGMA user_version=20;").unwrap();
        conn
    }

    #[test]
    fn migration_keeps_ids_links_and_literal_names_and_removes_groups() {
        let conn = fixture();
        migrate_tag_tree(&conn).unwrap();
        migrate_tag_tree(&conn).unwrap();
        let tags: Vec<(i64, String, Option<i64>)> = conn
            .prepare("SELECT id,name,parent_id FROM atags ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            tags,
            vec![
                (10, "Paris".into(), None),
                (20, "literal|text".into(), None)
            ]
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM afile_tags", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='atag_groups'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            21
        );
        assert_eq!(
            conn.query_row("SELECT dirty FROM axmp_imports", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert!(!conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_some());
        assert!(conn
            .execute("INSERT INTO atags(name) VALUES('paris')", [])
            .is_err());
        conn.execute("INSERT INTO atags(name,parent_id) VALUES('Paris',20)", [])
            .unwrap();
        assert!(conn.last_insert_rowid() > 99);
    }

    #[test]
    fn case_colliding_tags_are_merged_without_losing_file_links() {
        let conn = fixture();
        conn.execute("INSERT INTO atags(id,name,group_id) VALUES(30,'PARIS',1)", [])
            .unwrap();
        conn.execute("INSERT INTO afiles(id) VALUES(2)", [])
            .unwrap();
        conn.execute("INSERT INTO afile_tags(file_id,tag_id) VALUES(2,30)", [])
            .unwrap();
        migrate_tag_tree(&conn).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM atags WHERE name='Paris' COLLATE NOCASE", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        let linked: i64 = conn
            .query_row("SELECT COUNT(*) FROM afile_tags WHERE file_id=2 AND tag_id=10", [], |r| r.get(0))
            .unwrap();
        assert_eq!(linked, 1);
    }

    #[test]
    fn failed_migration_rolls_back_and_restores_foreign_keys() {
        let conn = fixture();
        conn.execute("CREATE TABLE atags_tree(id INTEGER)", [])
            .unwrap();
        assert!(migrate_tag_tree(&conn).is_err());
        assert!(!table_has_column(&conn, "atags", "parent_id").unwrap());
        assert_eq!(
            conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            20
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM afile_tags", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
}

#[cfg(test)]
mod search_index_rebuild_tests {
    use super::{SEARCH_INDEX_COLUMNS, rebuild_search_index_with_progress};
    use rusqlite::Connection;
    use std::cell::RefCell;

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        let columns = SEARCH_INDEX_COLUMNS
            .iter()
            .map(|column| format!("{column} TEXT"))
            .collect::<Vec<_>>()
            .join(", ");
        conn.execute_batch(&format!(
            "CREATE TABLE afiles(id INTEGER PRIMARY KEY, {columns});
             INSERT INTO afiles(id, name, e_title) VALUES
                (1,'alpha.jpg','alpha'),(2,'bravo.jpg','bravo'),(3,'charlie.jpg','charlie'),
                (4,'delta.jpg','delta'),(5,'echo.jpg','echo');"
        ))
        .unwrap();
        conn
    }

    #[test]
    fn chunked_rebuild_reports_monotonic_progress_and_indexes_the_last_chunk() {
        let conn = fixture();
        let progress = RefCell::new(Vec::new());
        rebuild_search_index_with_progress(&conn, 2, &|done, total| {
            progress.borrow_mut().push((done, total));
        })
        .unwrap();

        let progress = progress.into_inner();
        assert_eq!(progress.first(), Some(&(0, 5)));
        assert_eq!(progress.last(), Some(&(5, 5)));
        assert!(
            progress.len() >= 3,
            "expected one callback per chunk: {progress:?}"
        );
        assert!(
            progress.windows(2).all(|pair| pair[0].0 <= pair[1].0),
            "progress must not go backwards: {progress:?}"
        );

        // The tail of the catalog is indexed too, not just the first chunk.
        let hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM afiles_fts WHERE afiles_fts MATCH 'echo'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);
    }
}
