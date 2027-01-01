//! Batched folder catalog writes and lightweight scan snapshots.
//!
//! Folder sync used to read every `afiles` column twice per folder and insert
//! each new file in its own autocommit transaction. The snapshot query here
//! only reads the columns scan decisions need, and `FolderCatalogWriter`
//! commits many new/mark-seen/delete rows in one short transaction.

use rusqlite::{params, Connection, OptionalExtension};

use super::*;

use std::collections::HashMap;

const WRITE_BATCH_LIMIT: usize = 250;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct FolderFileRow {
    pub id: i64,
    pub name: String,
    pub inode: Option<i64>,
    pub size: i64,
    pub modified_at: i64,
    pub last_scan_time: i64,
    pub e_orientation: Option<i64>,
    pub file_type: i64,
    pub metadata_pending: bool,
    pub album_visible: bool,
    // Extra lightweight columns used to preserve task scheduling and skip the
    // legacy full-row re-read for unchanged files.
    pub cloud_only: bool,
    pub width: i64,
    pub height: i64,
    pub has_thumbnail: bool,
    pub has_embedding: bool,
    pub comments_missing: bool,
    pub motion_photo_offset: Option<i64>,
    pub e_date_time: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct FolderSyncSnapshot {
    pub rows_by_name: HashMap<String, FolderFileRow>,
    pub rows_by_inode: HashMap<u64, (i64, String)>,
}

pub(crate) fn load_folder_snapshot(
    conn: &Connection,
    folder_id: i64,
) -> Result<FolderSyncSnapshot, String> {
    let started = std::time::Instant::now();
    let sql = format!(
        "SELECT a.id, a.name, a.inode, a.size, COALESCE(a.modified_at, 0),
                COALESCE(a.last_scan_time, 0), a.e_orientation, COALESCE(a.file_type, 0),
                COALESCE(a.metadata_pending, 0),
                CASE WHEN {} THEN 1 ELSE 0 END,
                COALESCE(a.cloud_only, 0),
                COALESCE(a.width, 0), COALESCE(a.height, 0),
                CASE WHEN EXISTS (SELECT 1 FROM athumbs t WHERE t.file_id = a.id) THEN 1 ELSE 0 END,
                CASE WHEN a.embeds IS NOT NULL THEN 1 ELSE 0 END,
                CASE WHEN a.comments IS NULL THEN 1 ELSE 0 END,
                a.motion_photo_offset,
                a.e_date_time
         FROM afiles a
         JOIN afolders b ON b.id = a.folder_id
         JOIN albums c ON c.id = b.album_id
         WHERE a.folder_id = ?1",
        AFile::album_joined_filter_predicate("a", "b", "c")
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([folder_id], |row| {
            Ok(FolderFileRow {
                id: row.get(0)?,
                name: row.get(1)?,
                inode: row.get(2)?,
                size: row.get(3)?,
                modified_at: row.get(4)?,
                last_scan_time: row.get(5)?,
                e_orientation: row.get(6)?,
                file_type: row.get(7)?,
                metadata_pending: row.get::<_, i64>(8)? != 0,
                album_visible: row.get::<_, i64>(9)? != 0,
                cloud_only: row.get::<_, i64>(10)? != 0,
                width: row.get(11)?,
                height: row.get(12)?,
                has_thumbnail: row.get::<_, i64>(13)? != 0,
                has_embedding: row.get::<_, i64>(14)? != 0,
                comments_missing: row.get::<_, i64>(15)? != 0,
                motion_photo_offset: row.get(16)?,
                e_date_time: row.get(17)?,
            })
        })
        .map_err(|e| e.to_string())?;
    let mut snapshot = FolderSyncSnapshot::default();
    for row in rows {
        let row = row.map_err(|e| e.to_string())?;
        if let Some(inode) = row.inode.filter(|inode| *inode > 0) {
            snapshot
                .rows_by_inode
                .insert(inode as u64, (row.id, row.name.clone()));
        }
        snapshot.rows_by_name.insert(row.name.clone(), row);
    }
    crate::t_scan_timing::add_unified_phase(
        crate::t_scan_timing::UnifiedPhase::Snapshot,
        u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
    );
    Ok(snapshot)
}

/// Pure metadata/dimension parsing for a new file; does not open a database
/// connection so callers can parse in parallel outside the write transaction.
pub(crate) fn build_new_file(
    folder_id: i64,
    file_path: &str,
    file_type: i64,
    raw_info: Option<t_libraw::RawInfo>,
) -> Result<AFile, String> {
    AFile::new_with_raw_info(folder_id, file_path, file_type, raw_info)
}

#[allow(dead_code)]
pub(crate) enum FolderWrite {
    New(Box<AFile>),
    ExistingUnchanged { id: i64, last_scan_time: i64, inode: Option<i64> },
    Rename { id: i64, file_path: String, last_scan_time: i64 },
    Delete { id: i64 },
}

#[derive(Default)]
pub(crate) struct FolderFlushOutcome {
    pub new_files: Vec<AFile>,
    pub marked_seen: usize,
    pub renamed: usize,
    pub deleted: usize,
}

pub(crate) struct FolderCatalogWriter {
    conn: crate::t_sqlite::PooledConn,
    library_id: String,
    bucket: Vec<FolderWrite>,
    bucket_started: Instant,
}

impl FolderCatalogWriter {
    pub(crate) fn new(library_id: String) -> Result<Self, String> {
        let conn = crate::t_sqlite::open_conn()?;
        Ok(Self {
            conn,
            library_id,
            bucket: Vec::new(),
            bucket_started: Instant::now(),
        })
    }

    pub(crate) fn push(&mut self, write: FolderWrite) {
        if self.bucket.is_empty() {
            self.bucket_started = Instant::now();
        }
        self.bucket.push(write);
    }

    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        self.bucket.len()
    }

    pub(crate) fn should_flush(&self) -> bool {
        self.bucket.len() >= WRITE_BATCH_LIMIT
            || (!self.bucket.is_empty()
                && self.bucket_started.elapsed() >= Duration::from_millis(50))
    }

    pub(crate) fn flush_batch(&mut self) -> Result<FolderFlushOutcome, String> {
        if self.bucket.is_empty() {
            return Ok(FolderFlushOutcome::default());
        }
        let writes = std::mem::take(&mut self.bucket);
        self.bucket_started = Instant::now();
        let commit_started = Instant::now();
        let batch_len = writes.len();
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| e.to_string())?;
        let mut outcome = FolderFlushOutcome::default();
        let mut pending_xmp = Vec::new();
        let mut thumb_removals = Vec::new();
        for write in writes {
            match write {
                FolderWrite::New(mut file) => {
                    let xmp_enabled = crate::metadata::xmp::is_xmp_import_enabled();
                    let embedded_text = xmp_enabled.then(|| {
                        [
                            file.e_title.take(),
                            file.e_headline.take(),
                            file.e_artist.take(),
                            file.e_copyright.take(),
                            file.comments.take(),
                            file.e_sublocation.take(),
                            file.e_city.take(),
                            file.e_state.take(),
                            file.e_country.take(),
                            file.e_country_code.take(),
                        ]
                    });
                    let xmp_deferred = embedded_text.is_some() || xmp_enabled;
                    if xmp_deferred {
                        file.metadata_pending = true;
                    }
                    let inserted = file.insert_with_conn(&tx)?;
                    if inserted == 0 {
                        // Lost an insert race; mark the winning row as seen.
                        tx.execute(
                            "UPDATE afiles SET last_scan_time = ?1
                             WHERE folder_id = ?2 AND name = ?3",
                            params![file.last_scan_time, file.folder_id, file.name],
                        )
                        .map_err(|e| e.to_string())?;
                        continue;
                    }
                    let id: i64 = tx
                        .query_row(
                            "SELECT id FROM afiles WHERE folder_id = ?1 AND name = ?2",
                            params![file.folder_id, file.name],
                            |row| row.get(0),
                        )
                        .map_err(|e| e.to_string())?;
                    file.id = Some(id);
                    if xmp_deferred {
                        pending_xmp.push((
                            id,
                            file.file_path.clone().unwrap_or_default(),
                            file.e_software.clone(),
                            embedded_text,
                        ));
                    }
                    outcome.new_files.push(*file);
                }
                FolderWrite::ExistingUnchanged {
                    id,
                    last_scan_time,
                    inode,
                } => {
                    let changed = tx
                        .execute(
                            "UPDATE afiles
                             SET last_scan_time = ?1,
                                 inode = COALESCE(inode, ?3)
                             WHERE id = ?2",
                            params![last_scan_time, id, inode],
                        )
                        .map_err(|e| e.to_string())?;
                    outcome.marked_seen += changed;
                }
                FolderWrite::Rename {
                    id,
                    file_path,
                    last_scan_time,
                } => {
                    let name = t_utils::get_file_name(&file_path);
                    let changed = tx
                        .execute(
                            "UPDATE afiles SET name = ?1, name_pinyin = ?2, last_scan_time = ?3, cloud_only = ?4 WHERE id = ?5",
                            params![
                                name,
                                t_utils::natural_sort_key(&name.to_lowercase()),
                                last_scan_time,
                                t_utils::is_cloud_only_path(&file_path),
                                id
                            ],
                        )
                        .map_err(|e| e.to_string())?;
                    outcome.renamed += changed;
                }
                FolderWrite::Delete { id } => {
                    let thumb: Option<(Option<String>, Option<i64>)> = tx
                        .query_row(
                            "SELECT thumb_key, thumb_size FROM athumbs WHERE file_id = ?1",
                            params![id],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()
                        .map_err(|e| e.to_string())?;
                    if let Some((Some(key), Some(size))) = thumb {
                        thumb_removals.push((
                            key,
                            u32::try_from(size.max(0)).unwrap_or(u32::MAX),
                        ));
                    }
                    tx.execute("DELETE FROM athumbs WHERE file_id = ?1", params![id])
                        .map_err(|e| e.to_string())?;
                    let deleted = tx
                        .execute("DELETE FROM afiles WHERE id = ?1", params![id])
                        .map_err(|e| e.to_string())?;
                    outcome.deleted += deleted;
                }
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        crate::t_scan_timing::add_unified_phase(
            crate::t_scan_timing::UnifiedPhase::Commit,
            u64::try_from(commit_started.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        crate::t_scan_timing::add_unified_files(batch_len);
        for (key, size) in thumb_removals {
            crate::t_thumb_store::remove(&self.library_id, &key, size);
        }
        for (id, file_path, software, embedded_text) in pending_xmp {
            crate::t_xmp_queue::enqueue(
                &self.library_id,
                id,
                file_path,
                Some(software),
                embedded_text,
            );
        }
        if !outcome.new_files.is_empty()
            || outcome.marked_seen > 0
            || outcome.renamed > 0
            || outcome.deleted > 0
        {
            bump_catalog_revision();
        }
        Ok(outcome)
    }

    #[allow(dead_code)]
    pub(crate) fn finish(mut self) -> Result<FolderFlushOutcome, String> {
        self.flush_batch()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::t_sqlite::scan_test_support::Catalog;

    fn new_file(folder_id: i64, name: &str, size: i64) -> AFile {
        AFile {
            folder_id,
            name: name.to_string(),
            size,
            file_type: Some(1),
            e_orientation: Some(1),
            rating: Some(0),
            culling_flag: Some(0),
            last_scan_time: Some(1234),
            album_visible: true,
            ..Default::default()
        }
    }

    #[test]
    fn snapshot_matches_full_rows_and_has_inode_index() {
        let fixture = Catalog::new();
        let (_album, folder) = fixture.album("photos", true);
        let folder_id = folder.id.unwrap();
        let conn = open_conn().unwrap();
        let rows = [
            ("a.jpg", Some(11_i64), 100_i64, 1000_i64, 1_i64),
            ("b.mp4", Some(22_i64), 200_i64, 2000_i64, 2_i64),
            ("c.jpg", None, 300_i64, 3000_i64, 1_i64),
        ];
        for (index, (name, inode, size, modified_at, file_type)) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO afiles(folder_id,name,size,modified_at,last_scan_time,inode,file_type,\
                 e_orientation,metadata_pending,cloud_only,width,height)\
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    folder_id,
                    name,
                    size,
                    modified_at,
                    10 + index as i64,
                    inode,
                    file_type,
                    6,
                    index == 1,
                    index == 2,
                    640,
                    480
                ],
            )
            .unwrap();
        }
        let snapshot = load_folder_snapshot(&conn, folder_id).unwrap();
        let full_rows = AFile::get_files_by_folder_id(folder_id).unwrap();
        assert_eq!(snapshot.rows_by_name.len(), full_rows.len());
        assert_eq!(snapshot.rows_by_inode.len(), 2);
        assert_eq!(snapshot.rows_by_inode.get(&11).unwrap().1, "a.jpg");
        assert_eq!(snapshot.rows_by_inode.get(&22).unwrap().1, "b.mp4");
        for full in full_rows {
            let row = snapshot.rows_by_name.get(&full.name).unwrap();
            assert_eq!(Some(row.id), full.id);
            assert_eq!(row.inode, full.inode);
            assert_eq!(row.size, full.size);
            assert_eq!(Some(row.modified_at), full.modified_at);
            assert_eq!(row.file_type, full.file_type.unwrap_or(0));
            assert_eq!(Some(row.last_scan_time), full.last_scan_time);
            assert_eq!(row.e_orientation, full.e_orientation.map(i64::from));
            assert_eq!(row.album_visible, full.album_visible);
            assert_eq!(row.metadata_pending, full.metadata_pending);
            assert_eq!(row.cloud_only, full.cloud_only);
            assert_eq!(row.width, i64::from(full.width.unwrap_or(0)));
            assert_eq!(row.height, i64::from(full.height.unwrap_or(0)));
        }
    }

    #[test]
    fn writer_batches_new_unchanged_rename_delete_and_rolls_back_failed_batch() {
        let fixture = Catalog::new();
        let (_album, folder) = fixture.album("photos", true);
        let folder_id = folder.id.unwrap();
        let library_id = crate::t_config::current_library_id().unwrap();
        let mut writer = FolderCatalogWriter::new(library_id).unwrap();

        // 260 inserts cross the 250-row batch boundary.
        let mut inserted = 0;
        for index in 0..260 {
            writer.push(FolderWrite::New(Box::new(new_file(
                folder_id,
                &format!("batch-{index:03}.jpg"),
                10 + index as i64,
            ))));
            if writer.should_flush() {
                let outcome = writer.flush_batch().unwrap();
                inserted += outcome.new_files.len();
                assert_eq!(outcome.new_files.len(), 250);
            }
        }
        let outcome = writer.flush_batch().unwrap();
        inserted += outcome.new_files.len();
        assert_eq!(inserted, 260);
        let conn = open_conn().unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM afiles WHERE folder_id=?1 AND name LIKE 'batch-%'",
                [folder_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 260);
        let existing_id: i64 = conn
            .query_row(
                "SELECT id FROM afiles WHERE folder_id=?1 AND name='batch-000.jpg'",
                [folder_id],
                |row| row.get(0),
            )
            .unwrap();
        drop(conn);

        // Duplicate path is ignored and only marks the winning row seen.
        let mut duplicate = new_file(folder_id, "batch-000.jpg", 999);
        duplicate.last_scan_time = Some(4321);
        writer.push(FolderWrite::New(Box::new(duplicate)));
        let outcome = writer.flush_batch().unwrap();
        assert!(outcome.new_files.is_empty());
        let conn = open_conn().unwrap();
        let (dup_count, scan_time, size): (i64, i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), MAX(last_scan_time), MAX(size) FROM afiles
                 WHERE folder_id=?1 AND name='batch-000.jpg'",
                [folder_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(dup_count, 1);
        assert_eq!(scan_time, 4321);
        assert_eq!(size, 10);
        drop(conn);

        // Same-inode rename and unchanged mark-seen reuse batched transactions.
        writer.push(FolderWrite::Rename {
            id: existing_id,
            file_path: "D:/photos/renamed.jpg".to_string(),
            last_scan_time: 5000,
        });
        let outcome = writer.flush_batch().unwrap();
        assert_eq!(outcome.renamed, 1);
        writer.push(FolderWrite::ExistingUnchanged {
            id: existing_id,
            last_scan_time: 6000,
            inode: None,
        });
        let outcome = writer.flush_batch().unwrap();
        assert_eq!(outcome.marked_seen, 1);

        // A failing batch must roll back all of its writes (including earlier
        // valid inserts) while leaving already committed batches intact.
        writer.push(FolderWrite::New(Box::new(new_file(
            folder_id,
            "rolled-back.jpg",
            1,
        ))));
        let invalid = new_file(-999_999, "invalid-folder.jpg", 1);
        writer.push(FolderWrite::New(Box::new(invalid)));
        assert!(writer.flush_batch().is_err());
        let conn = open_conn().unwrap();
        let (renamed_name, renamed_scan, rolled_back): (String, i64, i64) = conn
            .query_row(
                "SELECT (SELECT name FROM afiles WHERE id=?1),
                        (SELECT last_scan_time FROM afiles WHERE id=?1),
                        (SELECT COUNT(*) FROM afiles WHERE folder_id=?2 AND name='rolled-back.jpg')",
                params![existing_id, folder_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(renamed_name, "renamed.jpg");
        assert_eq!(renamed_scan, 6000);
        assert_eq!(rolled_back, 0);
        drop(conn);

        // Retrying the same batch succeeds without duplicating rows.
        writer.push(FolderWrite::New(Box::new(new_file(
            folder_id,
            "rolled-back.jpg",
            1,
        ))));
        let outcome = writer.flush_batch().unwrap();
        assert_eq!(outcome.new_files.len(), 1);

        // Deleted rows are removed in the same transaction batch.
        writer.push(FolderWrite::Delete { id: existing_id });
        let outcome = writer.flush_batch().unwrap();
        assert_eq!(outcome.deleted, 1);
        let conn = open_conn().unwrap();
        let (final_count, deleted_left, retried): (i64, i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM afiles WHERE folder_id=?1),
                        (SELECT COUNT(*) FROM afiles WHERE id=?2),
                        (SELECT COUNT(*) FROM afiles WHERE folder_id=?1 AND name='rolled-back.jpg')",
                params![folder_id, existing_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(final_count, 260);
        assert_eq!(deleted_left, 0);
        assert_eq!(retried, 1);
    }

    #[test]
    fn thumb_file_info_batch_matches_full_query_and_ignores_missing() {
        let fixture = Catalog::new();
        let (_album, folder) = fixture.album("photos", true);
        let folder_id = folder.id.unwrap();
        let conn = open_conn().unwrap();
        conn.execute(
            "INSERT INTO afiles(folder_id,name,size,file_type,e_orientation) VALUES(?1,'a.jpg',10,1,6)",
            params![folder_id],
        )
        .unwrap();
        let id1 = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO afiles(folder_id,name,size,file_type,e_orientation) VALUES(?1,'b.mp4',20,2,3)",
            params![folder_id],
        )
        .unwrap();
        let id2 = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO afiles(folder_id,name,size,file_type) VALUES(?1,'c.jpg',30,1)",
            params![folder_id],
        )
        .unwrap();
        let id3 = conn.last_insert_rowid();
        drop(conn);

        let infos = AFile::get_thumb_file_info_batch(&[id1, id2, id3, 999_999]).unwrap();
        assert_eq!(infos.len(), 3);
        for id in [id1, id2, id3] {
            let full = AFile::get_file_info(id).unwrap().unwrap();
            assert_eq!(infos[&id].file_path, full.file_path.unwrap());
            assert_eq!(infos[&id].file_type, full.file_type.unwrap());
            assert_eq!(
                infos[&id].e_orientation,
                i64::from(full.e_orientation.unwrap_or(1))
            );
        }
        assert_eq!(infos[&id1].e_orientation, 6);
        assert_eq!(infos[&id2].file_type, 2);
        assert_eq!(infos[&id3].e_orientation, 1);
        assert!(AFile::get_thumb_file_info_batch(&[]).unwrap().is_empty());
        assert!(AFile::get_thumb_file_info_batch(&[0, -5]).unwrap().is_empty());
    }
}


