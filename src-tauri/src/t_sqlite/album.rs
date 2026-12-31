/*
 * Album queries.
 * project: Lap
 *
 * Split out of t_sqlite so that file stays navigable. Album stays declared in
 * the parent module, so every call path (Album::...) is unchanged.
 */
use super::*;

impl Album {
    // Relinking changes catalog paths only. Disk files and catalog identities stay intact.
    pub(crate) fn relink_locations(
        conn: &Connection,
        album_id: i64,
        expected_path: &str,
    ) -> Result<Vec<String>, String> {
        let current: String = conn
            .query_row("SELECT path FROM albums WHERE id=?1", [album_id], |r| {
                r.get(0)
            })
            .map_err(|_| "album.relink.errors.catalog")?;
        if current != expected_path {
            return Err("album.relink.errors.changed".into());
        }
        let mut stmt = conn
            .prepare("SELECT path FROM albums WHERE id!=?1 ORDER BY id")
            .map_err(|_| "album.relink.errors.catalog")?;
        let paths = stmt
            .query_map([album_id], |r| r.get(0))
            .map_err(|_| "album.relink.errors.catalog")?
            .collect::<Result<Vec<String>, _>>()
            .map_err(|_| "album.relink.errors.catalog")?;
        Ok(paths)
    }

    // Persist across restarts: ordinary browsing must not discard missing Relink records.
    pub(crate) fn relink_is_protected(album_id: i64) -> Result<bool, String> {
        let conn = open_conn()?;
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='album_relink_protection')",
            [], |r| r.get(0),
        ).map_err(|e| e.to_string())?;
        if !exists {
            return Ok(false);
        }
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM album_relink_protection WHERE album_id=?1)",
            [album_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub(crate) fn clear_relink_protection(album_id: i64) -> Result<(), String> {
        if Self::relink_is_protected(album_id)? {
            open_conn()?
                .execute(
                    "DELETE FROM album_relink_protection WHERE album_id=?1",
                    [album_id],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(crate) fn relink_catalog(
        conn: &Connection,
        album_id: i64,
        expected_path: &str,
        include_entries: bool,
    ) -> Result<RelinkCatalog, String> {
        let tx = conn
            .unchecked_transaction()
            .map_err(|_| "album.relink.errors.catalog")?;
        let current: String = tx
            .query_row("SELECT path FROM albums WHERE id=?1", [album_id], |r| {
                r.get(0)
            })
            .map_err(|_| "album.relink.errors.catalog")?;
        if current != expected_path {
            return Err("album.relink.errors.changed".into());
        }
        let folders = tx
            .query_row(
                "SELECT COUNT(*) FROM afolders WHERE album_id=?1",
                [album_id],
                |r| r.get(0),
            )
            .map_err(|_| "album.relink.errors.catalog")?;
        let mut catalog = RelinkCatalog {
            files: 0,
            folders,
            size: 0,
            unmatched: 0,
            entries: HashMap::new(),
        };
        if !include_entries {
            let (files, size) = tx.query_row("SELECT COUNT(*),COALESCE(SUM(a.size),0) FROM afiles a JOIN afolders f ON f.id=a.folder_id WHERE f.album_id=?1", [album_id], |r| Ok((r.get(0)?,r.get(1)?))).map_err(|_| "album.relink.errors.catalog")?;
            catalog.files = files;
            catalog.size = size;
            tx.commit().map_err(|_| "album.relink.errors.catalog")?;
            return Ok(catalog);
        }
        let mut stmt = tx.prepare("SELECT f.path,a.name,a.size FROM afiles a JOIN afolders f ON f.id=a.folder_id WHERE f.album_id=?1").map_err(|_| "album.relink.errors.catalog")?;
        let rows = stmt
            .query_map([album_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|_| "album.relink.errors.catalog")?;
        for row in rows {
            let (folder, name, size) = row.map_err(|_| "album.relink.errors.catalog")?;
            let size = size.max(0) as u64;
            catalog.files += 1;
            catalog.size += size;
            let relative = Path::new(&folder)
                .strip_prefix(expected_path)
                .ok()
                .map(|folder| folder.join(name));
            if let Some(relative) = relative.filter(|path| {
                path.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            }) {
                catalog.entries.entry(relative).or_default().push(size);
            } else {
                catalog.unmatched += 1;
            }
        }
        drop(stmt);
        tx.commit().map_err(|_| "album.relink.errors.catalog")?;
        Ok(catalog)
    }

    pub(crate) fn apply_relink(
        conn: &mut rusqlite::Connection,
        album_id: i64,
        expected_path: &str,
        target: &str,
        expected_locations: &[String],
    ) -> Result<(), String> {
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        if Self::relink_locations(&tx, album_id, expected_path)? != expected_locations {
            return Err("album.relink.errors.changed".into());
        }
        let mut stmt = tx
            .prepare("SELECT id,path FROM afolders WHERE album_id=?1")
            .map_err(|e| e.to_string())?;
        let folders = stmt
            .query_map([album_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        drop(stmt);
        for (id, path) in folders {
            let Ok(relative) = Path::new(&path).strip_prefix(expected_path) else {
                // Do not guess, delete, or merge historical records outside the current tree.
                continue;
            };
            if relative
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                continue;
            }
            let updated = if relative.as_os_str().is_empty() {
                PathBuf::from(target)
            } else {
                Path::new(target).join(relative)
            };
            tx.execute(
                "UPDATE afolders SET path=?2,name=CASE WHEN ?3 THEN ?4 ELSE name END WHERE id=?1",
                rusqlite::params![
                    id,
                    updated.to_str(),
                    relative.as_os_str().is_empty(),
                    t_utils::get_file_name(target)
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        // Inodes are filesystem-local, including historical folders outside the old root.
        tx.execute("UPDATE afolders SET inode=NULL WHERE album_id=?1", [album_id])
            .map_err(|e| e.to_string())?;
        tx.execute("UPDATE afiles SET inode=NULL WHERE folder_id IN (SELECT id FROM afolders WHERE album_id=?1)", [album_id])
            .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE albums SET path=?2 WHERE id=?1",
            rusqlite::params![album_id, target],
        )
        .map_err(|e| e.to_string())?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS album_relink_protection (
            album_id INTEGER PRIMARY KEY REFERENCES albums(id) ON DELETE CASCADE
        )").map_err(|e| e.to_string())?;
        tx.execute("INSERT OR IGNORE INTO album_relink_protection VALUES (?1)", [album_id])
            .map_err(|e| e.to_string())?;
        // A resumed scan must not reuse folder paths from the old root.
        let _ = tx.execute("DELETE FROM album_scan_checkpoints WHERE album_id=?1", [album_id]);
        tx.commit().map_err(|e| e.to_string())?;
        bump_catalog_revision();
        Ok(())
    }

    pub fn allows_file_type(&self, file_type: i64) -> bool {
        let bit = match file_type { 1 => 1, 2 => 2, 3 => 4, _ => return true };
        self.file_types & bit != 0
    }

    pub fn excludes_path(&self, path: &Path) -> bool {
        Self::path_is_excluded(Path::new(&self.path), &self.excluded_folders, path)
    }

    fn normalize_excluded_folder(raw: &str) -> Result<String, String> {
        if raw.is_empty() || raw.contains('\\') || raw.contains('\0')
            || raw.starts_with('/') || raw.ends_with('/') {
            return Err("Excluded folders must be relative folder paths".into());
        }
        let mut parts = Vec::new();
        for segment in raw.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err("Excluded folders must be relative folder paths".into());
            }
            let mut components = Path::new(segment).components();
            if !matches!(components.next(), Some(std::path::Component::Normal(_)))
                || components.next().is_some()
            {
                return Err("Excluded folders must be relative folder paths".into());
            }
            parts.push(segment);
        }
        Ok(parts.join("/"))
    }

    pub(super) fn normalize_excluded_folders(excluded_folders: &[String]) -> Result<Vec<String>, String> {
        let mut normalized = excluded_folders
            .iter()
            .map(|raw| Self::normalize_excluded_folder(raw))
            .collect::<Result<Vec<_>, _>>()?;
        normalized.sort();
        normalized.dedup();
        // Drop nested paths already covered by an excluded ancestor.
        let mut pruned: Vec<String> = Vec::with_capacity(normalized.len());
        for path in normalized {
            if !pruned.iter().any(|ancestor| {
                path.strip_prefix(ancestor.as_str()).is_some_and(|rest| rest.starts_with('/'))
            }) {
                pruned.push(path);
            }
        }
        Ok(pruned)
    }

    pub(crate) fn path_is_excluded(root: &Path, excluded_folders: &[String], path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(root) else { return false; };
        if relative.as_os_str().is_empty() {
            return false;
        }
        excluded_folders.iter().any(|excluded| {
            let mut rel = relative.components();
            let mut exc = excluded.split('/').filter(|segment| !segment.is_empty());
            let Some(first) = exc.next() else { return false; };
            if rel.next().is_none_or(|component| component.as_os_str() != first) {
                return false;
            }
            for segment in exc {
                if rel.next().is_none_or(|component| component.as_os_str() != segment) {
                    return false;
                }
            }
            true
        })
    }

    pub fn edit(id: i64, name: &str, description: &str, file_types: i64,
        small_image_filter: i64, excluded_folders: &[String]) -> Result<usize, String> {
        if !(1..=7).contains(&file_types) || !matches!(small_image_filter, 0 | 160 | 320 | 640) {
            return Err("Invalid album filters".into());
        }
        let normalized = Self::normalize_excluded_folders(excluded_folders)?;
        let mut conn = open_conn()?;
        Self::edit_on(&mut conn, id, name, description, file_types, small_image_filter, &normalized)
    }

    pub(super) fn edit_on(conn: &mut Connection, id: i64, name: &str, description: &str, file_types: i64,
        small_image_filter: i64, excluded_folders: &[String]) -> Result<usize, String> {
        let excluded = serde_json::to_string(excluded_folders).map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let changed = tx.execute("UPDATE albums SET name=?1, description=?2,
            indexed=CASE WHEN file_types != ?3 OR excluded_folders != ?5 OR COALESCE(small_image_filter, 0) != ?4 THEN 0 ELSE indexed END,
            file_types=?3, small_image_filter=?4, excluded_folders=?5 WHERE id=?6",
            params![name, description, file_types, small_image_filter, excluded, id]).map_err(|e| e.to_string())?;
        // Pairing is derived state. A retained excluded companion must not still
        // be opened through an included RAW or Live Photo primary.
        tx.execute("UPDATE afiles SET media_subtype=NULL, live_photo_video_id=NULL
            WHERE folder_id IN (SELECT id FROM afolders WHERE album_id=?1)
            AND ((media_subtype='raw_jpeg_pair' AND (?2 & 5) != 5)
                OR (media_subtype='live_photo' AND (?2 & 3) != 3))", params![id, file_types])
            .map_err(|e| e.to_string())?;
        tx.execute(&format!("UPDATE afiles AS a SET media_subtype=NULL, live_photo_video_id=NULL
            WHERE folder_id IN (SELECT id FROM afolders WHERE album_id=?1)
            AND live_photo_video_id IS NOT NULL
            AND (NOT ({}) OR EXISTS (SELECT 1 FROM afiles companion
                WHERE companion.id=a.live_photo_video_id AND NOT ({})))",
            AFile::album_scan_predicate("a"), AFile::album_scan_predicate("companion")), params![id])
            .map_err(|e| e.to_string())?;
        // Filters may have changed; an old scan checkpoint would skip files that
        // the new scope must re-evaluate.
        let _ = tx.execute("DELETE FROM album_scan_checkpoints WHERE album_id=?1", [id]);
        tx.commit().map_err(|e| e.to_string())?;
        bump_catalog_revision();
        Ok(changed)
    }

    /// create a new album
    fn new(path: &str) -> Result<Self, String> {
        let file_info = t_utils::FileInfo::new(path)?;
        Ok(Self {
            id: None,
            name: file_info.file_name,
            path: file_info.file_path,
            created_at: file_info.created,
            modified_at: file_info.modified,
            display_order_id: None,
            cover_file_id: None,
            description: Some(String::new()),
            indexed: Some(0),
            total: Some(0),
            skipped_count: Some(0),
            skipped_size: Some(0),
            failed_count: Some(0),
            failed_size: Some(0),
            merged_count: Some(0),
            merged_size: Some(0),
            last_scan_time: Some(0),
            is_accessible: true,
            file_types: 7,
            small_image_filter: 0,
            excluded_folders: Vec::new(),
        })
    }

    /// Function to construct `Self` from a database row
    fn from_row(row: &rusqlite::Row) -> Result<Self, rusqlite::Error> {
        Ok(Self {
            id: Some(row.get(0)?),
            name: row.get(1)?,
            path: row.get(2)?,
            created_at: row.get(3)?,
            modified_at: row.get(4)?,
            display_order_id: row.get(5)?,
            cover_file_id: row.get(6)?,
            description: row.get(7)?,
            indexed: row.get(8)?,
            total: row.get(9)?,
            skipped_count: row.get(10)?,
            skipped_size: row.get(11)?,
            failed_count: row.get(12)?,
            failed_size: row.get(13)?,
            merged_count: row.get(14)?,
            merged_size: row.get(15)?,
            last_scan_time: row.get(16)?,
            is_accessible: true,
            file_types: row.get(17)?,
            small_image_filter: row.get::<_, Option<i64>>(18)?.unwrap_or(0),
            excluded_folders: serde_json::from_str(&row.get::<_, String>(19)?).unwrap_or_default(),
        })
    }

    /// fetch an album from db by path
    fn fetch(path: &str) -> Result<Option<Self>, String> {
        let conn = open_conn()?;
        let result = conn.query_row(
            "SELECT id, name, path, created_at, modified_at, display_order_id, cover_file_id, description, indexed, total, skipped_count, skipped_size, failed_count, failed_size, merged_count, merged_size, last_scan_time, file_types, small_image_filter, excluded_folders
            FROM albums WHERE path = ?1",
            params![path],
            Self::from_row
        ).optional().map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// insert an album into db
    fn insert(&mut self) -> Result<usize, String> {
        let conn = open_conn()?;

        // Determine the next display order id
        self.display_order_id = conn
            .query_row(
                "SELECT COALESCE(MAX(display_order_id), 0) + 1 FROM albums",
                params![],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;

        // Insert the new album into the db
        let result = conn.execute(
            "INSERT INTO albums (name, path, created_at, modified_at, display_order_id, cover_file_id, description, indexed, total, skipped_count, skipped_size, failed_count, failed_size, merged_count, merged_size, last_scan_time, small_image_filter)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 0)",
            params![
                self.name,
                self.path,
                self.created_at,
                self.modified_at,
                self.display_order_id,
                self.cover_file_id,
                self.description,
                self.indexed,
                self.total,
                self.skipped_count,
                self.skipped_size,
                self.failed_count,
                self.failed_size,
                self.merged_count,
                self.merged_size,
                self.last_scan_time,
            ],
        ).map_err(|e| e.to_string())?;
        bump_catalog_revision();
        Ok(result)
    }

    /// add the album into db if not exists
    pub fn add_album_to_db(path: &str) -> Result<Self, String> {
        // Check if the path already exists
        let existing_album = Self::fetch(path);
        if let Ok(Some(album)) = existing_album {
            return Err(format!(
                "Album '{}' with the path '{}' already exists.",
                album.name, album.path
            ));
        }

        // Reject an album that overlaps an existing album (nested inside it or
        // containing it). A folder can only belong to one album tree;
        // overlapping albums break folder sync/refresh.
        let new_path = Path::new(path);
        for album in Self::get_all_albums()? {
            let existing_path = Path::new(&album.path);
            if new_path != existing_path
                && (new_path.starts_with(existing_path) || existing_path.starts_with(new_path))
            {
                return Err(format!(
                    "Cannot add '{}': it overlaps the existing album '{}' ({}).",
                    path, album.name, album.path
                ));
            }
        }

        // Insert the new album into the database
        Self::new(path)?.insert()?;

        // return the newly inserted album
        let new_album = Self::fetch(path)?;
        new_album.ok_or_else(|| "Inserted album could not be read back".to_string())
    }

    /// delete an album from the db
    pub fn delete_from_db(id: i64) -> Result<usize, String> {
        let conn = open_conn()?;
        let _ = conn.execute("DELETE FROM album_scan_checkpoints WHERE album_id = ?1", params![id]);
        let result = conn
            .execute("DELETE FROM albums WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        if result > 0 {
            bump_catalog_revision();
        }
        Ok(result)
    }

    pub fn reorder_display_order(items: Vec<AlbumDisplayOrder>) -> Result<usize, String> {
        let count = items.len();
        let ids: HashSet<i64> = items.iter().map(|item| item.id).collect();
        let orders: HashSet<i64> = items.iter().map(|item| item.display_order).collect();
        if count == 0 || ids.len() != count || orders.len() != count || items.iter().any(|item| {
            item.id <= 0 || item.display_order < 0 || item.display_order >= i64::try_from(count).unwrap_or(i64::MAX)
        }) {
            return Err("Invalid album display order".to_string());
        }

        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let album_count: usize = tx
            .query_row("SELECT COUNT(*) FROM albums", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        if album_count != count {
            return Err("Album list changed while reordering".to_string());
        }

        let mut update = tx
            .prepare("UPDATE albums SET display_order_id = ?1 WHERE id = ?2")
            .map_err(|e| e.to_string())?;
        for item in items {
            if update
                .execute(params![item.display_order, item.id])
                .map_err(|e| e.to_string())?
                != 1
            {
                return Err("Album not found while reordering".to_string());
            }
        }
        drop(update);
        tx.commit().map_err(|e| e.to_string())?;
        Ok(count)
    }

    /// Get all albums(album_type = 1) from the db
    pub fn get_all_albums() -> Result<Vec<Self>, String> {
        let conn = open_conn()?;

        let query =
            "SELECT id, name, path, created_at, modified_at, display_order_id, cover_file_id, description, indexed, total, skipped_count, skipped_size, failed_count, failed_size, merged_count, merged_size, last_scan_time, file_types, small_image_filter, excluded_folders
            FROM albums
            ORDER BY display_order_id ASC";

        let mut stmt = conn.prepare(query).map_err(|e| e.to_string())?;

        // Execute the query and map the result to Album structs
        let albums_iter = stmt
            .query_map([], Self::from_row)
            .map_err(|e| e.to_string())?;

        // Collect the results into a Vec<Album>
        let mut albums = Vec::new();
        for album in albums_iter {
            match album {
                Ok(album) => albums.push(album),
                Err(e) => return Err(format!("Failed to retrieve row: {e}")),
            }
        }
        Ok(albums)
    }

    /// get album info by id
    pub fn get_album_by_id(id: i64) -> Result<Self, String> {
        let conn = open_conn()?;
        let result = conn.query_row(
            "SELECT id, name, path, created_at, modified_at, display_order_id, cover_file_id, description, indexed, total, skipped_count, skipped_size, failed_count, failed_size, merged_count, merged_size, last_scan_time, file_types, small_image_filter, excluded_folders
            FROM albums WHERE id = ?1",
            params![id],
            Self::from_row
        ).map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// update a column value
    pub fn update_column(
        id: i64,
        column: &str,
        value: &dyn rusqlite::ToSql,
    ) -> Result<usize, String> {
        let conn = open_conn()?;
        let query = update_column_statement("albums", column)?;
        let result = conn
            .execute(&query, params![value, id])
            .map_err(|e| e.to_string())?;
        if result > 0 {
            bump_catalog_revision();
        }
        Ok(result)
    }

    /// update last scan time
    pub fn update_last_scan_time(album_id: i64, scan_time: i64) -> Result<usize, String> {
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let changed = tx.execute("UPDATE albums SET last_scan_time=?2 WHERE id=?1", params![album_id, scan_time])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM folder_scan_state WHERE scanner=?1
            AND folder_id IN (SELECT id FROM afolders WHERE album_id=?2)",
            params![FolderScanState::DEFERRED_ALBUM, album_id]).map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(changed)
    }

    pub fn update_last_scan_results(
        album_id: i64,
        skipped_count: u64,
        skipped_size: u64,
        failed_count: u64,
        failed_size: u64,
        merged_count: u64,
        merged_size: u64,
    ) -> Result<usize, String> {
        let conn = open_conn()?;
        conn.execute(
            "UPDATE albums SET skipped_count = ?1, skipped_size = ?2, failed_count = ?3, failed_size = ?4, merged_count = ?5, merged_size = ?6 WHERE id = ?7",
            params![skipped_count, skipped_size, failed_count, failed_size, merged_count, merged_size, album_id],
        )
        .map_err(|e| e.to_string())
    }

    /// rename the album root metadata and matching folders in one transaction
    pub fn rename_root_folder(old_path: &str, new_path: &str) -> Result<(), String> {
        let new_name = t_utils::get_file_name(new_path);
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        tx.execute(
            "UPDATE albums SET path = ?2 WHERE path = ?1",
            params![old_path, new_path],
        )
        .map_err(|e| e.to_string())?;

        tx.execute(
            "UPDATE afolders
            SET path = CONCAT(?2, SUBSTRING(path, LENGTH(?1) + 1)),
                name = CASE WHEN path = ?1 THEN ?3 ELSE name END
            WHERE path = ?1 OR path LIKE ?4 ESCAPE '\\'",
            params![old_path, new_path, new_name, subtree_like_pattern(old_path)],
        )
        .map_err(|e| e.to_string())?;

        tx.commit().map_err(|e| e.to_string())?;
        bump_catalog_revision();
        Ok(())
    }

    /// update indexed and total progress
    pub fn update_progress(id: i64, indexed: u64, total: u64) -> Result<usize, String> {
        let conn = open_conn()?;
        let result = conn
            .execute(
                "UPDATE albums SET indexed = ?1, total = ?2 WHERE id = ?3",
                params![indexed, total, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// Keep an album cover when it still refers to a displayable file in that
    /// album; otherwise fall back to the first available file or no cover.
    pub fn auto_set_cover(id: i64) -> Result<(), String> {
        let conn = open_conn()?;

        // A cover ID can remain after its file is removed outside Lap. It is
        // valid only when the file still belongs to this album and has a
        // thumbnail that can be displayed in the album list.
        let cover_file_id: Option<i64> = conn
            .query_row(
                "SELECT cover_file_id FROM albums WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;

        if let Some(cover_file_id) = cover_file_id.filter(|file_id| *file_id > 0) {
            let displayable_filter =
                format!("{}{}", AFile::live_photo_companion_exclusion_condition(), AFile::album_filter_sql("a"));
            let cover_query = format!(
                "SELECT a.id
                     FROM afiles a
                     JOIN afolders b ON a.folder_id = b.id
                     JOIN athumbs c ON a.id = c.file_id
                     WHERE a.id = ?1
                       AND b.album_id = ?2
                       AND (a.file_type IN (1, 2, 3))
                       AND {displayable_filter}",
            );
            let cover_is_available: Option<i64> = conn
                .query_row(&cover_query, params![cover_file_id, id], |row| row.get(0))
                .optional()
                .map_err(|e| e.to_string())?;
            if cover_is_available.is_some() {
                return Ok(());
            }
        }

        // Choose the first displayable file. A missing candidate intentionally
        // clears the stale cover so the UI uses its default album icon.
        let displayable_filter =
            format!("{}{}", AFile::live_photo_companion_exclusion_condition(), AFile::album_filter_sql("a"));
        let fallback_query = format!(
            "SELECT a.id
                FROM afiles a
                JOIN afolders b ON a.folder_id = b.id
                JOIN athumbs c ON a.id = c.file_id
                WHERE b.album_id = ?1
                  AND (a.file_type IN (1, 2, 3))
                  AND {displayable_filter}
                ORDER BY a.taken_date ASC
                LIMIT 1",
        );
        let file_id: Option<i64> = conn
            .query_row(&fallback_query, params![id], |row| row.get(0))
            .optional() // returns Option<i64>
            .map_err(|e| e.to_string())?;

        conn.execute(
            "UPDATE albums SET cover_file_id = ?1 WHERE id = ?2",
            params![file_id, id],
        )
        .map_err(|e| e.to_string())?;

        Ok(())
    }

    /// Recount files for an album from the database and update stored progress.
    /// A completed album stays completed after moving, copying, or deleting
    /// already-indexed files. Partial scan progress is preserved and clamped.
    pub fn recount_album(id: i64) -> Result<Self, String> {
        let conn = open_conn()?;
        let total: i64 = conn
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM afiles a JOIN afolders b ON a.folder_id = b.id
                    WHERE b.album_id = ?1 AND {} AND {} AND {}",
                    AFile::search_exclusion_condition("b"),
                    AFile::live_photo_companion_exclusion_condition(),
                    AFile::album_scan_predicate("a")
                ),
                params![id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        let (indexed, previous_total): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(indexed, 0), COALESCE(total, 0)
                 FROM albums WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| e.to_string())?;
        let next_indexed = if indexed >= previous_total {
            total
        } else {
            indexed.min(total).max(0)
        };
        conn.execute(
            "UPDATE albums SET total = ?1, indexed = ?2 WHERE id = ?3",
            params![total, next_indexed, id],
        )
        .map_err(|e| e.to_string())?;
        let result = Self::get_album_by_id(id)?;
        Ok(result)
    }

    /// Count files visible in the current browse filter for every album.
    /// This is read-only; scan completion persists the matching index totals.
    pub fn get_visible_counts(album_id: Option<i64>) -> Result<HashMap<i64, i64>, String> {
        let conn = open_conn()?;
        let query = format!(
            "SELECT b.album_id, COUNT(DISTINCT a.id)
             FROM afiles a
             JOIN afolders b ON b.id = a.folder_id
             WHERE {} AND {}{}{}
             GROUP BY b.album_id",
            AFile::search_exclusion_condition("b"),
            AFile::live_photo_companion_exclusion_condition(),
            AFile::album_filter_sql("a"),
            if album_id.is_some() { " AND b.album_id = ?1" } else { "" },
        );
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(rusqlite::params_from_iter(album_id), |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashMap<_, _>, _>>().map_err(|e| e.to_string())
    }

    pub fn merged_file_stats_in_album(album_id: i64) -> Result<(u64, u64), String> {
        let conn = open_conn()?;
        conn.query_row(
            &format!("SELECT COUNT(*), COALESCE(SUM(companion.size), 0) FROM afiles companion
             WHERE companion.id IN (
                 SELECT primary_file.live_photo_video_id FROM afiles primary_file
                 WHERE primary_file.live_photo_video_id IS NOT NULL AND {}
                   AND folder_id IN (SELECT id FROM afolders WHERE album_id = ?1)
             ) AND companion.folder_id IN (SELECT id FROM afolders WHERE album_id = ?1) AND {}",
             AFile::album_scan_predicate("primary_file"), AFile::album_scan_predicate("companion")),
            params![album_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| e.to_string())
    }
}
