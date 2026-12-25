/**
 * SQLite database operations.
 * project: Lap
 * author:  julyx10
 * date:    2024-08-08
 */
use crate::t_ai;
use crate::t_ai_png;
use crate::t_config;
use crate::t_common;
use crate::t_image;
use crate::t_lens;
use crate::t_libraw;
use crate::t_storage;
use crate::t_utils;
use crate::t_video;
use crate::t_raw_display::RawDisplayOptions;
use crate::metadata::schema::CaptureField;

use base64::{Engine, engine::general_purpose};
use chrono::{Datelike, TimeZone};
use exif::{In, Tag, Value};
use image::{GenericImageView, ImageFormat};
use rusqlite::{Connection, OptionalExtension, Result, ToSql, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::ops::{Deref, DerefMut};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{Emitter, State};
use tokio::sync::Semaphore;
use walkdir::WalkDir;

// The camera/lens/location facets now live with the other read-only queries in
// `t_sqlite_query`, but their public paths stay the same for every caller.
pub use crate::t_sqlite_query::{ACamera, AGpsMapPoint, ALens, ALocation};

type FileFlagsEntry = (i64, bool, bool, bool);

// Person and face queries, split out to keep this file navigable. The types move
// with their `impl` blocks and are re-exported, so every call path is unchanged.
mod person;
pub(crate) use person::is_generated_person_name;
pub use person::{ClusterSnapshot, Face, Person, PersonMergeOutcome, PersonPage, PersonPageRequest, UnassignedFaceInfo};

// Album queries, split out for the same reason; the type stays here.
mod album;

// File queries and mutations, moved out to keep this module navigable (S11).
mod file;

static THUMB_GENERATION_LOCKS: OnceLock<ThumbGenerationLocks> = OnceLock::new();
static THUMB_BACKGROUND_TASKS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static THUMB_BACKGROUND_GENERATION_PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();
/// File ids whose "deferred merge did not clear the flag" warning was already
/// written by this process.
///
/// The clear runs once per merged file, so a row whose flag can never be
/// cleared would otherwise warn on every scan and every start. The cap stops a
/// broken library from filling the 2 MiB log with the same message.
static METADATA_PENDING_WARNED: Mutex<Vec<i64>> = Mutex::new(Vec::new());
const METADATA_PENDING_WARN_LIMIT: usize = 1024;

fn take_metadata_pending_warning_slot(file_id: i64) -> bool {
    take_metadata_pending_warning_slot_with_limit(file_id, METADATA_PENDING_WARN_LIMIT)
}

fn take_metadata_pending_warning_slot_with_limit(file_id: i64, limit: usize) -> bool {
    let Ok(mut warned) = METADATA_PENDING_WARNED.lock() else {
        return false;
    };
    if warned.contains(&file_id) || warned.len() >= limit {
        return false;
    }
    warned.push(file_id);
    true
}
/// Adaptive concurrency for background thumbnail generation.
/// Auto mode scales with CPU cores (keeping headroom for the UI thread) and
/// caps so very large machines do not decode dozens of images at once.
fn background_thumb_generation_limit() -> usize {
    let cores = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get);
    cores.saturating_sub(2).clamp(2, 16)
}

pub(crate) fn subtree_like_pattern(path: &str) -> String {
    let separator = std::path::MAIN_SEPARATOR;
    let prefix = path.trim_end_matches(separator);
    let prefix = if prefix.is_empty() {
        separator.to_string()
    } else {
        format!("{prefix}{separator}")
    };
    format!("{}%", prefix.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
}

fn populate_selected_file_ids(
    tx: &rusqlite::Transaction<'_>,
    file_ids: &[i64],
) -> Result<(), String> {
    for chunk in file_ids.chunks(500) {
        let placeholders = std::iter::repeat_n("(?)", chunk.len()).collect::<Vec<_>>().join(",");
        tx.execute(
            &format!("INSERT OR IGNORE INTO selected_file_ids (id) VALUES {placeholders}"),
            params_from_iter(chunk.iter()),
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

struct RefreshFailure {
    version: String,
    message: String,
    warning: bool,
    at: std::time::Instant,
}
static REFRESH_FAILURES: OnceLock<Mutex<HashMap<String, RefreshFailure>>> = OnceLock::new();
fn recent_refresh_failure(key: &str, version: &str) -> Option<(String, bool)> {
    let mut failures = REFRESH_FAILURES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()?;
    if let Some(failure) = failures.get(key) {
        if failure.version == version && failure.at.elapsed() < Duration::from_secs(30) {
            return Some((failure.message.clone(), failure.warning));
        }
    }
    failures.remove(key);
    None
}
pub(crate) fn has_recent_xmp_import_failure(file_id: i64, path: &str) -> bool {
    recent_refresh_failure(&refresh_failure_key("metadata", file_id), &metadata_failure_version(path))
        .is_some_and(|(message, warning)| warning && message.starts_with("XMP import failed:"))
}

fn remember_refresh_failure(key: String, version: String, message: String, warning: bool) {
    if let Ok(mut failures) = REFRESH_FAILURES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    {
        failures.retain(|_, f| f.at.elapsed() < Duration::from_secs(30));
        if failures.len() >= 1024 {
            if let Some(oldest) = failures
                .iter()
                .min_by_key(|(_, f)| f.at)
                .map(|(key, _)| key.clone())
            {
                failures.remove(&oldest);
            }
        }
        failures.insert(
            key,
            RefreshFailure {
                version,
                message,
                warning,
                at: std::time::Instant::now(),
            },
        );
    }
}
fn refresh_failure_key(kind: &str, file_id: i64) -> String {
    format!(
        "{kind}:{}:{file_id}",
        t_config::current_library_id().unwrap_or_default()
    )
}
fn source_version(path: &str) -> String {
    format!(
        "{path}:{:?}",
        fs::metadata(path)
            .ok()
            .map(|m| (m.len(), m.modified().ok()))
    )
}
fn metadata_failure_version(path: &str) -> String {
    let sidecar = if crate::metadata::xmp::is_xmp_import_enabled() {
        crate::metadata::xmp::find_xmp_sidecar(Path::new(path))
    } else {
        None
    };
    format!(
        "{}:{:?}",
        source_version(path),
        sidecar
            .as_ref()
            .map(|p| source_version(&p.to_string_lossy()))
    )
}

struct ThumbGenerationLocks {
    active: Mutex<HashSet<String>>,
    available: Condvar,
}

fn thumb_generation_locks() -> &'static ThumbGenerationLocks {
    THUMB_GENERATION_LOCKS.get_or_init(|| ThumbGenerationLocks {
        active: Mutex::new(HashSet::new()),
        available: Condvar::new(),
    })
}

fn thumb_background_tasks() -> &'static Mutex<HashSet<String>> {
    THUMB_BACKGROUND_TASKS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) fn thumb_background_generation_permits() -> Arc<Semaphore> {
    THUMB_BACKGROUND_GENERATION_PERMITS
        .get_or_init(|| Arc::new(Semaphore::new(background_thumb_generation_limit())))
        .clone()
}

pub fn has_active_thumb_background_tasks() -> bool {
    thumb_background_tasks()
        .lock()
        .is_ok_and(|tasks| !tasks.is_empty())
}

struct ThumbGenerationGuard {
    key: String,
}

impl Drop for ThumbGenerationGuard {
    fn drop(&mut self) {
        let locks = thumb_generation_locks();
        let mut active = locks.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        active.remove(&self.key);
        locks.available.notify_all();
    }
}

/// Face Bounding Box struct (matching JSON storage)
#[derive(Debug, Deserialize)]
struct FaceBBox {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

/// Define the Album struct
#[derive(Debug, Serialize, Deserialize)]
pub struct Album {
    pub id: Option<i64>, // unique id (autoincrement by db)

    // album basic info
    pub name: String,             // album name (default is folder name)
    pub path: String,             // folder path
    pub created_at: Option<i64>,  // folder create time
    pub modified_at: Option<i64>, // folder modified time

    // extra info
    pub display_order_id: Option<i64>, // display order id
    pub cover_file_id: Option<i64>,    // album cover file id
    pub description: Option<String>,   // album description
    pub indexed: Option<u64>,          // indexed files count
    pub total: Option<u64>,            // total files count
    pub skipped_count: Option<u64>, // unsupported files from the last complete scan
    pub skipped_size: Option<u64>,  // total size of unsupported files
    pub failed_count: Option<u64>,  // unreadable files from the last complete scan
    pub failed_size: Option<u64>,   // total size of unreadable files
    pub merged_count: Option<u64>,  // companions merged into logical items
    pub merged_size: Option<u64>,   // total size of merged companions
    pub last_scan_time: Option<i64>,   // last scan time
    #[serde(default = "default_album_accessible")]
    pub is_accessible: bool,
    pub file_types: i64, // 1=photos, 2=videos, 4=RAW
    pub small_image_filter: i64,
    pub excluded_folders: Vec<String>,
}

fn default_album_visible() -> bool {
    true
}

fn default_album_accessible() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumDisplayOrder {
    pub id: i64,
    pub display_order: i64,
}

pub(crate) struct RelinkCatalog {
    pub files: u64,
    pub folders: u64,
    pub size: u64,
    pub unmatched: u64,
    pub entries: HashMap<PathBuf, Vec<u64>>,
}


/// Define the album's folder struct
#[derive(Debug, Serialize, Deserialize)]
pub struct AFolder {
    pub id: Option<i64>, // unique id (autoincrement by db)
    pub album_id: i64,   // album id (from albums table)

    // folder basic info
    pub name: String,             // folder name
    pub path: String,             // folder path
    pub created_at: Option<i64>,  // folder create time
    pub modified_at: Option<i64>, // folder modified time

    // extra info
    pub is_favorite: Option<bool>,             // is favorite
    pub is_excluded_from_search: Option<bool>, // exclude folder and children from search
    pub file_count: Option<i64>,               // file count (populated by get_favorite_folders)
    pub has_subfolders: Option<bool>,          // cached direct-subfolder state
    #[serde(default)]
    pub is_unscanned: bool,                    // computed for sidebar records, not a DB column
}

#[derive(Debug, Clone)]
pub struct FolderSubfolderState {
    pub path: String,
    pub created_at: Option<i64>,
    pub modified_at: Option<i64>,
    pub inode: Option<i64>,
    pub has_subfolders: bool,
}

impl FolderSubfolderState {
    pub fn get_many(paths: &[String]) -> Result<HashMap<String, Self>, String> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let mut states = HashMap::new();
        let conn = open_conn()?;

        // Keep each query below SQLite's bound-parameter limit.
        for path_chunk in paths.chunks(500) {
            let placeholders = vec!["?"; path_chunk.len()].join(", ");
            let query = format!(
                "SELECT path, modified_at, has_subfolders
                FROM afolders
                WHERE path IN ({placeholders})
                  AND has_subfolders IS NOT NULL"
            );
            let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(path_chunk.iter()), |row| {
                    Ok(Self {
                        path: row.get(0)?,
                        created_at: None,
                        modified_at: row.get(1)?,
                        inode: None,
                        has_subfolders: row.get::<_, i64>(2)? != 0,
                    })
                })
                .map_err(|e| e.to_string())?;
            for state in rows {
                let state = state.map_err(|e| e.to_string())?;
                states.insert(state.path.clone(), state);
            }
        }

        Ok(states)
    }

    /// Persist state after the directory has been fully scanned.  Do not use
    /// this for sidebar probes: advancing `modified_at` before file sync would
    /// make the incremental scanner miss external file changes.
    pub fn update_after_scan(album_id: i64, states: &[Self]) -> Result<(), String> {
        if states.is_empty() {
            return Ok(());
        }
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "UPDATE afolders
                    SET modified_at = ?1, has_subfolders = ?2
                    WHERE album_id = ?3 AND path = ?4",
                )
                .map_err(|e| e.to_string())?;
            for state in states {
                stmt.execute(params![
                    state.modified_at,
                    i64::from(state.has_subfolders),
                    album_id,
                    state.path,
                ])
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Update only the cached tree shape after a folder-only refresh.  The
    /// directory mtime must remain untouched so a later file sync can still
    /// detect external file changes.
    pub fn update_subfolder_flags(
        album_id: i64,
        states: &[(String, bool)],
    ) -> Result<(), String> {
        if states.is_empty() {
            return Ok(());
        }
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "UPDATE afolders
                    SET has_subfolders = ?1
                    WHERE album_id = ?2 AND path = ?3",
                )
                .map_err(|e| e.to_string())?;
            for (path, has_subfolders) in states {
                stmt.execute(params![i64::from(*has_subfolders), album_id, path])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }
}

impl AFolder {
    pub fn migrate_path_by_inode(
        album_id: i64,
        path: &str,
        inode: Option<i64>,
    ) -> Result<Option<String>, String> {
        let Some(inode) = inode.filter(|inode| *inode != 0) else {
            return Ok(None);
        };
        let mut conn = open_conn()?;
        let old_path = conn
            .query_row(
                "SELECT path FROM afolders WHERE album_id = ?1 AND inode = ?2 AND path <> ?3",
                params![album_id, inode, path],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        match old_path {
            Some(old_path) if old_path != path => {
                Self::apply_path_migrations(
                    &mut conn,
                    album_id,
                    vec![(old_path.clone(), path.to_string())],
                )?;
                Ok(Some(old_path))
            }
            _ => Ok(None),
        }
    }

    fn apply_path_migrations(
        conn: &mut Connection,
        album_id: i64,
        moves: Vec<(String, String)>,
    ) -> Result<(), String> {
        if moves.is_empty() {
            return Ok(());
        }

        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut temporary_moves = moves
            .iter()
            .enumerate()
            .map(|(index, (old_path, new_path))| {
                (old_path, new_path, format!("{old_path}.__lap_move_{album_id}_{index}"))
            })
            .collect::<Vec<_>>();
        // Apply outer destination paths first so a folder moved into another
        // concurrently moved folder is not removed as stale destination data.
        temporary_moves.sort_by_key(|(_, new_path, _)| new_path.len());
        for (old_path, _, temporary_path) in &temporary_moves {
            tx.execute(
                "UPDATE afolders
                 SET path = CONCAT(?2, SUBSTRING(path, LENGTH(?1) + 1))
                 WHERE album_id = ?3
                   AND (path = ?1 OR SUBSTR(path, 1, LENGTH(?1) + 1) = ?1 || ?4)",
                params![
                    old_path,
                    temporary_path,
                    album_id,
                    std::path::MAIN_SEPARATOR.to_string(),
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        for (_, new_path, temporary_path) in &temporary_moves {
            tx.execute(
                "DELETE FROM afolders
                 WHERE album_id = ?1
                   AND (path = ?2 OR SUBSTR(path, 1, LENGTH(?2) + 1) = ?2 || ?3)",
                params![album_id, new_path, std::path::MAIN_SEPARATOR.to_string()],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "UPDATE afolders
                 SET path = CONCAT(?2, SUBSTRING(path, LENGTH(?1) + 1)),
                     name = CASE WHEN path = ?1 THEN ?3 ELSE name END
                 WHERE album_id = ?4
                   AND (path = ?1 OR SUBSTR(path, 1, LENGTH(?1) + 1) = ?1 || ?5)",
                params![
                    temporary_path,
                    new_path,
                    t_utils::get_file_name(new_path),
                    album_id,
                    std::path::MAIN_SEPARATOR.to_string(),
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        for (old_path, new_path) in &moves {
            tx.execute("UPDATE albums SET path=?3 WHERE id=?1 AND path=?2", params![album_id, old_path, new_path]).map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Persist every directory observed during a complete album traversal.
    /// This makes the folder tree and mtime sync cover empty directories too,
    /// without adding another filesystem traversal.
    pub fn ensure_subfolder_states(
        album_id: i64,
        states: &[FolderSubfolderState],
    ) -> Result<(), String> {
        if states.is_empty() {
            return Ok(());
        }
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO afolders (
                        album_id, name, path, created_at, modified_at,
                        is_favorite, is_excluded_from_search, has_subfolders, inode
                    )
                    VALUES (?1, ?2, ?3, ?4, ?5, NULL, 0, ?6, ?7)",
                )
                .map_err(|e| e.to_string())?;
            let mut update = tx
                .prepare(
                    "UPDATE afolders
                    SET modified_at = ?1, has_subfolders = ?2, inode = ?3
                    WHERE album_id = ?4 AND path = ?5",
                )
                .map_err(|e| e.to_string())?;
            for state in states {
                let updated = update
                    .execute(params![
                        state.modified_at,
                        i64::from(state.has_subfolders),
                        state.inode,
                        album_id,
                        state.path,
                    ])
                    .map_err(|e| e.to_string())?;
                if updated == 0 {
                    insert
                        .execute(params![
                            album_id,
                            t_utils::get_file_name(&state.path),
                            state.path,
                            state.created_at,
                            state.modified_at,
                            i64::from(state.has_subfolders),
                            state.inode,
                        ])
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// create a new folder struct
    fn new(album_id: i64, folder_path: &str) -> Result<Self, String> {
        let file_info = t_utils::FileInfo::new(folder_path)?;
        Ok(Self {
            id: None,
            album_id,
            name: file_info.file_name,
            path: folder_path.to_string(),
            created_at: file_info.created,
            modified_at: Some(0), // force first sync
            is_favorite: None,
            is_excluded_from_search: Some(false),
            file_count: None,
            has_subfolders: None,
            is_unscanned: false,
        })
    }

    /// Function to construct `Self` from a database row
    fn from_row(row: &rusqlite::Row) -> Result<Self, rusqlite::Error> {
        Ok(Self {
            id: Some(row.get(0)?),
            album_id: row.get(1)?,
            name: row.get(2)?,
            path: row.get(3)?,
            created_at: row.get(4)?,
            modified_at: row.get(5)?,
            is_favorite: row.get(6)?,
            is_excluded_from_search: row.get(7)?,
            file_count: None,
            has_subfolders: row.get(8)?,
            is_unscanned: false,
        })
    }

    /// fetch a folder row from db (by path)
    pub fn fetch(folder_path: &str) -> Result<Option<Self>, String> {
        let conn = open_conn()?;
        Self::fetch_with_conn(&conn, folder_path)
    }

    pub fn get_inode(album_id: i64, folder_path: &str) -> Result<Option<i64>, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT inode FROM afolders WHERE album_id = ?1 AND path = ?2",
            params![album_id, folder_path],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn fetch_with_conn(conn: &Connection, folder_path: &str) -> Result<Option<Self>, String> {
        conn.query_row(
            "SELECT id, album_id, name, path, created_at, modified_at, is_favorite, COALESCE(is_excluded_from_search, 0), has_subfolders
            FROM afolders
            WHERE path = ?1",
            params![folder_path],
            Self::from_row,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// fetch a folder row from db (by id)
    pub fn get_by_id(id: i64) -> Result<Option<Self>, String> {
        let conn = open_conn()?;
        let result = conn
            .query_row(
                "SELECT id, album_id, name, path, created_at, modified_at, is_favorite, COALESCE(is_excluded_from_search, 0), has_subfolders
                FROM afolders
                WHERE id = ?1",
                params![id],
                Self::from_row,
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// fetch all folder rows in the current library database
    pub fn get_all() -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, album_id, name, path, created_at, modified_at, is_favorite, COALESCE(is_excluded_from_search, 0), has_subfolders
                FROM afolders",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![], Self::from_row)
            .map_err(|e| e.to_string())?;

        let mut folders = Vec::new();
        for folder in rows {
            folders.push(folder.map_err(|e| e.to_string())?);
        }
        Ok(folders)
    }

    pub fn get_in_album(album_id: i64) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, album_id, name, path, created_at, modified_at, is_favorite,
                    COALESCE(is_excluded_from_search, 0), has_subfolders
             FROM afolders WHERE album_id = ?1"
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([album_id], Self::from_row).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_all_with_scan_state() -> Result<Vec<Self>, String> {
        let mut folders = Self::get_all()?;
        let unvisited = FolderScanState::unvisited_deferred_folders()?;
        for folder in &mut folders {
            folder.is_unscanned = folder.id.is_some_and(|id| unvisited.contains(&id));
        }
        Ok(folders)
    }

    fn insert_with_conn(&self, conn: &Connection) -> Result<usize, String> {
        conn.execute(
            "INSERT INTO afolders (album_id, name, path, created_at, modified_at, is_favorite, is_excluded_from_search, has_subfolders)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                self.album_id, self.name, self.path,
                self.created_at, self.modified_at,
                self.is_favorite, self.is_excluded_from_search, self.has_subfolders
            ],
        )
        .map_err(|e| e.to_string())
    }

    /// insert the folder to db if not exists
    pub fn add_to_db(album_id: i64, folder_path: &str) -> Result<Self, String> {
        let conn = open_conn()?;
        Self::add_to_db_with_conn(&conn, album_id, folder_path)
    }

    pub fn add_to_db_with_conn(
        conn: &Connection,
        album_id: i64,
        folder_path: &str,
    ) -> Result<Self, String> {
        if let Ok(Some(folder)) = Self::fetch_with_conn(conn, folder_path) {
            Self::update_inode_with_conn(conn, album_id, folder_path)?;
            return Ok(folder);
        }
        Self::new(album_id, folder_path)?.insert_with_conn(conn)?;
        Self::update_inode_with_conn(conn, album_id, folder_path)?;
        let new_folder = Self::fetch_with_conn(conn, folder_path)?;
        new_folder.ok_or_else(|| "Inserted folder could not be read back".to_string())
    }

    fn update_inode_with_conn(
        conn: &Connection,
        album_id: i64,
        folder_path: &str,
    ) -> Result<(), String> {
        let inode = t_utils::FileInfo::new(folder_path)
            .ok()
            .map(|info| info.inode.cast_signed())
            .filter(|inode| *inode != 0);
        if let Some(inode) = inode {
            conn.execute(
                "UPDATE afolders SET inode = ?1 WHERE album_id = ?2 AND path = ?3",
                params![inode, album_id, folder_path],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn get_paths_by_album_id(album_id: i64) -> Result<Vec<String>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare("SELECT path FROM afolders WHERE album_id = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![album_id], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        rows.map(|row| row.map_err(|e| e.to_string())).collect()
    }

    /// Remove folders absent from a successful full traversal.  Delete only
    /// missing roots; `delete_folder` removes each root's descendants too.
    pub fn delete_unseen_in_album(
        album_id: i64,
        seen_folders: &[FolderSubfolderState],
    ) -> Result<usize, String> {
        let album = Album::get_album_by_id(album_id)?;
        let seen_paths = seen_folders
            .iter()
            .map(|folder| folder.path.as_str())
            .collect::<HashSet<_>>();
        let missing_paths = Self::get_paths_by_album_id(album_id)?
            .into_iter()
            .filter(|path| !seen_paths.contains(path.as_str()) && !album.excludes_path(Path::new(path)))
            .collect::<Vec<_>>();
        let missing_paths = missing_folder_roots(missing_paths);

        let mut deleted_count = 0;
        for path in missing_paths {
            deleted_count += Self::delete_folder(&path)?;
        }

        Ok(deleted_count)
    }

    /// Remove known direct children of `parent_path` that were not found by a
    /// successful directory read. Descendants are removed together with their
    /// missing direct-child root.
    pub fn delete_unseen_direct_children(
        album_id: i64,
        parent_path: &str,
        seen_paths: &HashSet<String>,
    ) -> Result<usize, String> {
        let album = Album::get_album_by_id(album_id)?;
        let missing_children = Self::get_paths_by_album_id(album_id)?
            .into_iter()
            .filter(|path| {
                Path::new(path).parent() == Some(Path::new(parent_path))
                    && !seen_paths.contains(path)
                    && !album.excludes_path(Path::new(path))
            })
            .collect::<Vec<_>>();

        let folders = Self::get_all()?;
        let mut deleted_count = 0;
        for path in missing_children {
            let descendant_prefix = format!("{}{}", path, std::path::MAIN_SEPARATOR);
            for folder in folders.iter().filter(|folder| {
                folder.album_id == album_id
                    && (folder.path == path || folder.path.starts_with(&descendant_prefix))
            }) {
                if let Some(folder_id) = folder.id {
                    for file in AFile::get_files_by_folder_id(folder_id)? {
                        if let Some(file_id) = file.id {
                            AThumb::delete(file_id)?;
                        }
                    }
                }
            }
            deleted_count += Self::delete_folder(&path)?;
        }
        Ok(deleted_count)
    }

    /// Move a folder subtree by updating its paths and album ID.
    pub fn move_folder(old_path: &str, new_album_id: i64, new_path: &str) -> Result<usize, String> {
        let conn = open_conn()?;
        let result = conn
            .execute(
                "UPDATE afolders
                SET path = CONCAT(?3, SUBSTRING(path, LENGTH(?1) + 1)), album_id = ?2
                WHERE path = ?1 OR path LIKE ?4 ESCAPE '\\'",
                params![
                    old_path,
                    new_album_id,
                    new_path,
                    subtree_like_pattern(old_path),
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// Replace an existing destination folder subtree and move the source
    /// subtree in one transaction.
    pub fn replace_moved_folder(
        old_path: &str,
        new_album_id: i64,
        new_path: &str,
    ) -> Result<usize, String> {
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let destination_pattern = subtree_like_pattern(new_path);

        let destination_folder_ids: Vec<i64> = {
            let mut stmt = tx
                .prepare("SELECT id FROM afolders WHERE path = ?1 OR path LIKE ?2 ESCAPE '\\'")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![new_path, destination_pattern], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            rows.filter_map(std::result::Result::ok).collect()
        };

        let library_id = AFile::current_library_id_for_cleanup();
        let mut thumb_items = Vec::new();
        for folder_id in destination_folder_ids {
            thumb_items.extend(AFile::thumb_store_items_for_folder_ids(&tx, &[folder_id])?);
            tx.execute(
                "DELETE FROM afiles WHERE folder_id = ?1",
                params![folder_id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.execute(
            "DELETE FROM afolders WHERE path = ?1 OR path LIKE ?2 ESCAPE '\\'",
            params![new_path, destination_pattern],
        )
        .map_err(|e| e.to_string())?;

        let result = tx
            .execute(
                "UPDATE afolders
                SET path = CONCAT(?3, SUBSTRING(path, LENGTH(?1) + 1)), album_id = ?2
                WHERE path = ?1 OR path LIKE ?4 ESCAPE '\\'",
                params![
                    old_path,
                    new_album_id,
                    new_path,
                    subtree_like_pattern(old_path),
                ],
            )
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        crate::t_thumb_store::remove_many(&library_id, &thumb_items);
        Ok(result)
    }

    pub fn replace_copied_folder(album_id: i64, folder_path: &str) -> Result<Self, String> {
        let folder = Self::new(album_id, folder_path)?;
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let destination_pattern = subtree_like_pattern(folder_path);

        let destination_folder_ids: Vec<i64> = {
            let mut stmt = tx
                .prepare("SELECT id FROM afolders WHERE path = ?1 OR path LIKE ?2 ESCAPE '\\'")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![folder_path, destination_pattern], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            rows.filter_map(std::result::Result::ok).collect()
        };
        let library_id = AFile::current_library_id_for_cleanup();
        let mut thumb_items = Vec::new();
        for folder_id in destination_folder_ids {
            thumb_items.extend(AFile::thumb_store_items_for_folder_ids(&tx, &[folder_id])?);
            tx.execute(
                "DELETE FROM afiles WHERE folder_id = ?1",
                params![folder_id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.execute(
            "DELETE FROM afolders WHERE path = ?1 OR path LIKE ?2 ESCAPE '\\'",
            params![folder_path, destination_pattern],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO afolders
            (album_id, name, path, created_at, modified_at, is_favorite, is_excluded_from_search)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                folder.album_id,
                folder.name,
                folder.path,
                folder.created_at,
                folder.modified_at,
                folder.is_favorite,
                folder.is_excluded_from_search
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        crate::t_thumb_store::remove_many(&library_id, &thumb_items);
        Self::fetch(folder_path)?
            .ok_or_else(|| format!("Copied folder missing from DB: {folder_path}"))
    }

    /// delete a folder and all its child folders and files from db
    pub fn delete_folder(folder_path: &str) -> Result<usize, String> {
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        // First, get all folder IDs that will be deleted (the folder itself and all children)
        let folder_ids: Vec<i64> = {
            let mut stmt = tx
                .prepare("SELECT id FROM afolders WHERE path = ?1 OR path LIKE ?2 ESCAPE '\\'")
                .map_err(|e| e.to_string())?;

            let path_pattern = subtree_like_pattern(folder_path);
            let rows = stmt
                .query_map(params![folder_path, path_pattern], |row| row.get(0))
                .map_err(|e| e.to_string())?;

            rows.filter_map(std::result::Result::ok).collect()
        };

        // Delete all files in those folders
        let library_id = AFile::current_library_id_for_cleanup();
        let thumb_items = AFile::thumb_store_items_for_folder_ids(&tx, &folder_ids)?;
        for folder_id in &folder_ids {
            tx.execute(
                "DELETE FROM afiles WHERE folder_id = ?1",
                params![folder_id],
            )
            .map_err(|e| e.to_string())?;
        }

        // Delete the folders (the folder and all its children)
        let path_pattern = subtree_like_pattern(folder_path);
        let result = tx
            .execute(
                "DELETE FROM afolders WHERE path = ?1 OR path LIKE ?2 ESCAPE '\\'",
                params![folder_path, path_pattern],
            )
            .map_err(|e| e.to_string())?;

        tx.commit().map_err(|e| e.to_string())?;
        crate::t_thumb_store::remove_many(&library_id, &thumb_items);
        Ok(result)
    }

    // update a column value
    pub fn update_column(
        id: i64,
        column: &str,
        value: &dyn rusqlite::ToSql,
    ) -> Result<usize, String> {
        let conn = open_conn()?;
        let query = update_column_statement("afolders", column)?;
        let result = conn
            .execute(&query, params![value, id])
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    // get a folder's is_favorite status
    pub fn get_is_favorite(folder_path: &str) -> Result<Option<bool>, String> {
        let conn = open_conn()?;
        let result = conn
            .query_row(
                "SELECT is_favorite FROM afolders WHERE path = ?1",
                params![folder_path],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    pub fn get_flags_many(paths: &[String]) -> Result<HashMap<String, FileFlagsEntry>, String> {
        let mut flags = HashMap::new();
        if paths.is_empty() {
            return Ok(flags);
        }
        let conn = open_conn()?;
        for path_chunk in paths.chunks(500) {
            let placeholders = vec!["?"; path_chunk.len()].join(", ");
            let query = format!(
                "SELECT path, id, COALESCE(is_favorite, 0), COALESCE(is_excluded_from_search, 0),
                    EXISTS(SELECT 1 FROM folder_scan_state s
                        WHERE s.folder_id = afolders.id AND s.scanner = '{}')
                FROM afolders WHERE path IN ({})",
                FolderScanState::DIRECTORY_CONTENTS, placeholders
            );
            let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(path_chunk.iter()), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)? != 0, row.get::<_, i64>(3)? != 0, row.get::<_, bool>(4)?))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (path, id, favorite, excluded, scanned) = row.map_err(|e| e.to_string())?;
                flags.insert(path, (id, favorite, excluded, scanned));
            }
        }
        Ok(flags)
    }

    // get a folder's is_excluded_from_search status
    pub fn get_is_excluded_from_search(folder_path: &str) -> Result<Option<bool>, String> {
        let conn = open_conn()?;
        let result = conn
            .query_row(
                "SELECT COALESCE(is_excluded_from_search, 0) FROM afolders WHERE path = ?1",
                params![folder_path],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    // get all favorite folders
    pub fn get_favorite_folders() -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let sep = std::path::MAIN_SEPARATOR_STR.replace('\'', "''");

        let query = format!(
            "SELECT af.id, af.album_id, af.name, af.path, af.created_at, af.modified_at, af.is_favorite,
                EXISTS (
                    SELECT 1 FROM afolders xf
                    WHERE COALESCE(xf.is_excluded_from_search, 0) = 1
                    AND xf.album_id = af.album_id
                    AND (
                        a.path = xf.path
                        OR instr(a.path, xf.path || '{sep}') = 1
                    )
                ),
                (SELECT COUNT(*) FROM afiles f
                 WHERE f.folder_id = a.id AND f.id NOT IN (
                    SELECT live_photo_video_id FROM afiles WHERE live_photo_video_id IS NOT NULL
                 ))
            FROM afolders a
            WHERE a.is_favorite = 1
            ORDER BY a.name"
        );

        let mut stmt = conn.prepare(query.as_str()).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![], |row| {
                Ok(Self {
                    id: Some(row.get(0)?),
                    album_id: row.get(1)?,
                    name: row.get(2)?,
                    path: row.get(3)?,
                    created_at: row.get(4)?,
                    modified_at: row.get(5)?,
                    is_favorite: row.get(6)?,
                    is_excluded_from_search: row.get(7)?,
                    file_count: row.get(8)?,
                    has_subfolders: None,
                    is_unscanned: false,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut folders = Vec::new();
        for folder in rows {
            folders.push(folder.map_err(|e| e.to_string())?);
        }

        Ok(folders)
    }
}

fn missing_folder_roots(mut missing_paths: Vec<String>) -> Vec<String> {
    missing_paths.sort_by_key(std::string::String::len);
    let mut roots = Vec::new();
    for path in missing_paths {
        if roots
            .iter()
            .any(|root: &String| {
                Path::new(&path)
                    .strip_prefix(root)
                    .ok()
                    .is_some_and(|relative| !relative.as_os_str().is_empty())
            })
        {
            continue;
        }
        roots.push(path);
    }
    roots
}

#[derive(Default, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderScanCounts {
    pub skipped_count: u64,
    pub skipped_size: u64,
    pub failed_count: u64,
    pub failed_size: u64,
}

pub struct FolderScanState;

impl FolderScanState {
    pub const DIRECTORY_CONTENTS: &'static str = "directory_contents";
    // For directory_contents, any row means a scan was attempted. This value is
    // the persisted format tag, not a rescan trigger; only -1 requests legacy totals.
    pub const DIRECTORY_CONTENTS_VERSION: i64 = 2;
    // Migration-only sentinel; newly discovered directories never receive it.
    pub const LEGACY_DIRECTORY_COUNTS: i64 = -1;

    pub fn save_counts<'a>(counts: impl IntoIterator<Item = (i64, &'a FolderScanCounts)>) -> Result<(), String> {
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO folder_scan_state
                    (folder_id, scanner, version, updated_at, skipped_count, skipped_size, failed_count, failed_size)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(folder_id, scanner) DO UPDATE SET
                    version = excluded.version, updated_at = excluded.updated_at,
                    skipped_count = excluded.skipped_count, skipped_size = excluded.skipped_size,
                    failed_count = excluded.failed_count, failed_size = excluded.failed_size
                 WHERE version != excluded.version OR skipped_count != excluded.skipped_count
                    OR skipped_size != excluded.skipped_size OR failed_count != excluded.failed_count
                    OR failed_size != excluded.failed_size"
            ).map_err(|e| e.to_string())?;
            for (folder, counts) in counts {
                stmt.execute(params![folder, Self::DIRECTORY_CONTENTS,
                    Self::DIRECTORY_CONTENTS_VERSION,
                    chrono::Utc::now().timestamp_millis(), counts.skipped_count, counts.skipped_size,
                    counts.failed_count, counts.failed_size]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn album_counts(album_id: i64) -> Result<FolderScanCounts, String> {
        let conn = open_conn()?;
        // Choose history once while original directories still need backfill.
        let query = format!(
            "SELECT COALESCE(MIN(s.version),0)=?3 AND COALESCE(c.last_scan_time,0)>0,
                    COALESCE(c.skipped_count,0), COALESCE(c.skipped_size,0),
                    COALESCE(c.failed_count,0), COALESCE(c.failed_size,0),
                    COALESCE(SUM(s.skipped_count),0), COALESCE(SUM(s.skipped_size),0),
                    COALESCE(SUM(s.failed_count),0), COALESCE(SUM(s.failed_size),0)
             FROM afolders b JOIN albums c ON c.id=b.album_id
             LEFT JOIN folder_scan_state s ON s.folder_id=b.id AND s.scanner=?2
             WHERE b.album_id=?1 AND {} AND NOT ({})",
            AFile::search_exclusion_condition("b"), AFile::album_folder_excluded_predicate("b", "c"),
        );
        conn.query_row(&query, params![album_id, Self::DIRECTORY_CONTENTS, Self::LEGACY_DIRECTORY_COUNTS], |row| {
            let start = if row.get::<_, bool>(0)? { 1 } else { 5 };
            Ok(FolderScanCounts {
                skipped_count: row.get(start)?, skipped_size: row.get(start + 1)?,
                failed_count: row.get(start + 2)?, failed_size: row.get(start + 3)?,
            })
        }).map_err(|e| e.to_string())
    }

    pub const DEFERRED_ALBUM: &'static str = "deferred_album";

    pub fn defer_album(album_id: i64, path: &str) -> Result<(), String> {
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let folder = AFolder::add_to_db_with_conn(&tx, album_id, path)?;
        tx.execute(
            "INSERT INTO folder_scan_state (folder_id, scanner, version, updated_at)
             VALUES (?1, ?2, 1, ?3)",
            params![folder.id.ok_or("New folder has no id")?, Self::DEFERRED_ALBUM,
                chrono::Utc::now().timestamp_millis()],
        ).map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }

    /// A deferred album stays on demand until its first complete album scan.
    pub fn deferred_albums() -> Result<HashSet<i64>, String> {
        let conn = open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT a.id FROM albums a
             JOIN afolders f ON f.album_id = a.id
             JOIN folder_scan_state s ON s.folder_id = f.id
             WHERE s.scanner = ?1 AND s.version = 1 AND COALESCE(a.last_scan_time, 0) = 0"
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([Self::DEFERRED_ALBUM], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashSet<_>, _>>().map_err(|e| e.to_string())
    }

    /// Only unvisited directories in deferred albums; never materialize other albums' folders.
    pub fn unvisited_deferred_folders() -> Result<HashSet<i64>, String> {
        let conn = open_conn()?;
        let mut stmt = conn.prepare(
            "SELECT f.id FROM afolders f
             WHERE f.album_id IN (
                 SELECT root.album_id FROM folder_scan_state marker
                 JOIN afolders root ON root.id=marker.folder_id
                 JOIN albums a ON a.id=root.album_id
                 WHERE marker.scanner=?1 AND marker.version=1 AND COALESCE(a.last_scan_time,0)=0
             ) AND NOT EXISTS (
                 SELECT 1 FROM folder_scan_state s WHERE s.folder_id=f.id AND s.scanner=?2
             )"
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![Self::DEFERRED_ALBUM, Self::DIRECTORY_CONTENTS], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashSet<_>, _>>().map_err(|e| e.to_string())
    }

    /// None means never scanned. Failures are retried on filesystem changes or explicit refresh.
    pub fn directory_scan_failed(folder_id: i64) -> Result<Option<bool>, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT failed_count > 0 FROM folder_scan_state WHERE folder_id=?1 AND scanner=?2",
            params![folder_id, Self::DIRECTORY_CONTENTS], |row| row.get(0),
        ).optional().map_err(|e| e.to_string())
    }

    pub const LIVE_PHOTO_PAIRING: &'static str = "live_photo_pairing";
    pub const LIVE_PHOTO_PAIRING_VERSION: i64 = 5;

    pub fn folders_needing_version(scanner: &str, version: i64) -> Result<HashSet<i64>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT f.id
                 FROM afolders f
                 LEFT JOIN folder_scan_state state
                   ON state.folder_id = f.id AND state.scanner = ?1
                 WHERE COALESCE(state.version, 0) < ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![scanner, version], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashSet<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn needs_version(folder_id: i64, scanner: &str, version: i64) -> Result<bool, String> {
        let conn = open_conn()?;
        let current = conn
            .query_row(
                "SELECT version FROM folder_scan_state WHERE folder_id = ?1 AND scanner = ?2",
                params![folder_id, scanner],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .unwrap_or(0);
        Ok(current < version)
    }

    pub fn mark_completed(folder_id: i64, scanner: &str, version: i64) -> Result<(), String> {
        let conn = open_conn()?;
        conn.execute(
            "INSERT INTO folder_scan_state (folder_id, scanner, version, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(folder_id, scanner) DO UPDATE SET
               version = excluded.version,
               updated_at = excluded.updated_at",
            params![
                folder_id,
                scanner,
                version,
                chrono::Utc::now().timestamp_millis()
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Per-directory progress for an interrupted full album scan.
///
/// A complete scan writes one row after each directory finishes and clears the
/// rows when the whole traversal succeeds. A resumed scan skips directories
/// whose mtime still matches the saved value.
pub struct AlbumScanCheckpoint;

impl AlbumScanCheckpoint {
    pub fn load(album_id: i64) -> Result<HashMap<String, i64>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare("SELECT folder_path, modified_at FROM album_scan_checkpoints WHERE album_id = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([album_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut completed = HashMap::new();
        for row in rows {
            let (path, modified_at) = row.map_err(|e| e.to_string())?;
            completed.insert(path, modified_at);
        }
        Ok(completed)
    }

    pub fn mark(album_id: i64, folder_path: &str, modified_at: i64) -> Result<(), String> {
        let conn = open_conn()?;
        conn.execute(
            "INSERT INTO album_scan_checkpoints (album_id, folder_path, modified_at, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(album_id, folder_path) DO UPDATE SET
                modified_at = excluded.modified_at,
                updated_at = excluded.updated_at",
            params![album_id, folder_path, modified_at, chrono::Utc::now().timestamp_millis()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn clear(album_id: i64) -> Result<(), String> {
        let conn = open_conn()?;
        conn.execute("DELETE FROM album_scan_checkpoints WHERE album_id = ?1", params![album_id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Keep files from already-completed directories seen by this resumed scan
    /// so the final mark-and-sweep does not delete them.
    pub fn touch_folder_files(album_id: i64, folder_path: &str, last_scan_time: i64) -> Result<usize, String> {
        let conn = open_conn()?;
        conn.execute(
            "UPDATE afiles SET last_scan_time = ?1
             WHERE folder_id IN (SELECT id FROM afolders WHERE album_id = ?2 AND path = ?3)",
            params![last_scan_time, album_id, folder_path],
        )
        .map_err(|e| e.to_string())
    }
}

/// One queued thumbnail backfill job. Kept in the catalog so overflow work
/// survives app restarts instead of being dropped by the bounded in-memory queue.
#[derive(Debug, Clone)]
pub struct ThumbBackfillRow {
    pub library_id: String,
    pub file_id: i64,
    pub album_id: i64,
    pub kind: i64,
    pub thumbnail_size: u32,
    pub raw_mode: i64,
    pub prefer_pair: bool,
    pub auto_bright: bool,
    pub orientation: i32,
    pub invalidate: bool,
}

pub struct ThumbBackfill;

impl ThumbBackfill {
    pub fn insert_batch(rows: &[ThumbBackfillRow]) -> Result<(), String> {
        if rows.is_empty() {
            return Ok(());
        }
        let conn = open_conn()?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO thumb_backfill_queue
                     (library_id, file_id, album_id, kind, thumbnail_size, raw_mode,
                      prefer_pair, auto_bright, orientation, invalidate, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )
                .map_err(|e| e.to_string())?;
            let now = chrono::Utc::now().timestamp_millis();
            for row in rows {
                stmt.execute(params![
                    row.library_id,
                    row.file_id,
                    row.album_id,
                    row.kind,
                    row.thumbnail_size,
                    row.raw_mode,
                    row.prefer_pair,
                    row.auto_bright,
                    row.orientation,
                    row.invalidate,
                    now,
                ])
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn take_batch(library_id: &str, limit: usize) -> Result<Vec<ThumbBackfillRow>, String> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = open_conn()?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let rows = {
            let mut stmt = tx
                .prepare(
                    "SELECT file_id, album_id, kind, thumbnail_size, raw_mode,
                            prefer_pair, auto_bright, orientation, invalidate
                     FROM thumb_backfill_queue
                     WHERE library_id = ?1
                     ORDER BY created_at ASC, file_id ASC
                     LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let mapped = stmt
                .query_map(params![library_id, limit as i64], |row| {
                    Ok(ThumbBackfillRow {
                        library_id: library_id.to_string(),
                        file_id: row.get(0)?,
                        album_id: row.get(1)?,
                        kind: row.get(2)?,
                        thumbnail_size: row.get::<_, i64>(3)?.max(0) as u32,
                        raw_mode: row.get(4)?,
                        prefer_pair: row.get::<_, i64>(5)? != 0,
                        auto_bright: row.get::<_, i64>(6)? != 0,
                        orientation: row.get(7)?,
                        invalidate: row.get::<_, i64>(8)? != 0,
                    })
                })
                .map_err(|e| e.to_string())?;
            let mut rows = Vec::new();
            for row in mapped {
                rows.push(row.map_err(|e| e.to_string())?);
            }
            rows
        };
        if !rows.is_empty() {
            let mut delete = tx
                .prepare("DELETE FROM thumb_backfill_queue WHERE library_id = ?1 AND file_id = ?2")
                .map_err(|e| e.to_string())?;
            for row in &rows {
                delete
                    .execute(params![library_id, row.file_id])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(rows)
    }
}

pub(crate) type FileGps = (Option<f64>, Option<f64>, Option<f64>);

/// Define the album file struct
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AFile {
    // e_* stores extracted source metadata, not exclusively EXIF.
    pub id: Option<i64>, // unique id (autoincrement by db)
    pub folder_id: i64,  // folder id (from folders table)

    // file basic info
    pub name: String,                 // file name
    pub name_pinyin: Option<String>,  // file name pinyin(for sort)
    pub size: i64,                    // physical file size
    #[serde(default)]
    pub companion_size: i64,
    pub file_type: Option<i64>,       // file type (0: all, 1: image, 2: video, 3: audio, 4: other)
    pub format_label: Option<String>, // normalized file format label (from file content)
    pub created_at: Option<i64>,      // file create timestamp
    pub modified_at: Option<i64>,     // file modified timestamp
    pub inode: Option<i64>,           // filesystem inode (for rename detection)
    pub taken_date: Option<i64>,      // taken date timestamp (e_date_time || modified_at)

    // Image/video properties
    pub width: Option<u32>,    // image/video width
    pub height: Option<u32>,   // image/video height
    pub duration: Option<i64>, // video duration
    pub icc_profile: Option<String>,
    pub color_space: Option<String>,
    pub bit_depth: Option<u16>,

    // extra info
    pub is_favorite: Option<bool>, // is favorite
    pub rating: Option<i32>,       // 0-5 stars
    pub culling_flag: Option<i32>, // 0: unreviewed, 1: pick, 2: reject
    pub rotate: Option<i32>,       // rotate angle (0, 90, 180, 270)
    pub comments: Option<String>,  // comments
    pub has_tags: Option<bool>,    // has tags
    pub has_faces: Option<i32>,    // has faces (0: unprocessed, 1: has faces, 2: no faces)

    // Camera and lens metadata (legacy e_* names)
    pub e_make: Option<String>,  // camera make
    pub e_model: Option<String>, // camera model
    pub e_lens_make: Option<String>,
    pub e_lens_model: Option<String>,

    // Capture metadata (legacy e_* names)
    pub e_date_time: Option<String>,
    pub e_exposure_bias: Option<String>,
    pub e_exposure_time: Option<String>,
    pub e_f_number: Option<String>,
    pub e_focal_length: Option<String>,
    pub e_iso_speed: Option<String>,
    pub e_flash: Option<String>,
    pub e_orientation: Option<u32>,

    // Descriptive metadata (effective values; may come from EXIF, IPTC or XMP)
    pub e_title: Option<String>,
    pub e_headline: Option<String>,
    pub e_description: Option<String>,
    pub e_artist: Option<String>,
    pub e_copyright: Option<String>,

    // Source software metadata
    pub e_software: Option<String>,

    // gps info
    pub gps_latitude: Option<f64>,
    pub gps_longitude: Option<f64>,
    pub gps_altitude: Option<f64>,

    // geo info (from http://www.geonames.org/)
    pub geo_name: Option<String>,   // Location name
    pub geo_admin1: Option<String>, // Administrative district 1
    pub geo_admin2: Option<String>, // Administrative district 2
    pub geo_cc: Option<String>,     // Country code

    // IPTC Core structured location metadata
    pub e_sublocation: Option<String>,
    pub e_city: Option<String>,
    pub e_state: Option<String>,
    pub e_country: Option<String>,
    pub e_country_code: Option<String>,

    // output only
    pub file_path: Option<String>,          // file path (for webview)
    pub album_id: Option<i64>,              // album id (for webview)
    pub album_name: Option<String>,         // album name (for webview)
    pub has_thumbnail: Option<bool>,        // has thumbnail (for webview)
    pub has_collections: Option<bool>,      // belongs to one or more collections
    pub has_embedding: Option<bool>,        // has embedding (for webview)
    pub last_scan_time: Option<i64>,        // last scan timestamp
    pub content_identifier: Option<String>, // Apple Live Photo content identifier
    pub media_subtype: Option<String>,      // live_photo, motion_photo, raw_jpeg_pair, ...
    pub live_photo_video_id: Option<i64>,   // paired Live Photo MOV file id
    pub live_photo_video_path: Option<String>, // paired Live Photo MOV path
    #[serde(default = "default_album_visible")]
    pub album_accessible: bool, // output-only; never controls catalog visibility
    #[serde(default = "default_album_visible")]
    pub album_visible: bool, // output-only: visibility under this album's filters
    pub motion_photo_offset: Option<i64>,   // byte offset of embedded MP4 (Android Motion Photo)
    #[serde(default)]
    pub cloud_only: bool, // online-only placeholder when last scanned
    #[serde(default)]
    pub metadata_pending: bool, // content extraction or schema backfill is pending
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ACollection {
    pub id: i64,
    pub name: String,
    pub sort_order: i64,
    pub count: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ACollectionOrder {
    pub id: i64,
    pub sort_order: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AFileCollection {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct ACollectionSelectionCount {
    pub collection_id: i64,
    pub count: i64,
}

impl ACollection {
    fn now_ts() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
    }

    fn from_row(row: &rusqlite::Row) -> Result<Self, rusqlite::Error> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            sort_order: row.get(2)?,
            count: row.get(3)?,
            created_at: row.get(4)?,
            updated_at: row.get(5)?,
        })
    }

    fn ensure_exists(conn: &Connection, id: i64) -> Result<(), String> {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT id FROM acollections WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if exists.is_some() {
            Ok(())
        } else {
            Err("Collection not found".to_string())
        }
    }

    fn ensure_name_available(conn: &Connection, name: &str, exclude_id: Option<i64>) -> Result<(), String> {
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM acollections WHERE name = ?1 COLLATE NOCASE AND (?2 IS NULL OR id != ?2)",
                params![name, exclude_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if existing.is_some() {
            Err("A collection with this name already exists".to_string())
        } else {
            Ok(())
        }
    }

    /// Collection counts are populated lazily after explicit sidebar activation.
    pub fn list() -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let query = "SELECT id, name, sort_order, 0 AS count, created_at, updated_at
             FROM acollections
             ORDER BY sort_order ASC, id ASC";
        let mut stmt = conn
            .prepare(query)
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map([], Self::from_row)
            .map_err(|e| e.to_string())?;
        let mut collections = Vec::new();
        for row in rows {
            collections.push(row.map_err(|e| e.to_string())?);
        }
        Ok(collections)
    }

    /// Count visible files for every collection in one grouped query.
    pub fn get_counts() -> Result<HashMap<i64, i64>, String> {
        let conn = open_conn()?;
        let query = format!(
            "SELECT cf.collection_id, COUNT(DISTINCT a.id)
             FROM acollections_files cf
             JOIN afiles a ON a.id = cf.file_id
             JOIN afolders b ON b.id = a.folder_id
             WHERE {}{} AND {}
             GROUP BY cf.collection_id",
            AFile::live_photo_companion_exclusion_condition(),
            AFile::album_filter_sql("a"),
            AFile::search_exclusion_condition("b"),
        );
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashMap<_, _>, _>>().map_err(|e| e.to_string())
    }

    pub fn create(name: &str) -> Result<Self, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Collection name cannot be empty".to_string());
        }

        let conn = open_conn()?;
        Self::ensure_name_available(&conn, trimmed, None)?;
        let sort_order: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM acollections",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        let now = Self::now_ts();
        conn.execute(
            "INSERT INTO acollections (name, sort_order, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![trimmed, sort_order, now, now],
        )
        .map_err(|e| e.to_string())?;

        let id = conn.last_insert_rowid();
        Self::get(id)
    }

    pub fn get(id: i64) -> Result<Self, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT c.id, c.name, c.sort_order, COUNT(a.id) AS count, c.created_at, c.updated_at
            FROM acollections c
            LEFT JOIN acollections_files cf ON cf.collection_id = c.id
            LEFT JOIN afiles a ON a.id = cf.file_id
                AND a.id NOT IN (
                    SELECT live_photo_video_id FROM afiles WHERE live_photo_video_id IS NOT NULL
                )
            WHERE c.id = ?1
            GROUP BY c.id",
            params![id],
            Self::from_row,
        )
        .map_err(|e| e.to_string())
    }

    pub fn rename(id: i64, name: &str) -> Result<usize, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Collection name cannot be empty".to_string());
        }

        let conn = open_conn()?;
        Self::ensure_name_available(&conn, trimmed, Some(id))?;
        let changed = conn
            .execute(
                "UPDATE acollections SET name = ?1, updated_at = ?2 WHERE id = ?3",
                params![trimmed, Self::now_ts(), id],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            Err("Collection not found".to_string())
        } else {
            Ok(changed)
        }
    }

    pub fn delete(id: i64) -> Result<usize, String> {
        let conn = open_conn()?;
        let changed = conn
            .execute("DELETE FROM acollections WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            Err("Collection not found".to_string())
        } else {
            Ok(changed)
        }
    }

    pub fn reorder(items: Vec<ACollectionOrder>) -> Result<usize, String> {
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Self::now_ts();
        let mut changed = 0;
        for item in items {
            changed += tx
                .execute(
                    "UPDATE acollections SET sort_order = ?1, updated_at = ?2 WHERE id = ?3",
                    params![item.sort_order, now, item.id],
                )
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(changed)
    }

    pub fn add_files(collection_id: i64, file_ids: Vec<i64>) -> Result<(Vec<i64>, Vec<i64>), String> {
        let unique_file_ids: Vec<i64> = file_ids
            .into_iter()
            .filter(|id| *id > 0)
            .collect::<HashSet<i64>>()
            .into_iter()
            .collect();
        if unique_file_ids.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        let mut conn = open_conn()?;
        Self::ensure_exists(&conn, collection_id)?;

        // Find which file ids already exist in this collection
        let placeholders = unique_file_ids
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        let existing_sql = format!(
            "SELECT file_id FROM acollections_files WHERE collection_id = ?1 AND file_id IN ({placeholders})"
        );
        let mut params_for_existing: Vec<Box<dyn rusqlite::types::ToSql>> =
            vec![Box::new(collection_id)];
        for id in &unique_file_ids {
            params_for_existing.push(Box::new(*id));
        }
        let existing: HashSet<i64> = {
            let mut stmt = conn.prepare(&existing_sql).map_err(|e| e.to_string())?;
            let param_refs: Vec<&dyn rusqlite::types::ToSql> =
                params_for_existing.iter().map(std::convert::AsRef::as_ref).collect();
            let rows = stmt
                .query_map(&param_refs[..], |row| row.get::<_, i64>(0))
                .map_err(|e| e.to_string())?;
            let mut set = HashSet::new();
            for row in rows {
                set.insert(row.map_err(|e| e.to_string())?);
            }
            set
        };

        let new_file_ids: Vec<i64> = unique_file_ids
            .iter()
            .filter(|id| !existing.contains(id))
            .copied()
            .collect();
        let skipped_file_ids: Vec<i64> = unique_file_ids
            .iter()
            .filter(|id| existing.contains(id))
            .copied()
            .collect();

        if new_file_ids.is_empty() {
            return Ok((Vec::new(), skipped_file_ids));
        }

        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Self::now_ts();
        let mut added_file_ids = Vec::new();
        for file_id in new_file_ids {
            let added = tx
                .execute(
                    "INSERT OR IGNORE INTO acollections_files (collection_id, file_id, added_at)
                    SELECT ?1, id, ?3 FROM afiles WHERE id = ?2",
                    params![collection_id, file_id, now],
                )
                .map_err(|e| e.to_string())?;
            if added > 0 {
                added_file_ids.push(file_id);
            }
        }
        tx.execute(
            "UPDATE acollections SET updated_at = ?1 WHERE id = ?2",
            params![now, collection_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok((added_file_ids, skipped_file_ids))
    }

    pub fn remove_files(collection_id: i64, file_ids: Vec<i64>) -> Result<usize, String> {
        let unique_file_ids: HashSet<i64> = file_ids.into_iter().filter(|id| *id > 0).collect();
        if unique_file_ids.is_empty() {
            return Ok(0);
        }

        let mut conn = open_conn()?;
        Self::ensure_exists(&conn, collection_id)?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Self::now_ts();
        let mut changed = 0;
        for file_id in unique_file_ids {
            changed += tx
                .execute(
                    "DELETE FROM acollections_files WHERE collection_id = ?1 AND file_id = ?2",
                    params![collection_id, file_id],
                )
                .map_err(|e| e.to_string())?;
        }
        tx.execute(
            "UPDATE acollections SET updated_at = ?1 WHERE id = ?2",
            params![now, collection_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(changed)
    }

    pub fn clear(collection_id: i64) -> Result<usize, String> {
        let conn = open_conn()?;
        Self::ensure_exists(&conn, collection_id)?;
        let changed = conn
            .execute(
                "DELETE FROM acollections_files WHERE collection_id = ?1",
                params![collection_id],
            )
            .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE acollections SET updated_at = ?1 WHERE id = ?2",
            params![Self::now_ts(), collection_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(changed)
    }

    pub fn file_ids(collection_id: i64) -> Result<Vec<i64>, String> {
        let conn = open_conn()?;
        Self::ensure_exists(&conn, collection_id)?;
        let mut stmt = conn
            .prepare(
                "SELECT file_id FROM acollections_files
                WHERE collection_id = ?1
                ORDER BY added_at DESC, file_id DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![collection_id], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        let mut ids = Vec::new();
        for id in rows {
            ids.push(id.map_err(|e| e.to_string())?);
        }
        Ok(ids)
    }

    pub fn for_file(file_id: i64) -> Result<Vec<AFileCollection>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.id, c.name
                FROM acollections_files cf
                JOIN acollections c ON c.id = cf.collection_id
                WHERE cf.file_id = ?1
                ORDER BY c.sort_order ASC, c.id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![file_id], |row| {
                Ok(AFileCollection {
                    id: row.get(0)?,
                    name: row.get(1)?,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut collections = Vec::new();
        for row in rows {
            collections.push(row.map_err(|e| e.to_string())?);
        }
        Ok(collections)
    }

    pub fn get_selection_counts(file_ids: &[i64]) -> Result<Vec<ACollectionSelectionCount>, String> {
        if file_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "CREATE TEMP TABLE IF NOT EXISTS selected_file_ids (id INTEGER PRIMARY KEY)",
            [],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM selected_file_ids", [])
            .map_err(|e| e.to_string())?;
        populate_selected_file_ids(&tx, file_ids)?;

        let counts = {
            let mut stmt = tx
                .prepare(
                    "SELECT cf.collection_id, COUNT(*)
                     FROM acollections_files cf
                     INNER JOIN selected_file_ids selected ON selected.id = cf.file_id
                     GROUP BY cf.collection_id",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(ACollectionSelectionCount {
                        collection_id: row.get(0)?,
                        count: row.get(1)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };

        tx.execute("DELETE FROM selected_file_ids", [])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(counts)
    }
}

/// Define the timeline marker struct for scrollbar markers
#[derive(Debug, Serialize, Deserialize)]
pub struct ATimeLine {
    pub year: Option<i32>,
    pub month: Option<i32>,
    pub date: Option<i32>,
    pub position: i64, // Row index in the sorted fileList
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TagFilter {
    pub ids: Vec<i64>,
    #[serde(default)]
    pub any: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct BrowserFilters {
    pub favorite: Option<i64>,
    pub rating: Option<i64>,
    pub culling: Option<i64>,
    pub tags: Option<i64>,
    #[serde(default, rename = "ratingOp")]
    pub rating_op: String,
}

/// Define the query parameters struct for file queries
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct QueryParams {
    #[serde(default)]
    pub browser_filters: BrowserFilters,
    pub search_file_name: String, // filename and metadata text search
    pub search_file_type: i64,
    pub sort_type: i64,
    pub sort_order: i64,
    #[serde(default)]
    pub random_seed: i64,
    pub search_all_subfolders: String,
    pub search_folder: String,
    pub start_date: i64,
    pub end_date: i64,
    #[serde(default)]
    pub added_since: i64,
    pub calendar_sort: i64, // 0=taken asc … 5=modified desc (sort / 2 → column)
    #[serde(default)]
    pub folder_sort: i64, // 0=name asc, 1=name desc, 2=date asc, 3=date desc
    #[serde(default)]
    pub category_sort: i64, // 0=name asc, 1=name desc, 2=count asc, 3=count desc
    pub make: String,
    pub model: String,
    pub lens_make: String,
    pub lens_model: String,
    #[serde(default)]
    pub location_cc: Option<String>,
    #[serde(default)]
    pub location_depth: i64,
    pub location_admin1: String,
    pub location_name: String,
    pub is_favorite: bool,
    pub rating: i64,
    #[serde(default = "default_culling_flag")]
    pub culling_flag: i64,
    pub tag_id: i64,
    #[serde(default)]
    pub tag_filter: Option<TagFilter>,
    #[serde(default)]
    pub person_id: i64,
    // GPS bounding box filter (e.g. for "photos in this map area")
    #[serde(default)]
    pub gps_min_lat: Option<f64>,
    #[serde(default)]
    pub gps_max_lat: Option<f64>,
    #[serde(default)]
    pub gps_min_lon: Option<f64>,
    #[serde(default)]
    pub gps_max_lon: Option<f64>,
    #[serde(default)]
    pub group_by: i64,
}

fn default_culling_flag() -> i64 {
    -1
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SmartRule {
    pub id: String,
    pub field: String,
    pub operator: String,
    pub value: JsonValue,
}

/// Smart-query SQL pieces: joins, where clause, bound params, grouping flag.
type SmartQueryParts = (String, String, Vec<Box<dyn ToSql>>, bool);

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SmartQueryParams {
    #[serde(default)]
    pub browser_filters: BrowserFilters,
    #[serde(default = "default_smart_query_version")]
    pub version: i32,
    #[serde(default = "default_smart_query_match")]
    pub r#match: String,
    #[serde(default)]
    pub rules: Vec<SmartRule>,
    #[serde(default)]
    pub favorites_only: bool,
    #[serde(default)]
    pub file_type: i64,
    pub sort_type: i64,
    pub sort_order: i64,
    #[serde(default)]
    pub random_seed: i64,
    #[serde(default)]
    pub calendar_sort: i64,
    #[serde(default)]
    pub folder_sort: i64,
    #[serde(default)]
    pub category_sort: i64,
    #[serde(default)]
    pub group_by: i64,
    #[serde(default)]
    pub gps_min_lat: Option<f64>,
    #[serde(default)]
    pub gps_max_lat: Option<f64>,
    #[serde(default)]
    pub gps_min_lon: Option<f64>,
    #[serde(default)]
    pub gps_max_lon: Option<f64>,
}

fn default_smart_query_version() -> i32 {
    1
}

fn default_smart_query_match() -> String {
    "all".to_string()
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupedQueryResult {
    pub rows: Vec<GroupedQueryRow>,
    pub groups: Vec<GroupedQueryGroup>,
    pub total_item_count: i64,
    pub total_row_count: i64,
    pub total_size: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupedQueryGroup {
    pub group_id: String,
    pub label: String,
    pub count: i64,
    pub size: i64,
    pub row_index: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum GroupedQueryRow {
    #[serde(rename_all = "camelCase")]
    Group {
        row_id: String,
        group_id: String,
        label: String,
        count: i64,
        size: i64,
    },
    #[serde(rename_all = "camelCase")]
    Item {
        row_id: String,
        group_id: String,
        file_index: i64,
        file: Box<AFile>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct QueryGroup {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) count: i64,
    pub(crate) size: i64,
}

const GROUP_BY_FOLDER_PATH: i64 = 1;
const GROUP_BY_DATE_DAY: i64 = 2;
const GROUP_BY_DATE_MONTH: i64 = 3;
const GROUP_BY_RATING: i64 = 4;
const GROUP_BY_LOCATION: i64 = 5;
const GROUP_BY_CAMERA: i64 = 6;
const GROUP_BY_LENS: i64 = 7;
const GROUP_BY_DATE_YEAR: i64 = 8;
const GROUP_BY_FILE_TYPE: i64 = 9;
const GROUP_BY_CULLING: i64 = 10;

/// Define the AI image search parameters struct
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ImageSearchParams {
    #[serde(default)]
    pub scope_file_ids: Option<Vec<i64>>,
    pub search_text: String,  // search image text (for AI search)
    pub file_id: Option<i64>, // file id (for similar image search)
    pub threshold: f32,       // search threshold
    #[serde(default)]
    pub file_type: i64, // file type bitmask (0=all, 1=image, 2=video, 4=raw)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryVisibleCounts {
    pub all: i64,
    pub favorite: i64,
    pub today: i64,
    pub rated: i64,
    pub unrated: i64,
    pub recently_added: i64,
    pub rating_1: i64,
    pub rating_2: i64,
    pub rating_3: i64,
    pub rating_4: i64,
    pub rating_5: i64,
    pub pick: i64,
    pub reject: i64,
    pub unreviewed: i64,
}

/// What a scan may do with a file without downloading it.
#[derive(Debug, PartialEq)]
pub(crate) enum CloudScanAction {
    /// Local file: the regular scan, which reads the content.
    Read,
    /// Local file awaiting metadata extraction: read it even if unchanged.
    ReadPending,
    /// Unknown online-only file: record what the directory entry tells us.
    InsertStub,
    /// Unchanged online-only file: only mark it as seen.
    MarkSeen,
    /// Changed online-only file: store the new size and dates, keep the rest.
    UpdateStat,
}

pub(crate) fn cloud_scan_action(cloud_only: bool, stored: Option<&AFile>, size: i64, modified: Option<i64>) -> CloudScanAction {
    match (cloud_only, stored) {
        (false, Some(file)) if file.metadata_pending => CloudScanAction::ReadPending,
        (false, _) => CloudScanAction::Read,
        (true, None) => CloudScanAction::InsertStub,
        (true, Some(file)) if file.size == size && file.modified_at == modified => CloudScanAction::MarkSeen,
        (true, Some(_)) => CloudScanAction::UpdateStat,
    }
}

pub(crate) struct MetadataRefresh {
    pub file: AFile,
    pub size_delta: i64,
    pub skipped: bool,
    pub warning: Option<String>,
}


/// Threshold above which startup maintenance runs VACUUM on the catalog file.
pub(crate) const VACUUM_MIN_FREE_BYTES: u64 = 128 * 1024 * 1024;

fn thumb_tier(size: i64) -> u32 {
    u32::try_from(size.max(0)).unwrap_or(u32::MAX)
}

/// Define the album thumbnail struct
#[derive(Debug, Serialize, Deserialize)]
pub struct AThumb {
    pub id: Option<i64>, // unique id (autoincrement by db)
    pub file_id: i64,    // file id (from files table)
    pub error_code: i64, // error code (0: success, 1: error, 2: legacy uncached image)

    #[serde(skip)]
    pub thumb_data: Option<Vec<u8>>, // thumbnail data (store into db as BLOB)

    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb_mtime: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb_size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,

    // output only
    pub thumb_data_base64: Option<String>, // fetch thumbnail data as base64 string (for webview)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThumbnailCacheCleanupResult {
    pub files_removed: u64,
    pub bytes_freed: u64,
}

impl AThumb {
    const CACHE_EXTENSIONS: [&'static str; 6] = ["jpg", "png", "gif", "webp", "bmp", "avif"];
    // Cache files are written before their database row is updated. Keep recent
    // unreferenced files so maintenance cannot race thumbnail generation.
    const CLEANUP_MIN_FILE_AGE: Duration = Duration::from_secs(5 * 60);

    fn cache_extension(data: &[u8]) -> Option<&'static str> {
        match crate::t_protocol::detect_image_mime(data) {
            "image/jpeg" if data.ends_with(&[0xFF, 0xD9]) => Some("jpg"),
            "image/png" => Some("png"),
            "image/gif" => Some("gif"),
            "image/webp" => Some("webp"),
            "image/bmp" => Some("bmp"),
            "image/avif" if !cfg!(target_os = "linux") => Some("avif"),
            _ => None,
        }
    }

    fn small_original_thumbnail(file_path: &str, orientation: i32, thumbnail_size: u32) -> Option<Vec<u8>> {
        // Backend consumers expect cached pixels to have the source orientation applied.
        if matches!(orientation, 2..=8) {
            return None;
        }
        // Avoid reading unsupported originals twice before decoding them.
        let extension = Path::new(file_path).extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(extension.as_str(), "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "gif" | "webp" | "bmp" | "avif")
            || (cfg!(target_os = "linux") && extension == "avif")
        {
            return None;
        }
        let (width, height) = t_image::get_image_dimensions(file_path).ok()?;
        if !(1..=thumbnail_size).contains(&width) || !(1..=thumbnail_size).contains(&height) {
            return None;
        }
        let data = fs::read(file_path).ok()?;
        Self::cache_extension(&data).map(|_| data)
    }

    fn generation_lock_key(file_id: i64, _thumbnail_size: u32) -> String {
        // A file has one active thumbnail record. Serializing every size for a
        // file prevents an older in-flight request from overwriting a newer
        // thumbnail-size selection.
        file_id.to_string()
    }

    pub(crate) fn with_generation_guard<T>(
        id: i64,
        size: u32,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _guard = Self::acquire_generation_guard(id, size);
        action()
    }

    fn acquire_generation_guard(file_id: i64, thumbnail_size: u32) -> ThumbGenerationGuard {
        let key = Self::generation_lock_key(file_id, thumbnail_size);
        let locks = thumb_generation_locks();
        let mut active = locks.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        loop {
            if !active.contains(&key) {
                active.insert(key.clone());
                return ThumbGenerationGuard { key };
            }

            active = locks
                .available
                .wait(active)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub(crate) fn try_begin_background_task(file_id: i64, thumbnail_size: u32) -> bool {
        let key = Self::generation_lock_key(file_id, thumbnail_size);
        let Ok(mut tasks) = thumb_background_tasks().lock() else {
            return false;
        };
        if tasks.contains(&key) {
            return false;
        }
        tasks.insert(key);
        true
    }

    pub(crate) fn finish_background_task(file_id: i64, thumbnail_size: u32) {
        let key = Self::generation_lock_key(file_id, thumbnail_size);
        if let Ok(mut tasks) = thumb_background_tasks().lock() {
            tasks.remove(&key);
        }
    }

    fn now_ts() -> i64 {
        chrono::Utc::now().timestamp()
    }

    fn get_source_mtime(file_path: &str) -> Option<i64> {
        fs::metadata(file_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }

    fn get_current_library_id() -> String {
        t_config::current_library_id().unwrap_or_else(|_| "default".to_string())
    }

    fn build_thumb_key(
        library_id: &str,
        file_id: i64,
        thumbnail_size: u32,
        source_mtime: Option<i64>,
        orientation: i32,
        raw_thumbnail_source: Option<RawDisplayOptions>,
    ) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"lap-thumb-v3");
        hasher.update(library_id.as_bytes());
        // `file_id` keeps distinct files apart. The former content fingerprint
        // alone hashed (size, mtime seconds, tier, orientation), so two different
        // photos copied in the same second with equal byte sizes shared one
        // shard key (athumbs had 1000 keys but the shard only 999 rows, and one
        // file could display the other's thumbnail). `file_id` is stable across
        // renames/moves inside a library while the source is re-read on edits.
        hasher.update(&file_id.to_le_bytes());
        let source_size = open_conn()
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT size FROM afiles WHERE id = ?1",
                    params![file_id],
                    |row| row.get::<_, i64>(0),
                )
                .ok()
            })
            .unwrap_or_default();
        hasher.update(&source_size.to_le_bytes());
        hasher.update(&thumbnail_size.to_le_bytes());
        let orientation = if raw_thumbnail_source.is_some() && orientation == 0 { 1 } else { orientation };
        hasher.update(&orientation.to_le_bytes());
        hasher.update(&source_mtime.unwrap_or_default().to_le_bytes());
        if let Some(prefer_embedded) = raw_thumbnail_source {
            hasher.update(prefer_embedded.cache_tag().as_bytes());
            if let Some(companion) = crate::t_raw_display::paired_file(file_id, prefer_embedded) {
                hasher.update(&companion.id.unwrap_or_default().to_le_bytes());
                if let Some(path) = companion.file_path.as_deref() {
                    hasher.update(path.as_bytes());
                    if let Ok(metadata) = fs::metadata(path) {
                        hasher.update(&metadata.len().to_le_bytes());
                        let modified = metadata.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
                        hasher.update(&modified.map_or_default(|time| time.as_nanos()).to_le_bytes());
                    }
                }
            }
        }
        let hash = hasher.finalize().to_hex().to_string();
        match raw_thumbnail_source {
            Some(options) => format!("{}{}", if options.embedded() { if options.auto_bright { 'b' } else { 'e' } } else if options.auto_bright { 'a' } else { 'r' }, hash),
            None => hash,
        }
    }

    fn get_file_album_id(file_id: i64) -> Result<Option<i64>, String> {
        AFile::get_file_info(file_id)
            .map(|file| file.and_then(|f| f.album_id))
            .map_err(|e| e.to_string())
    }

    fn get_thumb_cache_path_for_key(
        library_id: &str,
        album_id: i64,
        thumb_key: &str,
        extension: &str,
    ) -> Result<PathBuf, String> {
        if thumb_key.len() < 2 {
            return Err("Invalid thumbnail cache key".to_string());
        }

        let cache_root = crate::t_cache_storage::root()?
            .join(library_id)
            .join(album_id.to_string());
        Ok(cache_root
            .join(&thumb_key[0..2])
            .join(format!("{thumb_key}.{extension}")))
    }

    fn read_thumb_cache_bytes(
        library_id: &str,
        album_id: i64,
        thumb_key: &str,
        preferred_extension: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        let _cache_access = crate::t_cache_storage::access()?;
        for extension in std::iter::once(preferred_extension)
            .chain(Self::CACHE_EXTENSIONS.into_iter().filter(|ext| *ext != preferred_extension))
        {
            let path =
                Self::get_thumb_cache_path_for_key(library_id, album_id, thumb_key, extension)?;
            let data = match fs::read(path) {
                Ok(data) => data,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.to_string()),
            };
            if Self::cache_extension(&data) == Some(extension) {
                return Ok(Some(data));
            }
        }
        Ok(None)
    }

    fn delete_thumb_cache_for_key(
        library_id: &str,
        album_id: i64,
        thumb_key: &str,
    ) {
        let Ok(_cache_access) = crate::t_cache_storage::access() else { return; };
        for extension in Self::CACHE_EXTENSIONS {
            if let Ok(path) =
                Self::get_thumb_cache_path_for_key(library_id, album_id, thumb_key, extension)
            {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// Remove cache files no longer referenced by the target library's `athumbs`
    /// table. When `library_id` is None (or empty), falls back to the current
    /// library. Only thumbnail files under that library's cache directory and
    /// older than `CLEANUP_MIN_FILE_AGE` are considered.
    pub fn clean_unused_cache(library_id: Option<&str>) -> Result<ThumbnailCacheCleanupResult, String> {
        // Resolve target library: explicit id (any library) or current (legacy behavior).
        let target_library_id = match library_id {
            Some(id) if !id.is_empty() => {
                crate::t_config::validate_registered_library_id(id)?;
                id.to_string()
            }
            _ => Self::get_current_library_id(),
        };

        // Read referenced thumb_keys from the target library's DB. When it's the
        // current library, reuse the pooled connection; otherwise open a transient
        // connection to that library's DB file (same pattern as get_library_info).
        let referenced_keys: HashSet<String> = if target_library_id == Self::get_current_library_id() {
            let conn = open_conn()?;
            let mut stmt = conn
                .prepare("SELECT thumb_key FROM athumbs WHERE thumb_key IS NOT NULL")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            rows.map(|row| row.map_err(|e| e.to_string()))
                .collect::<Result<HashSet<String>, String>>()?
        } else {
            let _lease = t_storage::DbConnectionLease::acquire()?;
            let db_path = crate::t_storage::get_library_db_path(&target_library_id)?;
            let conn = rusqlite::Connection::open(&db_path)
                .map_err(|e| format!("Failed to open library DB: {e}"))?;
            let mut stmt = conn
                .prepare("SELECT thumb_key FROM athumbs WHERE thumb_key IS NOT NULL")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            rows.map(|row| row.map_err(|e| e.to_string()))
                .collect::<Result<HashSet<String>, String>>()?
        };

        let _cache_access = crate::t_cache_storage::access()?;
        let cache_root = crate::t_cache_storage::root()?.join(&target_library_id);
        if !cache_root.is_dir() {
            return Ok(ThumbnailCacheCleanupResult {
                files_removed: 0,
                bytes_freed: 0,
            });
        }

        let mut result = ThumbnailCacheCleanupResult {
            files_removed: 0,
            bytes_freed: 0,
        };
        for entry in WalkDir::new(cache_root).into_iter().filter_map(std::result::Result::ok) {
            if !entry.file_type().is_file()
                || !entry.path().extension().and_then(|ext| ext.to_str())
                    .is_some_and(|ext| Self::CACHE_EXTENSIONS.contains(&ext))
            {
                continue;
            }

            let Some(thumb_key) = entry.path().file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if referenced_keys.contains(thumb_key) {
                continue;
            }

            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let is_old_enough = metadata
                .modified()
                .ok()
                .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                .is_some_and(|age| age >= Self::CLEANUP_MIN_FILE_AGE);
            if !is_old_enough {
                continue;
            }

            let byte_count = metadata.len();
            if fs::remove_file(entry.path()).is_ok() {
                result.files_removed += 1;
                result.bytes_freed += byte_count;
            }
        }

        Ok(result)
    }

    fn relocate_thumb_cache_for_key(
        library_id: &str,
        thumb_key: &str,
        old_album_id: i64,
        new_album_id: i64,
    ) -> Result<(), String> {
        let _cache_access = crate::t_cache_storage::access()?;
        for extension in Self::CACHE_EXTENSIONS {
            let old_path = Self::get_thumb_cache_path_for_key(
                library_id,
                old_album_id,
                thumb_key,
                extension,
            )?;
            if !old_path.exists() {
                continue;
            }

            let new_path = Self::get_thumb_cache_path_for_key(
                library_id,
                new_album_id,
                thumb_key,
                extension,
            )?;
            if let Some(parent) = new_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }

            if fs::rename(&old_path, &new_path).is_err() {
                fs::copy(&old_path, &new_path).map_err(|e| e.to_string())?;
                let _ = fs::remove_file(old_path);
            }
        }
        Ok(())
    }

    pub fn get_thumb_keys_in_subtree(folder_path: &str) -> Result<Vec<String>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT t.thumb_key FROM athumbs t
                 JOIN afiles a ON t.file_id = a.id
                 JOIN afolders b ON a.folder_id = b.id
                 WHERE t.thumb_key IS NOT NULL AND (b.path = ?1 OR b.path LIKE ?2 ESCAPE '\\')",
            )
            .map_err(|e| e.to_string())?;
        let pattern = subtree_like_pattern(folder_path);
        let rows = stmt
            .query_map(params![folder_path, pattern], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        rows.map(|row| row.map_err(|e| e.to_string())).collect()
    }

    pub fn relocate_for_thumb_keys(thumb_keys: &[String], old_album_id: i64, new_album_id: i64) {
        if old_album_id == new_album_id {
            return;
        }

        let library_id = Self::get_current_library_id();
        for thumb_key in thumb_keys {
            if let Err(error) =
                Self::relocate_thumb_cache_for_key(&library_id, thumb_key, old_album_id, new_album_id)
            {
                crate::t_log::lap_warn!("Error while relocating folder thumbnail cache: {error}");
            }
        }
    }

    pub fn relocate_for_file(
        file_id: i64,
        old_album_id: i64,
        new_album_id: i64,
    ) -> Result<(), String> {
        if old_album_id == new_album_id {
            return Ok(());
        }

        let Some(thumb_key) = Self::fetch_thumb_key(file_id)? else {
            return Ok(());
        };
        let library_id = Self::get_current_library_id();
        Self::relocate_thumb_cache_for_key(&library_id, &thumb_key, old_album_id, new_album_id)
    }

    /// Create a new thumbnail struct
    fn new_for_library(
        file_id: i64,
        file_path: &str,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        prefer_embedded_raw_thumbnail: RawDisplayOptions,
        library_id: &str,
        known_duration: Option<u64>,
        seek_percent: Option<u8>,
        force_jpeg: bool,
    ) -> Result<Option<Self>, String> {
        if !t_utils::content_readable(file_path) {
            return Self::fetch_for_library(file_id, library_id);
        }
        if file_type == 3 {
            if let Some(companion) = crate::t_raw_display::paired_file(file_id, prefer_embedded_raw_thumbnail) {
                if let (Some(companion_id), Some(path)) = (companion.id, companion.file_path.as_deref()) {
                    if let Ok(Some(mut thumb)) = Self::new_for_library(
                        companion_id, path, 1, i32::try_from(companion.e_orientation.unwrap_or(1)).unwrap_or(1),
                        thumbnail_size, RawDisplayOptions::default(), library_id, None, None, force_jpeg,
                    ) {
                        if thumb.error_code == 0 && thumb.thumb_data.is_some() {
                            thumb.file_id = file_id;
                            thumb.thumb_mtime = Self::get_source_mtime(file_path);
                            thumb.thumb_key = Some(Self::build_thumb_key(library_id, file_id, thumbnail_size,
                                thumb.thumb_mtime, orientation, Some(prefer_embedded_raw_thumbnail)));
                            return Ok(Some(thumb));
                        }
                    }
                }
            }
        }
        let (thumb_data, error_code) = match file_type {
            1 => {
                // image
                let original = (!force_jpeg)
                    .then(|| Self::small_original_thumbnail(file_path, orientation, thumbnail_size))
                    .flatten();
                if let Some(data) = original {
                    (Some(data), 0)
                } else if let Some(ext) = t_utils::get_file_extension(file_path) {
                    match ext.to_lowercase().as_str() {
                        "heic" | "heif" | "hif" => {
                            // heic/heif/hif
                            
                            match crate::t_heif::get_heif_thumbnail(
                                file_path,
                                orientation,
                                thumbnail_size,
                            ) {
                                Ok(Some(data)) => (Some(data), 0),
                                Ok(None) => (None, 1), // empty thumb
                                Err(_) => (None, 1),   // error
                            }
                        }
                        _ => {
                            // other images
                            match t_image::get_image_thumbnail_with_encoding(
                                file_path,
                                orientation,
                                thumbnail_size,
                                force_jpeg,
                            ) {
                                Ok(Some(data)) => (Some(data), 0),
                                Ok(None) => (None, 1),
                                Err(_) => (None, 1),
                            }
                        }
                    }
                } else {
                    (None, 1)
                }
            }
            2 => {
                // video
                match t_video::get_video_thumbnail_sync(
                    file_path,
                    thumbnail_size,
                    known_duration,
                    seek_percent,
                ) {
                    Ok(Some(data)) => (Some(data), 0),
                    Ok(None) => (None, 1),
                    Err(_) => (None, 1),
                }
            }
            3 => {
                // raw image
                match t_image::get_raw_thumbnail(
                    file_path,
                    orientation,
                    thumbnail_size,
                    prefer_embedded_raw_thumbnail,
                ) {
                    Ok(Some(data)) => (Some(data), 0),
                    Ok(None) => (None, 1),
                    Err(_) => (None, 1),
                }
            }
            _ => (None, 1),
        };

        let thumb_mtime = Self::get_source_mtime(file_path);
        // Retain the policy key on RAW failures too, so another policy retries
        // while repeated requests for the same broken source remain cached.
        let thumb_key = (file_type == 3 || thumb_data.is_some()).then(|| {
            Self::build_thumb_key(
                library_id,
                file_id,
                thumbnail_size,
                thumb_mtime,
                orientation,
                (file_type == 3).then_some(prefer_embedded_raw_thumbnail),
            )
        });

        Ok(Some(Self {
            id: None,
            file_id,
            error_code,
            thumb_data,
            thumb_key,
            thumb_mtime,
            thumb_size: Some(thumbnail_size as i64),
            updated_at: Some(Self::now_ts()),
            thumb_data_base64: None,
        }))
    }

    // pub fn new(
    //     file_id: i64,
    //     file_path: &str,
    //     file_type: i64,
    //     orientation: i32,
    //     thumbnail_size: u32,
    // ) -> Result<Option<Self>, String> {
    //     let library_id = Self::get_current_library_id();
    //     Self::new_for_library(
    //         file_id,
    //         file_path,
    //         file_type,
    //         orientation,
    //         thumbnail_size,
    //         &library_id,
    //     )
    // }

    /// insert a thumbnail into db
    fn insert(&self) -> Result<usize, String> {
        let conn = open_conn()?;
        // The pixels go to the sharded store outside the catalog. Keeping the
        // catalog metadata-only is what lets list queries stay fast, and it also
        // means dropping the cache never changes catalog state — so clearing the
        // cache can no longer trigger a rescan. A failed shard write is reported
        // instead of silently falling back to an inline catalog BLOB.
        let stored_blob = match (self.thumb_key.as_deref(), self.thumb_data.as_deref()) {
            (Some(key), Some(data)) => {
                let library_id = Self::get_current_library_id();
                let tier = thumb_tier(self.thumb_size.unwrap_or(0));
                crate::t_thumb_store::put(&library_id, key, tier, data).map_err(|error| {
                    format!("Failed to store thumbnail in sharded store: {error}")
                })?;
                None
            }
            (_, data) => data,
        };
        let result = conn
            .execute(
                "INSERT OR REPLACE INTO athumbs (file_id, error_code, thumb_data, thumb_key, thumb_mtime, thumb_size, updated_at) 
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    self.file_id,
                    self.error_code,
                    stored_blob,
                    self.thumb_key,
                    self.thumb_mtime,
                    self.thumb_size,
                    self.updated_at,
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(result) // 0: already exists, ignore, 1: inserted
    }

    fn hydrate_output_bytes_for_library(mut thumb: Self, library_id: &str) -> Result<Self, String> {
        if thumb.thumb_data.is_none() {
            if let Some(key) = thumb.thumb_key.as_ref() {
                if let Some(file) = AFile::get_file_info(thumb.file_id)? {
                    if let Some(album_id) = file.album_id {
                        let extension = if file
                            .file_path
                            .as_deref()
                            .is_some_and(t_image::should_use_png_thumbnail) { "png" } else { "jpg" };
                        thumb.thumb_data =
                            Self::read_thumb_cache_bytes(library_id, album_id, key, extension)?;
                    }
                }
            }
        }
        thumb.thumb_data_base64 = thumb
            .thumb_data
            .as_ref()
            // Other cache formats use the thumbnail protocol, which sends their MIME type.
            .filter(|data| matches!(Self::cache_extension(data), Some("jpg" | "png")))
            .map(|data| general_purpose::STANDARD.encode(data));
        Ok(thumb)
    }

    pub(crate) fn cached_montage_bytes(file_id: i64, path: &str, orientation: i32, options: RawDisplayOptions) -> Option<Vec<u8>> {
        let thumb = Self::fetch(file_id).ok()??;
        if thumb.error_code != 0 || thumb.is_stale(path) || thumb.raw_display_is_stale(path, orientation, options) {
            return None;
        }
        thumb.thumb_data
    }

    /// fetch a thumbnail from db by file_id
    pub(crate) fn fetch_record(file_id: i64) -> Result<Option<(Self, bool)>, String> {
        Self::fetch_record_on(&*open_conn()?, file_id)
    }

    fn fetch_record_on(conn: &Connection, file_id: i64) -> Result<Option<(Self, bool)>, String> {
        conn.query_row(
            "SELECT id,file_id,error_code,thumb_key,thumb_mtime,thumb_size,updated_at,
            COALESCE(length(thumb_data),0)>0 FROM athumbs WHERE file_id=?1",
            [file_id],
            |row| {
                Ok((
                    Self {
                        id: row.get(0)?,
                        file_id: row.get(1)?,
                        error_code: row.get(2)?,
                        thumb_key: row.get(3)?,
                        thumb_mtime: row.get(4)?,
                        thumb_size: row.get(5)?,
                        updated_at: row.get(6)?,
                        thumb_data: None,
                        thumb_data_base64: None,
                    },
                    row.get(7)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub(crate) fn mark_stale(file_id: i64) -> Result<(), String> {
        Self::mark_stale_on(&*open_conn()?, file_id)
    }

    fn mark_stale_on(conn: &Connection, file_id: i64) -> Result<(), String> {
        conn.execute(
            "UPDATE athumbs SET thumb_mtime=NULL WHERE file_id=?1",
            [file_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn cache_path_present(path: &Path) -> Result<bool, String> {
        match fs::metadata(path) {
            Ok(info) => Ok(info.is_file() && info.len() > 0),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }

    pub(crate) fn auto_repair_allowed(file: &AFile, size: u32, options: RawDisplayOptions) -> bool {
        let (Some(id), Some(path)) = (file.id, file.file_path.as_deref()) else {
            return false;
        };
        let key = refresh_failure_key("thumbnail", id);
        let exists = REFRESH_FAILURES
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .is_ok_and(|failures| failures.contains_key(&key));
        !exists
            || recent_refresh_failure(
                &key,
                &Self::failure_version(
                    id,
                    path,
                    size,
                    i32::try_from(file.e_orientation.unwrap_or(1)).unwrap_or(1),
                    options,
                ),
            )
            .is_none()
    }

    fn cache_file_present(
        &self,
        file: &AFile,
        library_id: &str,
        has_blob: bool,
    ) -> Result<bool, String> {
        if has_blob {
            return Ok(true);
        }
        let (Some(album), Some(key)) = (file.album_id, self.thumb_key.as_deref()) else {
            return Ok(false);
        };
        // New thumbnails live only in the sharded store (thumb_data stays NULL in
        // athumbs). Check the shard before the legacy per-file cache, otherwise
        // every rescan treats every shard-backed thumbnail as missing.
        if let Some(size) = self.thumb_size {
            if crate::t_thumb_store::contains(library_id, key, thumb_tier(size)) {
                return Ok(true);
            }
        }
        let _access = crate::t_cache_storage::access()?;
        for ext in Self::CACHE_EXTENSIONS {
            let path = Self::get_thumb_cache_path_for_key(library_id, album, key, ext)?;
            if Self::cache_path_present(&path)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn failure_version(
        file_id: i64,
        path: &str,
        size: u32,
        orientation: i32,
        options: RawDisplayOptions,
    ) -> String {
        format!(
            "{}:{}",
            source_version(path),
            Self::build_thumb_key(
                &t_config::current_library_id().unwrap_or_default(),
                file_id,
                size,
                Self::get_source_mtime(path),
                orientation,
                (t_utils::get_file_type(path) == Some(3)).then_some(options)
            )
        )
    }

    pub(crate) fn needs_refresh(
        file: &AFile,
        size: u32,
        options: RawDisplayOptions,
    ) -> Result<bool, String> {
        let Some(path) = file.file_path.as_deref() else {
            return Ok(false);
        };
        if !file.album_accessible || !t_utils::content_readable(path) {
            return Ok(false);
        }
        let id = file.id.ok_or("File id missing")?;
        let Some((thumb, has_blob)) = Self::fetch_record(id)? else {
            return Ok(true);
        };
        if thumb.error_code != 0 {
            return Ok(true);
        }
        if thumb.is_stale(path) {
            return Ok(true);
        }
        if thumb.thumb_size != Some(size as i64) {
            return Ok(true);
        }
        if thumb.raw_display_is_stale(path, i32::try_from(file.e_orientation.unwrap_or(1)).unwrap_or(1), options) {
            return Ok(true);
        }
        Ok(!thumb.cache_file_present(file, &Self::get_current_library_id(), has_blob)?)
    }

    pub fn fetch(file_id: i64) -> Result<Option<Self>, String> {
        let library_id = Self::get_current_library_id();
        Self::fetch_for_library(file_id, &library_id)
    }

    pub fn fetch_for_library(file_id: i64, library_id: &str) -> Result<Option<Self>, String> {
        let conn = open_conn()?;
        let result = conn
            .query_row(
                "SELECT id, file_id, error_code, thumb_data, thumb_key, thumb_mtime, thumb_size, updated_at
                FROM athumbs WHERE file_id = ?1",
                params![file_id],
                |row| {
                    Ok(Self {
                        id: Some(row.get(0)?),
                        file_id: row.get(1)?,
                        error_code: row.get(2)?,
                        thumb_data: row.get(3)?,
                        thumb_key: row.get(4)?,
                        thumb_mtime: row.get(5)?,
                        thumb_size: row.get(6)?,
                        updated_at: row.get(7)?,
                        thumb_data_base64: None,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        result
            .map(|mut thumb| {
                // Pixels live in the sharded store now; only rows written by an
                // older build still carry them inline in `athumbs.thumb_data`.
                if thumb.thumb_data.is_none() && thumb.error_code == 0 {
                    if let (Some(key), Some(size)) = (thumb.thumb_key.clone(), thumb.thumb_size) {
                        thumb.thumb_data =
                            crate::t_thumb_store::get(library_id, &key, u32::try_from(size.max(0)).unwrap_or(u32::MAX));
                    }
                }
                Self::hydrate_output_bytes_for_library(thumb, library_id)
            })
            .transpose()
    }

    pub fn fetch_many(file_ids: &[i64]) -> Result<HashMap<i64, Self>, String> {
        let library_id = Self::get_current_library_id();
        Self::fetch_many_for_library(file_ids, &library_id)
    }

    pub fn fetch_many_for_library(
        file_ids: &[i64],
        library_id: &str,
    ) -> Result<HashMap<i64, Self>, String> {
        if file_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let placeholders = std::iter::repeat_n("?", file_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let query = format!(
            "SELECT id, file_id, error_code, thumb_data, thumb_key, thumb_mtime, thumb_size, updated_at
            FROM athumbs WHERE file_id IN ({placeholders})"
        );
        let conn = open_conn()?;
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params_from_iter(file_ids.iter()), |row| {
                Ok(Self {
                    id: Some(row.get(0)?),
                    file_id: row.get(1)?,
                    error_code: row.get(2)?,
                    thumb_data: row.get(3)?,
                    thumb_key: row.get(4)?,
                    thumb_mtime: row.get(5)?,
                    thumb_size: row.get(6)?,
                    updated_at: row.get(7)?,
                    thumb_data_base64: None,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut thumbs = HashMap::with_capacity(file_ids.len());
        for row in rows {
            let mut thumb = row.map_err(|e| e.to_string())?;
            // Same split as the single-row path: pixels come from the sharded
            // store when the catalog row no longer carries them inline.
            if thumb.thumb_data.is_none() && thumb.error_code == 0 {
                if let (Some(key), Some(size)) = (thumb.thumb_key.clone(), thumb.thumb_size) {
                    thumb.thumb_data =
                        crate::t_thumb_store::get(library_id, &key, u32::try_from(size.max(0)).unwrap_or(u32::MAX));
                }
            }
            let thumb = Self::hydrate_output_bytes_for_library(thumb, library_id)?;
            thumbs.insert(thumb.file_id, thumb);
        }
        Ok(thumbs)
    }

    fn raw_display_is_stale(&self, file_path: &str, orientation: i32, options: RawDisplayOptions) -> bool {
        if t_utils::get_file_type(file_path) != Some(3) {
            return false;
        }
        // Preserve offline-library thumbnails; regenerate once the source returns.
        if !std::path::Path::new(file_path).is_file() { return false; }
        let key = Self::build_thumb_key(&Self::get_current_library_id(), self.file_id,
            u32::try_from(self.thumb_size.unwrap_or(512).max(1)).unwrap_or(u32::MAX), Self::get_source_mtime(file_path),
            orientation, Some(options));
        self.thumb_key.as_deref() != Some(key.as_str())
    }

    fn is_stale(&self, file_path: &str) -> bool {
        // Scan/refresh checks the requested thumbnail size separately.
        let current_mtime = Self::get_source_mtime(file_path);
        match (self.thumb_mtime, current_mtime) {
            (Some(cached_mtime), Some(source_mtime)) => cached_mtime != source_mtime,
            (None, Some(_)) => true,
            // The album root may have been temporarily renamed outside Lap.
            // Keep existing thumbnails so they work again when the path returns.
            (_, None) => false,
        }
    }

    fn fetch_thumb_key(file_id: i64) -> Result<Option<String>, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT thumb_key FROM athumbs WHERE file_id = ?1",
            params![file_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    fn create_cache_backed_thumb_for_library(
        file_id: i64,
        file_path: &str,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        prefer_embedded_raw_thumbnail: RawDisplayOptions,
        library_id: &str,
        known_duration: Option<u64>,
        seek_percent: Option<u8>,
        force_jpeg: bool,
    ) -> Result<Option<Self>, String> {
        // Reading an online-only original would download it; keep whatever is cached.
        if t_utils::is_cloud_only_path(file_path) {
            return Self::fetch_for_library(file_id, library_id);
        }
        let source_version = Self::failure_version(file_id, file_path, thumbnail_size, orientation, prefer_embedded_raw_thumbnail);
        let athumb = match Self::new_for_library(
            file_id,
            file_path,
            file_type,
            orientation,
            thumbnail_size,
            prefer_embedded_raw_thumbnail,
            library_id,
            known_duration,
            seek_percent,
            force_jpeg,
        ) {
            Ok(Some(athumb)) => athumb,
            _ => Self {
                id: None,
                file_id,
                error_code: 1,
                thumb_data: None,
                thumb_key: None,
                thumb_mtime: Self::get_source_mtime(file_path),
                thumb_size: Some(thumbnail_size as i64),
                updated_at: Some(Self::now_ts()),
                thumb_data_base64: None,
            },
        };

        if source_version != Self::failure_version(file_id, file_path, thumbnail_size, orientation, prefer_embedded_raw_thumbnail) {
            return Err("Source changed during thumbnail generation".into());
        }
        if athumb.error_code == 1 {
            remember_refresh_failure(refresh_failure_key("thumbnail", file_id),
                Self::failure_version(file_id, file_path, thumbnail_size, orientation, prefer_embedded_raw_thumbnail),
                "Thumbnail generation failed".into(), false);
            if Self::fetch_record(file_id)?.is_some_and(|(old, _)| old.error_code == 0) {
                return Ok(Some(athumb));
            }
        }
        if athumb.error_code == 0 {
            if let Ok(mut failures) = REFRESH_FAILURES.get_or_init(|| Mutex::new(HashMap::new())).lock() {
                failures.remove(&refresh_failure_key("thumbnail", file_id));
            }
            // Pixels now go straight to the sharded store via insert()
            // (thumbstore::put); a failed shard write is reported instead of
            // falling back to an inline catalog BLOB, so the legacy per-file
            // disk cache is no longer written. Existing fragments are read
            // through the hydrate fallback and moved into shards by startup
            // maintenance.
        }

        athumb.insert()?;
        Self::fetch_for_library(file_id, library_id)
    }

    /// Browsing only fills missing cache entries. Source changes and explicit
    /// invalidation markers are consumed by scan/refresh, never by cache reads.
    pub fn get_thumb_if_available(
        file_id: i64,
        file_path: &str,
        force_regenerate: bool,
        album_accessible: bool,
    ) -> Result<Option<Self>, String> {
        Self::fetch(file_id)?
            .map(|thumb| Self::resolve_fetched_thumb_if_available(
                thumb, file_path, force_regenerate, album_accessible,
            ))
            .transpose()
            .map(Option::flatten)
    }

    pub fn resolve_fetched_thumb_if_available(
        thumbnail: Self,
        file_path: &str,
        force_regenerate: bool,
        album_accessible: bool,
    ) -> Result<Option<Self>, String> {
        // Legacy rows have no cache bytes. Let browsing refill them when the original is readable.
        if thumbnail.error_code == 2 {
            return Ok(None);
        }
        if !album_accessible {
            return Ok(Some(thumbnail));
        }
        if t_utils::is_cloud_only_path(file_path) {
            return Ok(Some(thumbnail));
        }
        if force_regenerate {
            return Ok(if t_utils::content_readable(file_path) { None } else { Some(thumbnail) });
        }
        Ok((thumbnail.error_code != 0
            || thumbnail.thumb_data.as_ref().is_some_and(|data| !data.is_empty()))
            .then_some(thumbnail))
    }

    pub fn schedule_background_generation_for_library(
        app_handle: tauri::AppHandle,
        file_id: i64,
        file_path: String,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        prefer_embedded_raw_thumbnail: RawDisplayOptions,
        album_id: i64,
        force_regenerate: bool,
        seek_percent: Option<u8>,
    ) {
        if !t_utils::album_accessible(album_id) {
            return;
        }
        if !Self::try_begin_background_task(file_id, thumbnail_size) {
            return;
        }

        let library_id = Self::get_current_library_id();
        tauri::async_runtime::spawn(async move {
            let Ok(_generation_permit) =
                thumb_background_generation_permits().acquire_owned().await
            else {
                Self::finish_background_task(file_id, thumbnail_size);
                return;
            };
            let event_library = library_id.clone();
            let generated = tauri::async_runtime::spawn_blocking(move || {
                crate::t_cmds::with_current_library(&library_id, || {
                    let had_cache = Self::fetch_record(file_id)?.is_some();
                    let result = Self::get_or_create_thumb(
                        file_id,
                        &file_path,
                        file_type,
                        orientation,
                        thumbnail_size,
                        prefer_embedded_raw_thumbnail,
                        force_regenerate,
                        None,
                        seek_percent,
                        false,
                    )?;
                    Ok((result, had_cache))
                })
            })
            .await;
            if let Ok(Ok((_, had_cache))) = generated {
                if album_id > 0 {
                    let _ = app_handle.emit("thumbnail_ready", serde_json::json!({
                        "library_id": event_library, "album_id": album_id, "file_ids": [file_id], "invalidate": force_regenerate || had_cache, "metadata_changed": false,
                    }));
                }
            }
            Self::finish_background_task(file_id, thumbnail_size);
        });
    }

    /// get or create a thumbnail
    pub(crate) fn refresh_file_and_thumbnail(
        file_id: i64,
        size: u32,
        options: RawDisplayOptions,
        force_metadata: bool,
    ) -> Result<(MetadataRefresh, Option<String>), String> {
        Self::with_generation_guard(file_id, size, || {
            let mut refresh = AFile::refresh_metadata(file_id, force_metadata)?;
            if refresh.skipped {
                return Ok((refresh, None));
            }
            let needed = match Self::needs_refresh(&refresh.file, size, options) {
                Ok(needed) => needed,
                Err(error) => return Ok((refresh, Some(error))),
            };
            let error = if needed {
                let file = &refresh.file;
                match Self::get_or_create_thumb_locked(
                    file_id,
                    file.file_path.as_deref().unwrap_or_default(),
                    file.file_type.unwrap_or(0),
                    i32::try_from(file.e_orientation.unwrap_or(1)).unwrap_or(1),
                    size,
                    options,
                    true,
                    file.duration.map(|d| d as u64),
                    None,
                    false,
                ) {
                    Ok(Some(thumb)) if thumb.error_code != 1 => {
                        refresh.file.has_thumbnail = Some(true);
                        None
                    }
                    Ok(_) => Some("Thumbnail generation failed".into()),
                    Err(error) => Some(error),
                }
            } else {
                None
            };
            Ok((refresh, error))
        })
    }

    pub fn get_or_create_thumb(
        file_id: i64,
        file_path: &str,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        prefer_embedded_raw_thumbnail: RawDisplayOptions,
        force_regenerate: bool,
        known_duration: Option<u64>,
        seek_percent: Option<u8>,
        force_jpeg: bool,
    ) -> Result<Option<Self>, String> {
        let before = Self::fetch_record(file_id)?.and_then(|(t, _)| t.id);
        Self::with_generation_guard(file_id, thumbnail_size, || {
            let file = AFile::get_file_info(file_id)?.ok_or("File not found")?;
            let current = Self::fetch_record(file_id)?.and_then(|(t, _)| t.id);
            Self::get_or_create_thumb_locked(
                file_id,
                file.file_path.as_deref().unwrap_or(file_path),
                file.file_type.unwrap_or(file_type),
                i32::try_from(file.e_orientation.unwrap_or(orientation.max(1) as u32)).unwrap_or(1),
                thumbnail_size,
                prefer_embedded_raw_thumbnail,
                force_regenerate && before == current,
                file.duration.map(|d| d as u64).or(known_duration),
                seek_percent,
                force_jpeg,
            )
        })
    }

    fn get_or_create_thumb_locked(
        file_id: i64,
        file_path: &str,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        options: RawDisplayOptions,
        force: bool,
        duration: Option<u64>,
        seek: Option<u8>,
        force_jpeg: bool,
    ) -> Result<Option<Self>, String> {
        let accessible = Self::get_file_album_id(file_id)?.is_none_or(t_utils::album_accessible);
        if !accessible || !t_utils::content_readable(file_path) {
            return Self::fetch(file_id);
        }
        if !force
            && recent_refresh_failure(
                &refresh_failure_key("thumbnail", file_id),
                &Self::failure_version(file_id, file_path, thumbnail_size, orientation, options),
            )
            .is_some()
        {
            return Self::fetch(file_id);
        }
        if !force {
            if let Some(thumb) = Self::get_thumb_if_available(
                file_id,
                file_path,
                false,
                accessible,
            )? {
                return Ok(Some(thumb));
            }
        }
        Self::create_cache_backed_thumb_for_library(
            file_id,
            file_path,
            file_type,
            orientation,
            thumbnail_size,
            options,
            &Self::get_current_library_id(),
            duration,
            seek,
            force_jpeg,
        )
    }

    fn fetch_thumb_identity(file_id: i64) -> Result<Option<(String, Option<i64>)>, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT thumb_key, thumb_size FROM athumbs
             WHERE file_id = ?1 AND thumb_key IS NOT NULL",
            params![file_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// delete a thumbnail from db
    pub fn delete(file_id: i64) -> Result<usize, String> {
        let library_id = Self::get_current_library_id();
        let identity = Self::fetch_thumb_identity(file_id).unwrap_or(None);
        if let Some((key, _)) = identity.as_ref() {
            if let Ok(Some(file)) = AFile::get_file_info(file_id) {
                if let Some(album_id) = file.album_id {
                    Self::delete_thumb_cache_for_key(&library_id, album_id, key);
                }
            }
        }
        let conn = open_conn()?;
        let result = conn
            .execute("DELETE FROM athumbs WHERE file_id = ?1", params![file_id])
            .map_err(|e| e.to_string())?;
        drop(conn);
        if let Some((key, Some(size))) = identity {
            crate::t_thumb_store::remove(&library_id, &key, thumb_tier(size));
        }
        Ok(result)
    }

    /// get the thumbnail count of the folder
    pub fn get_folder_thumb_count(file_type: i64, folder_id: i64) -> Result<i64, String> {
        let conn = open_conn()?;

        let mut conditions: Vec<String> = Vec::new();
        let mut params: Vec<&dyn rusqlite::ToSql> = Vec::new();

        conditions.push("a.folder_id = ?".to_string());
        params.push(&folder_id);
        conditions.push(AFile::live_photo_companion_exclusion_condition());

        if let Some(condition) = AFile::build_browser_file_type_condition(file_type) {
            conditions.push(condition);
        }

        let mut query =
            "SELECT COUNT(b.id) FROM afiles a JOIN athumbs b ON a.id = b.file_id".to_string();
        if !conditions.is_empty() {
            query.push_str(" WHERE ");
            query.push_str(&conditions.join(" AND "));
        }

        let result = conn
            .query_row(&query, rusqlite::params_from_iter(params), |row| row.get(0))
            .map_err(|e| e.to_string())?;

        Ok(result)
    }
}

/// Define the Tag struct
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ATag {
    pub id: i64,
    pub name: String,
    pub count: Option<i64>,
    pub parent_id: Option<i64>,
    pub path: String,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ATagSelectionCount {
    pub tag_id: i64,
    pub count: i64,
}

#[derive(Debug, Serialize)]
pub struct ATagFileState {
    pub file_id: i64,
    pub has_tags: bool,
}

impl ATag {
    /// Function to construct `Self` from a database row
    fn from_row(row: &rusqlite::Row) -> Result<Self, rusqlite::Error> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            count: row.get(2)?,
            parent_id: row.get(3)?,
            path: row.get(4)?,
            source: row.get(5)?,
        })
    }

    pub fn add(name: &str, parent_id: Option<i64>) -> Result<Self, String> {
        let name = crate::t_tags::validate_name(name)?;
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        crate::t_tags::ensure_parent(&tx, parent_id)?;
        if crate::t_tags::find(&tx, name, parent_id)?.is_some() {
            return Err("A tag with this name already exists at this level".into());
        }
        tx.execute(
            "INSERT INTO atags(name,parent_id) VALUES(?1,?2)",
            params![name, parent_id],
        )
        .map_err(|e| e.to_string())?;
        let id = tx.last_insert_rowid();
        let path = crate::t_tags::path(&tx, id)?;
        crate::t_tags::clear_deleted_path(&tx, &path, parent_id.is_none())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(Self {
            id,
            name: name.into(),
            parent_id,
            path,
            count: Some(0),
            source: None,
        })
    }

    pub fn move_tag(id: i64, parent: Option<i64>) -> Result<(), String> {
        crate::t_tags::move_on(&*open_conn()?, id, parent)
    }

    /// Get all tags from the db
    pub fn get_all(sort: i64) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let order_clause = match sort {
            1 => "atags.name COLLATE NOCASE DESC",
            _ => "atags.name COLLATE NOCASE ASC",
        };
        let query = format!("{} SELECT atags.id,atags.name,0,atags.parent_id,paths.path,atags.source FROM atags JOIN paths ON paths.id=atags.id ORDER BY {order_clause},atags.id", crate::t_tags::PATHS);
        let mut stmt = conn.prepare(query.as_str()).map_err(|e| e.to_string())?;

        let tags_iter = stmt
            .query_map([], Self::from_row)
            .map_err(|e| e.to_string())?;

        let mut tags = Vec::new();
        for tag in tags_iter {
            tags.push(tag.map_err(|e| e.to_string())?);
        }
        Ok(tags)
    }

    /// Count visible files for every tag in one grouped query.
    pub fn get_counts() -> Result<HashMap<i64, i64>, String> {
        Self::get_counts_on(&*open_conn()?)
    }

    fn get_counts_on(conn: &Connection) -> Result<HashMap<i64, i64>, String> {
        let query = format!(
            "WITH RECURSIVE tree(root,id) AS (
                SELECT id,id FROM atags UNION ALL SELECT tree.root,t.id FROM atags t JOIN tree ON t.parent_id=tree.id)
             SELECT tree.root, COUNT(DISTINCT a.id)
             FROM tree JOIN afile_tags ft ON ft.tag_id=tree.id
             JOIN afiles a ON a.id = ft.file_id
             JOIN afolders b ON b.id = a.folder_id
             WHERE {}{} AND {}
             GROUP BY tree.root",
            AFile::live_photo_companion_exclusion_condition(),
            AFile::album_filter_sql("a"),
            AFile::search_exclusion_condition("b"),
        );
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashMap<_, _>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Full paths disambiguate equal names in different branches.
    pub fn get_name(tag_id: i64) -> Result<String, String> {
        crate::t_tags::path(&*open_conn()?, tag_id)
    }

    /// Get all tags for a specific file
    pub fn get_tags_for_file(file_id: i64) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let query = format!("{} SELECT paths.id,paths.name,0,paths.parent_id,paths.path,atags.source FROM paths JOIN atags ON atags.id=paths.id WHERE paths.ancestor_id IS NULL ORDER BY paths.path COLLATE NOCASE,paths.id", crate::t_tags::FILE_PATHS);
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;

        let tags_iter = stmt
            .query_map(params![file_id], Self::from_row)
            .map_err(|e| e.to_string())?;

        let mut tags = Vec::new();
        for tag in tags_iter {
            tags.push(tag.map_err(|e| e.to_string())?);
        }
        Ok(tags)
    }

    /// Add a tag to a file.
    pub fn add_tag_to_file(file_id: i64, tag_id: i64) -> Result<(), String> {
        let conn = open_conn()?;
        conn.execute(
            "INSERT OR IGNORE INTO afile_tags (file_id, tag_id) VALUES (?1, ?2)",
            params![file_id, tag_id],
        )
        .map_err(|e| e.to_string())?;

        // Update has_tags in afiles table
        conn.execute(
            "UPDATE afiles SET has_tags = 1 WHERE id = ?1",
            params![file_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Remove a tag from a file
    pub fn remove_tag_from_file(file_id: i64, tag_id: i64) -> Result<usize, String> {
        let conn = open_conn()?;
        let result = conn
            .execute(
                "DELETE FROM afile_tags WHERE file_id = ?1 AND tag_id = ?2",
                params![file_id, tag_id],
            )
            .map_err(|e| e.to_string())?;

        // Check if the file still has any tags
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM afile_tags WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;

        if count == 0 {
            // If no tags left, set has_tags to false
            conn.execute(
                "UPDATE afiles SET has_tags = 0 WHERE id = ?1",
                params![file_id],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(result)
    }

    pub fn get_selection_counts(file_ids: &[i64]) -> Result<Vec<ATagSelectionCount>, String> {
        if file_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "CREATE TEMP TABLE IF NOT EXISTS selected_file_ids (id INTEGER PRIMARY KEY)",
            [],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM selected_file_ids", [])
            .map_err(|e| e.to_string())?;
        populate_selected_file_ids(&tx, file_ids)?;

        let counts = {
            let mut stmt = tx
                .prepare(
                    "SELECT ft.tag_id, COUNT(*)
                     FROM afile_tags ft
                     INNER JOIN selected_file_ids selected ON selected.id = ft.file_id
                     GROUP BY ft.tag_id",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(ATagSelectionCount {
                        tag_id: row.get(0)?,
                        count: row.get(1)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };

        tx.execute("DELETE FROM selected_file_ids", [])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(counts)
    }

    pub fn apply_to_files(
        file_ids: &[i64],
        add_tag_ids: &[i64],
        remove_tag_ids: &[i64],
    ) -> Result<Vec<ATagFileState>, String> {
        if file_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut add_stmt = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO afile_tags (file_id, tag_id) VALUES (?1, ?2)",
                )
                .map_err(|e| e.to_string())?;
            let mut remove_stmt = tx
                .prepare_cached("DELETE FROM afile_tags WHERE file_id = ?1 AND tag_id = ?2")
                .map_err(|e| e.to_string())?;
            for file_id in file_ids {
                for tag_id in add_tag_ids {
                    add_stmt
                        .execute(params![file_id, tag_id])
                        .map_err(|e| e.to_string())?;
                }
                for tag_id in remove_tag_ids {
                    remove_stmt
                        .execute(params![file_id, tag_id])
                        .map_err(|e| e.to_string())?;
                }
            }
        }

        let mut states = Vec::with_capacity(file_ids.len());
        {
            let mut update_stmt = tx
                .prepare_cached(
                    "UPDATE afiles
                    SET has_tags = EXISTS (
                        SELECT 1 FROM afile_tags WHERE afile_tags.file_id = afiles.id
                    )
                    WHERE id = ?1",
                )
                .map_err(|e| e.to_string())?;
            let mut state_stmt = tx
                .prepare_cached("SELECT COALESCE(has_tags, 0) FROM afiles WHERE id = ?1")
                .map_err(|e| e.to_string())?;
            for file_id in file_ids {
                update_stmt
                    .execute(params![file_id])
                    .map_err(|e| e.to_string())?;
                let has_tags = state_stmt
                    .query_row(params![file_id], |row| row.get(0))
                    .map_err(|e| e.to_string())?;
                states.push(ATagFileState {
                    file_id: *file_id,
                    has_tags,
                });
            }
        }

        tx.commit().map_err(|e| e.to_string())?;
        Ok(states)
    }

    /// Delete a tag from the database. This will also remove all its associations with files.
    pub fn delete(tag_id: i64) -> Result<usize, String> {
        Self::delete_batch(&[tag_id])
    }

    /// Delete multiple tags and their subtrees in a single transaction.
    pub fn delete_batch(tag_ids: &[i64]) -> Result<usize, String> {
        if tag_ids.is_empty() {
            return Ok(0);
        }
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut file_ids = std::collections::HashSet::new();
        let mut deleted = 0usize;
        for &tag_id in tag_ids {
            if !tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM atags WHERE id=?1)",
                    [tag_id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(|e| e.to_string())?
            {
                continue;
            }
            crate::t_tags::remember_deleted_subtree(&tx, tag_id)?;
            {
                let mut stmt = tx
                    .prepare(&format!(
                        "{} SELECT DISTINCT ft.file_id FROM afile_tags ft JOIN descendants d ON d.id=ft.tag_id",
                        crate::t_tags::DESCENDANTS
                    ))
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(params![tag_id], |row| row.get::<_, i64>(0))
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    file_ids.insert(row.map_err(|e| e.to_string())?);
                }
            }
            deleted += tx
                .execute("DELETE FROM atags WHERE id = ?1", params![tag_id])
                .map_err(|e| e.to_string())?;
        }
        if deleted > 0 && !file_ids.is_empty() {
            let mut stmt = tx
                .prepare_cached(
                    "UPDATE afiles
                     SET has_tags = EXISTS (
                         SELECT 1 FROM afile_tags WHERE afile_tags.file_id = afiles.id
                     )
                     WHERE id = ?1",
                )
                .map_err(|e| e.to_string())?;
            for file_id in file_ids {
                stmt.execute(params![file_id]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(deleted)
    }

    /// Rename the node and protect all descendant paths from automatic import.
    pub fn rename(tag_id: i64, new_name: &str) -> Result<usize, String> {
        let name = crate::t_tags::validate_name(new_name)?;
        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let parent: Option<i64> = tx
            .query_row("SELECT parent_id FROM atags WHERE id=?1", [tag_id], |r| {
                r.get(0)
            })
            .map_err(|e| e.to_string())?;
        if crate::t_tags::find(&tx, name, parent)?.is_some_and(|id| id != tag_id) {
            return Err("A tag with this name already exists at this level".into());
        }
        crate::t_tags::protect_subtree(&tx, tag_id)?;
        let result = tx
            .execute(
                "UPDATE atags SET name=?1 WHERE id=?2",
                params![name, tag_id],
            )
            .map_err(|e| e.to_string())?;
        crate::t_tags::clear_deleted_subtree(&tx, tag_id)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(result)
    }
}




/// Build `UPDATE <table> SET <column> = ?1 WHERE id = ?2` for the three
/// `update_column` helpers. Both names are interpolated into the SQL text, so
/// they must be bare lower-case identifiers: the values stay parameterized and
/// the identifiers cannot smuggle in extra clauses (audit item M2).
fn update_column_statement(table: &str, column: &str) -> Result<String, String> {
    fn is_identifier(text: &str) -> bool {
        !text.is_empty()
            && text.len() <= 64
            && text
                .bytes()
                .enumerate()
                .all(|(index, byte)| byte.is_ascii_lowercase() || byte == b'_' || (index > 0 && byte.is_ascii_digit()))
    }
    if !is_identifier(table) || !is_identifier(column) {
        return Err(format!("refusing a non-identifier column name: {table}.{column}"));
    }
    Ok(format!("UPDATE {table} SET {column} = ?1 WHERE id = ?2"))
}

/// get connection to the db
static CONN_POOL: Mutex<Vec<(String, Connection)>> = Mutex::new(Vec::new());
/// The pool has no hard cap; it grows with peak worker concurrency. Warn once when
/// idle connections pile up so a runaway worker count shows up in the log.
const POOL_HIGH_WATER: usize = 32;
static POOL_HIGH_WATER_REPORTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Path of the library db currently known to be corrupt. Corruption state is stored per-path
/// (not a bare bool) so `is_database_corrupted()` is always relative to the *current* library:
/// when the current library changes (switch / remove / hide), a stale mark for another path no
/// longer matches, so a healthy library is never falsely reported as corrupt.
static CORRUPTED_DB_PATH: Mutex<Option<String>> = Mutex::new(None);

/// Message returned when the current library is flagged corrupt. Shared so callers (e.g.
/// switch_library) can decide from the returned error itself instead of re-reading the global flag.
pub const DB_CORRUPTED_MSG: &str = "Database is corrupted. Please switch to another library.";

/// Lock the corruption mark, recovering the guard if the mutex was poisoned. The guarded value is
/// a plain `Option<String>` that is always safe to read, so a poison must never fail *open* into
/// reporting a known-corrupt library as healthy.
fn corrupted_path_guard() -> std::sync::MutexGuard<'static, Option<String>> {
    CORRUPTED_DB_PATH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Cheap, path-relative corruption check for the hot `open_conn` path: the caller has already
/// resolved the current db path, so this does no config read (just a mutex + string compare).
fn is_path_corrupted(path: &str) -> bool {
    corrupted_path_guard().as_deref() == Some(path)
}

pub fn is_database_corrupted() -> bool {
    match t_storage::get_current_db_path() {
        Ok(path) => is_path_corrupted(&path),
        Err(e) => {
            // This bool is the sole signal behind the startup guards and the UI banner; a transient
            // config-read failure must be diagnosable rather than silently reported as healthy.
            crate::t_log::lap_warn!("is_database_corrupted: failed to resolve current db path: {e}");
            false
        }
    }
}

fn mark_db_corrupted(path: &str) {
    *corrupted_path_guard() = Some(path.to_string());
}

fn clear_db_corrupted(path: &str) {
    let mut guard = corrupted_path_guard();
    if guard.as_deref() == Some(path) {
        *guard = None;
    }
}

/// Check existing data pages before migrations; never modify or rebuild the database.
fn database_is_corrupt(path: &str) -> Result<bool, String> {
    let check = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|conn| {
            conn.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))
        });
    match check {
        Ok(result) => Ok(result != "ok"),
        Err(error) if matches!(error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
        ) => Ok(true),
        Err(error) => Err(error.to_string()),
    }
}

/// Detect corruption errors surfaced by initialization after the integrity check.
fn is_corruption_error(err: &str) -> bool {
    let err = err.to_lowercase();
    err.contains("database disk image is malformed") || err.contains("file is not a database")
}

/// A pooled connection that returns to the global pool on Drop.
pub(crate) struct PooledConn(
    Option<(String, Connection)>,
    t_storage::DbConnectionLease,
    Arc<crate::metadata::xmp::writeback::QueueNotification>,
);

impl PooledConn {
    fn new(mut entry: (String, Connection), lease: t_storage::DbConnectionLease) -> Self {
        let notification = crate::metadata::xmp::writeback::observe_queue(&mut entry.1);
        Self(Some(entry), lease, notification)
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_DB_PATH: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

impl Drop for PooledConn {
    fn drop(&mut self) {
        if let Some((path, _)) = &self.0 {
            self.2.returned(path);
        }
        #[cfg(test)]
        if TEST_DB_PATH.with(|path| path.borrow().is_some()) {
            return;
        }
        if let Some(entry) = self.0.take() {
            if let Ok(mut pool) = CONN_POOL.lock() {
                pool.push(entry);
                if pool.len() > POOL_HIGH_WATER
                    && !POOL_HIGH_WATER_REPORTED.swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    crate::t_log::lap_warn!("sqlite connection pool holds {} idle connections", pool.len());
                }
            }
        }
    }
}

impl Deref for PooledConn {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.0.as_ref().unwrap().1
    }
}

impl DerefMut for PooledConn {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.0.as_mut().unwrap().1
    }
}

fn setup_conn(conn: &Connection) -> Result<(), String> {
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("Failed to set SQLite busy timeout: {e}"))?;
    conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
        row.get::<_, String>(0)
    })
    .map_err(|e| format!("Failed to enable WAL mode: {e}"))?;
    conn.execute("PRAGMA synchronous = NORMAL", [])
        .map_err(|e| format!("Failed to set SQLite synchronous mode: {e}"))?;
    conn.execute("PRAGMA foreign_keys = ON", [])
        .map_err(|e| format!("Failed to enable foreign keys: {e}"))?;
    Ok(())
}

fn create_conn() -> Result<(String, Connection), String> {
    let path = t_storage::get_current_db_path()
        .map_err(|e| format!("Failed to get the database file path: {e}"))?;
    let conn = Connection::open(&path)
        .map_err(|e| format!("Failed to open database connection: {e}"))?;
    setup_conn(&conn)?;
    Ok((path, conn))
}

pub(crate) fn clear_conn_pool() {
    if let Ok(mut pool) = CONN_POOL.lock() {
        pool.clear();
    }
    invalidate_search_index_cache();
}

/// Cached answer of "does the current catalog have the FTS5 search index",
/// keyed by the database file it was computed for.
static SEARCH_INDEX_CACHE: Mutex<Option<(String, bool)>> = Mutex::new(None);

/// Identity of the catalog in use, used as the cache key. Tests that swap
/// `TEST_DB_PATH` must not read another catalog's cache entry.
fn current_db_key() -> Option<String> {
    #[cfg(test)]
    if let Some(path) = TEST_DB_PATH.with(|path| path.borrow().clone()) {
        return Some(path);
    }
    t_storage::get_current_db_path().ok()
}

/// Drop the cached FTS5 answer, e.g. after the search-index migration created it.
pub(crate) fn invalidate_search_index_cache() {
    if let Ok(mut cache) = SEARCH_INDEX_CACHE.lock() {
        *cache = None;
    }
}

pub(crate) fn open_conn() -> Result<PooledConn, String> {
    let lease = t_storage::DbConnectionLease::acquire()?;
    #[cfg(test)]
    if let Some(path) = TEST_DB_PATH.with(|path| path.borrow().clone()) {
        let conn = Connection::open(&path).map_err(|e| e.to_string())?;
        setup_conn(&conn)?;
        return Ok(PooledConn::new((path, conn), lease));
    }
    let current_path = t_storage::get_current_db_path()
        .map_err(|e| format!("Failed to get the database file path: {e}"))?;
    if is_path_corrupted(&current_path) {
        return Err(DB_CORRUPTED_MSG.to_string());
    }
    if let Ok(mut pool) = CONN_POOL.lock() {
        // Only reuse connections pointing to the same DB file
        while let Some((path, conn)) = pool.pop() {
            if path == current_path {
                return Ok(PooledConn::new((path, conn), lease));
            }
            // Stale connection for a different library — drop it
        }
    }
    Ok(PooledConn::new(create_conn()?, lease))
}

/// create all tables if not exists
pub fn create_db() -> Result<(), String> {
    let _lease = t_storage::DbConnectionLease::acquire()?;
    let path = t_storage::get_current_db_path()?;
    // Re-evaluating this library: clear any stale corrupt mark for it before checking.
    clear_db_corrupted(&path);
    if Path::new(&path).exists() {
        // An inconclusive pre-check (Err) must NOT abort: a read-only quick_check can fail on a
        // perfectly healthy WAL db that needs recovery after an unclean shutdown. Fall through to
        // create_db_internal, which opens read-write (running WAL recovery + migrations) and whose
        // is_corruption_error fallback below still catches genuine corruption.
        match database_is_corrupt(&path) {
            Ok(true) => {
                crate::t_log::lap_warn!("create_db: corruption detected for '{path}'");
                mark_db_corrupted(&path);
                return Err(DB_CORRUPTED_MSG.to_string());
            }
            Ok(false) => {}
            Err(e) => {
                crate::t_log::lap_warn!("create_db: integrity pre-check skipped ({e}); falling back to migration open")
            }
        }
    }
    // Catch page-level corruption that surfaces while the migrations open the db read-write, so
    // the flag is raised and the UI shows the switch-library banner instead of raw errors.
    match create_db_internal() {
        Ok(()) => {
            crate::metadata::xmp::writeback::database_changed(&path);
            Ok(())
        }
        Err(err) if is_corruption_error(&err) => {
            crate::t_log::lap_warn!("create_db: database corruption detected for '{path}': {err}");
            mark_db_corrupted(&path);
            Err(DB_CORRUPTED_MSG.to_string())
        }
        Err(err) => Err(err),
    }
}

fn create_db_internal() -> Result<(), String> {
    let conn = open_conn()?;

    // albums table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS albums (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            path TEXT NOT NULL,
            created_at INTEGER,
            modified_at INTEGER,
            display_order_id INTEGER,
            cover_file_id INTEGER,
            description TEXT,
            indexed INTEGER DEFAULT 0,
            total INTEGER DEFAULT 0,
            skipped_count INTEGER NOT NULL DEFAULT 0,
            skipped_size INTEGER NOT NULL DEFAULT 0,
            failed_count INTEGER NOT NULL DEFAULT 0,
            failed_size INTEGER NOT NULL DEFAULT 0,
            merged_count INTEGER NOT NULL DEFAULT 0,
            merged_size INTEGER NOT NULL DEFAULT 0,
            last_scan_time INTEGER DEFAULT 0
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_albums_name ON albums(name)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_albums_path ON albums(path)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // folders table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS afolders (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            album_id INTEGER NOT NULL,
            name TEXT NOT NULL,
            path TEXT NOT NULL,
            created_at INTEGER,
            modified_at INTEGER,
            is_favorite INTEGER,
            is_excluded_from_search INTEGER DEFAULT 0,
            has_subfolders INTEGER,
            inode INTEGER,
            FOREIGN KEY (album_id) REFERENCES albums(id) ON DELETE CASCADE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afolders_album_id ON afolders(album_id)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afolders_name ON afolders(name)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afolders_path ON afolders(path)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afolders_is_favorite ON afolders(is_favorite)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // files table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS afiles (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            folder_id INTEGER NOT NULL,
            name TEXT NOT NULL,
            name_pinyin TEXT,
            size INTEGER NOT NULL,
            file_type INTEGER,
            format_label TEXT,
            created_at INTEGER,
            modified_at INTEGER,
            inode INTEGER,
            taken_date INTEGER,
            width INTEGER,
            height INTEGER,
            duration INTEGER,
            icc_profile TEXT,
            color_space TEXT,
            bit_depth INTEGER,
            is_favorite INTEGER,
            rating INTEGER NOT NULL DEFAULT 0,
            culling_flag INTEGER NOT NULL DEFAULT 0,
            rotate INTEGER,
            comments TEXT,
            has_tags INTEGER,
            has_faces INTEGER DEFAULT 0,
            e_make TEXT,
            e_model TEXT,
            e_lens_make TEXT,
            e_lens_model TEXT,
            e_date_time TEXT,
            e_exposure_bias TEXT,
            e_exposure_time TEXT,
            e_f_number TEXT,
            e_focal_length TEXT,
            e_iso_speed TEXT,
            e_flash TEXT,
            e_orientation INTEGER,
            e_title TEXT,
            e_headline TEXT,
            e_description TEXT,
            e_artist TEXT,
            e_copyright TEXT,
            e_software TEXT,
            gps_latitude REAL,
            gps_longitude REAL,
            gps_altitude REAL,
            geo_name TEXT,
            geo_admin1 TEXT,
            geo_admin2 TEXT,
            geo_cc TEXT,
            e_sublocation TEXT,
            e_city TEXT,
            e_state TEXT,
            e_country TEXT,
            e_country_code TEXT,
            embeds BLOB,
            last_scan_time INTEGER DEFAULT 0,
            content_identifier TEXT,
            media_subtype TEXT,
            live_photo_video_id INTEGER,
            motion_photo_offset INTEGER,
            cloud_only INTEGER NOT NULL DEFAULT 0,
            metadata_pending INTEGER NOT NULL DEFAULT 0,
            FOREIGN KEY (folder_id) REFERENCES afolders(id) ON DELETE CASCADE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_folder_id ON afiles(folder_id)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_name ON afiles(name)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_name_pinyin ON afiles(name_pinyin)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_file_type ON afiles(file_type)",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_taken_date ON afiles(taken_date)",
        [],
    )
    .map_err(|e| e.to_string())?;
    // Map viewport queries filter by both coordinates. Keep non-geotagged media
    // out of this index so large libraries stay responsive while panning.
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_gps_coordinates
         ON afiles(gps_latitude, gps_longitude)
         WHERE gps_latitude IS NOT NULL AND gps_longitude IS NOT NULL",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_is_favorite ON afiles(is_favorite)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_has_tags ON afiles(has_tags)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Migration: Add has_faces column if it doesn't exist
    // We try to add it, if it fails it likely exists.
    // Ideally we should check strict versioning but for now this is robust enough for simple addition.
    let _ = conn.execute(
        "ALTER TABLE afiles ADD COLUMN has_faces INTEGER DEFAULT 0",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE afiles ADD COLUMN rating INTEGER NOT NULL DEFAULT 0",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE afiles ADD COLUMN culling_flag INTEGER NOT NULL DEFAULT 0",
        [],
    );

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_rating ON afiles(rating)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_culling_flag ON afiles(culling_flag)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Create index for has_faces
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_has_faces ON afiles(has_faces)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_make_model ON afiles(e_make, e_model)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_lens_make_model ON afiles(e_lens_make, e_lens_model)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_artist ON afiles(e_artist COLLATE NOCASE)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_geo_name ON afiles(geo_name)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_geo_admin1 ON afiles(geo_admin1)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_geo_admin2 ON afiles(geo_admin2)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_geo_cc ON afiles(geo_cc)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // file thumbnail table
    // NOTE: New columns (thumb_key, thumb_mtime, thumb_size, updated_at) are added
    // by migration v3. They are included here so that fresh databases get the full
    // schema immediately; for existing databases CREATE TABLE IF NOT EXISTS is a
    // no-op and migration v3 will ALTER TABLE to add them.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS athumbs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            file_id INTEGER NOT NULL UNIQUE,
            error_code INTEGER NOT NULL,
            thumb_data BLOB,
            thumb_key TEXT,
            thumb_mtime INTEGER,
            thumb_size INTEGER,
            updated_at INTEGER,
            FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_athumbs_file_id ON athumbs(file_id)",
        [],
    )
    .map_err(|e| e.to_string())?;
    // thumb_key index: may fail on pre-migration DBs where the column doesn't
    // exist yet. Migration v3 will create it after adding the column.
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_athumbs_thumb_key ON athumbs(thumb_key)",
        [],
    );

    // tags table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS atags (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    // file_tags table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS afile_tags (
            file_id INTEGER NOT NULL,
            tag_id INTEGER NOT NULL,
            PRIMARY KEY (file_id, tag_id),
            FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE,
            FOREIGN KEY (tag_id) REFERENCES atags(id) ON DELETE CASCADE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afile_tags_file_id ON afile_tags(file_id)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afile_tags_tag_id ON afile_tags(tag_id)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // collections table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS acollections (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            sort_order INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_acollections_sort ON acollections(sort_order, id)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // collection files table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS acollections_files (
            collection_id INTEGER NOT NULL,
            file_id INTEGER NOT NULL,
            added_at INTEGER NOT NULL,
            PRIMARY KEY (collection_id, file_id),
            FOREIGN KEY (collection_id) REFERENCES acollections(id) ON DELETE CASCADE,
            FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_acollections_files_file ON acollections_files(file_id)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_acollections_files_collection_added ON acollections_files(collection_id, added_at DESC, file_id)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // persons table (for face recognition)
    conn.execute(
        "CREATE TABLE IF NOT EXISTS persons (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT,
            cover_face_id INTEGER,
            thumbnail BLOB,
            created_at INTEGER
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Migration: add thumbnail column if not exists (for existing databases)
    let _ = conn.execute("ALTER TABLE persons ADD COLUMN thumbnail BLOB", []);
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_persons_name ON persons(name)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // faces table (for face recognition)
    conn.execute(
        "CREATE TABLE IF NOT EXISTS faces (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            file_id INTEGER NOT NULL,
            bbox TEXT,
            embedding BLOB,
            person_id INTEGER,
            created_at INTEGER,
            FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE,
            FOREIGN KEY (person_id) REFERENCES persons(id) ON DELETE SET NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_faces_file_id ON faces(file_id)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_faces_person_id ON faces(person_id)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // file hashes table (for deduplication)
    conn.execute(
        "CREATE TABLE IF NOT EXISTS file_hashes (
            file_id INTEGER PRIMARY KEY,
            hash TEXT NOT NULL,
            content_hash TEXT,
            file_size INTEGER NOT NULL,
            mtime INTEGER NOT NULL,
            computed_at INTEGER NOT NULL,
            FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    let has_content_hash: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('file_hashes') WHERE name = 'content_hash')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if !has_content_hash {
        conn.execute("ALTER TABLE file_hashes ADD COLUMN content_hash TEXT", [])
            .map_err(|e| e.to_string())?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_file_hashes_hash_size ON file_hashes(hash, file_size)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_file_hashes_content_hash ON file_hashes(content_hash) WHERE content_hash IS NOT NULL",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_file_hashes_mtime ON file_hashes(mtime)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // duplicate groups table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS duplicate_groups (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            hash TEXT NOT NULL,
            file_size INTEGER NOT NULL,
            file_count INTEGER NOT NULL,
            total_size INTEGER NOT NULL,
            reviewed INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS uidx_duplicate_groups_hash_size ON duplicate_groups(hash, file_size)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // duplicate group items table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS duplicate_group_items (
            group_id INTEGER NOT NULL,
            file_id INTEGER NOT NULL,
            is_keep INTEGER NOT NULL DEFAULT 0,
            is_selected INTEGER NOT NULL DEFAULT 0,
            score REAL NOT NULL DEFAULT 0,
            PRIMARY KEY (group_id, file_id),
            FOREIGN KEY (group_id) REFERENCES duplicate_groups(id) ON DELETE CASCADE,
            FOREIGN KEY (file_id) REFERENCES afiles(id) ON DELETE CASCADE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_dup_items_group ON duplicate_group_items(group_id)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_dup_items_file ON duplicate_group_items(file_id)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Run schema migrations after base tables are ensured.
    crate::t_migration::check_and_migrate(&conn)?;
    crate::metadata::xmp::initialize(&conn)?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_content_identifier ON afiles(content_identifier)",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_afiles_live_photo_video_id ON afiles(live_photo_video_id)",
        [],
    )
    .map_err(|e| e.to_string())?;

    report_metadata_pending_backlog(&conn);

    Ok(())
}

/// Make a deferred-merge backlog visible at startup.
///
/// A row whose `metadata_pending` flag never clears is retried on every start
/// and every scan; without a count the only evidence was a repeating warning.
/// One INFO line per start is enough to spot a growing backlog, and it needs no
/// retry-count column.
fn report_metadata_pending_backlog(conn: &Connection) {
    match conn.query_row(
        "SELECT COUNT(*) FROM afiles WHERE metadata_pending = 1",
        [],
        |row| row.get::<_, i64>(0),
    ) {
        Ok(count) if count > 0 => {
            crate::t_log::lap_info!("{count} file(s) still waiting for the deferred metadata merge");
        }
        Ok(_) => {}
        Err(error) => crate::t_log::lap_warn!("metadata_pending backlog unknown: {error}"),
    }
}

#[cfg(test)]
mod favorites_filter_tests {
    use super::*;

    #[test]
    fn favorite_filter_intersects_any_smart_rules_without_changing_them() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE albums(id INTEGER PRIMARY KEY, path TEXT, file_types INTEGER, small_image_filter INTEGER, excluded_folders TEXT);
            INSERT INTO albums VALUES(1, '/', 7, NULL, '[]');
            CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER);
            INSERT INTO afolders VALUES(1, 1, '/photos', 0);
            CREATE TABLE afiles(id INTEGER PRIMARY KEY, folder_id INTEGER, live_photo_video_id INTEGER, width INTEGER, height INTEGER, file_type INTEGER, rating INTEGER, is_favorite INTEGER);
            INSERT INTO afiles VALUES(1,1,NULL,1000,1000,1,5,1), (2,1,NULL,1000,1000,1,4,0), (3,1,NULL,1000,1000,1,0,1);").unwrap();
        let mut params: SmartQueryParams = serde_json::from_value(serde_json::json!({
            "sortType":0,"sortOrder":0,"match":"any",
            "rules":[{"id":"five","field":"rating","operator":"eq","value":5},
                     {"id":"four","field":"rating","operator":"eq","value":4}]
        })).unwrap();
        let ids = |params: &SmartQueryParams| {
            let (joins, conditions, values, _) = AFile::build_smart_query_parts(params).unwrap();
            let sql = format!("SELECT a.id FROM afiles a JOIN afolders b ON b.id=a.folder_id {joins}{conditions} ORDER BY a.id");
            let mut stmt = conn.prepare(&sql).unwrap();
            stmt.query_map(params_from_iter(values.iter()), |row| row.get::<_, i64>(0))
                .unwrap().collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(ids(&params), vec![1, 2]);
        params.favorites_only = true;
        assert_eq!(ids(&params), vec![1]);
        assert_eq!(params.rules.len(), 2);
        params.favorites_only = false;
        assert_eq!(ids(&params), vec![1, 2]);
        conn.execute_batch("UPDATE afiles SET file_type=3 WHERE id=2;").unwrap();
        for mode in ["any", "all"] {
            params.r#match = mode.to_string();
            params.file_type = 4;
            assert_eq!(ids(&params), if mode == "any" { vec![2] } else { vec![] });
            params.file_type = 2;
            assert!(ids(&params).is_empty());
            params.file_type = 0;
            assert_eq!(ids(&params), if mode == "any" { vec![1, 2] } else { vec![] });
        }
        assert_eq!(params.rules.len(), 2);
    }
}

#[cfg(test)]
mod tag_tree_query_tests {
    use super::*;

    #[test]
    fn added_order_pagination_ignores_file_dates_and_rescans() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER PRIMARY KEY AUTOINCREMENT, taken_date INTEGER, last_scan_time INTEGER);
            INSERT INTO afiles(taken_date, last_scan_time) VALUES(300, 1), (100, 1), (200, 1);
            UPDATE afiles SET last_scan_time=2 WHERE id=1;").unwrap();
        for (direction, expected) in [(0, vec![1_i64, 2, 3]), (1, vec![3_i64, 2, 1])] {
            let order = AFile::build_order_clause_values(8, direction, 0);
            let mut ids = Vec::new();
            for offset in [0, 2] {
                let mut stmt = conn.prepare(&format!(
                    "SELECT a.id FROM afiles a ORDER BY {order} LIMIT 2 OFFSET ?1"
                )).unwrap();
                ids.extend(stmt.query_map([offset], |row| row.get::<_, i64>(0))
                    .unwrap().collect::<Result<Vec<_>, _>>().unwrap());
            }
            assert_eq!(ids, expected);
        }
        assert_eq!(AFile::build_order_clause_values(9, 1, 0), "a.id ASC");
    }

    #[test]
    fn subtree_filter_deduplicates_and_honors_visibility() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE albums(id INTEGER PRIMARY KEY, path TEXT, file_types INTEGER, small_image_filter INTEGER, excluded_folders TEXT);
            INSERT INTO albums VALUES(1, '/', 7, NULL, '[]');
            CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER);
            INSERT INTO afolders VALUES(1, 1, '/visible', 0), (2, 1, '/excluded', 1);
            CREATE TABLE afiles(id INTEGER PRIMARY KEY, folder_id INTEGER, live_photo_video_id INTEGER, width INTEGER, height INTEGER);
            INSERT INTO afiles VALUES(1,1,NULL,1000,1000), (2,1,NULL,100,100), (3,1,NULL,1000,1000), (4,2,NULL,1000,1000), (5,1,3,1000,1000), (6,1,NULL,1000,1000);
            ALTER TABLE afiles ADD COLUMN file_type INTEGER DEFAULT 1;
            CREATE TABLE atags(id INTEGER PRIMARY KEY, parent_id INTEGER);
            INSERT INTO atags VALUES(10,NULL), (11,10), (12,NULL);
            CREATE TABLE afile_tags(file_id INTEGER, tag_id INTEGER, PRIMARY KEY(file_id,tag_id));
            INSERT INTO afile_tags VALUES(1,10), (1,11), (2,10), (3,10), (4,10), (5,10), (6,12);").unwrap();
        let params: QueryParams = serde_json::from_value(serde_json::json!({
            "searchFileName":"", "searchFileType":0, "sortType":0, "sortOrder":0,
            "searchAllSubfolders":"", "searchFolder":"", "startDate":0, "endDate":0,
            "calendarSort":0, "make":"", "model":"", "lensMake":"", "lensModel":"",
            "locationAdmin1":"", "locationName":"", "isFavorite":false, "rating":-1,
            "tagId":10, "personId":0
        })).unwrap();
        for (filter, expected) in [(160, vec![1_i64, 5]), (0, vec![1_i64, 2, 5])] {
            conn.execute("UPDATE albums SET small_image_filter=?1", params![filter]).unwrap();
            let (joins, conditions, values) = AFile::build_search_query_parts(&params);
            let mut stmt = conn.prepare(&format!("SELECT a.id FROM afiles a JOIN afolders b ON b.id = a.folder_id {joins} {conditions} ORDER BY a.id")).unwrap();
            let ids: Vec<i64> = stmt.query_map(rusqlite::params_from_iter(values.iter()), |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
            assert_eq!(ids, expected);
            let counts=ATag::get_counts_on(&conn).unwrap();
            assert_eq!(counts[&10],i64::try_from(expected.len()).unwrap_or(i64::MAX));
            assert_eq!(counts[&11],1);
            assert_eq!(counts[&12],1);
        }
    }
}

#[cfg(test)]
mod album_filter_tests {
    use super::*;

    #[test]
    fn browser_file_types_preserve_smart_album_masks() {
        for mask in [0, 1, 3, 6, 7, -1, 8] {
            assert_eq!(AFile::build_browser_file_type_condition(mask), None);
        }
        for mask in [2, 4, 5] {
            assert_eq!(AFile::build_browser_file_type_condition(mask), AFile::build_file_type_condition(mask));
            assert!(AFile::build_browser_file_type_condition(mask).is_some());
        }
        assert_eq!(AFile::build_file_type_condition(1).as_deref(), Some("(a.file_type = 1)"));
        assert_eq!(AFile::build_file_type_condition(3).as_deref(), Some("(a.file_type = 1 OR a.file_type = 2)"));
    }


    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE albums(id INTEGER PRIMARY KEY, path TEXT, file_types INTEGER, small_image_filter INTEGER, excluded_folders TEXT);
            INSERT INTO albums VALUES(1, '/photos', 7, 160, '[\"Exports\",\"100%_done\",\"客户\"]'), (2, '/other', 7, 0, '[]');
            CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT);
            INSERT INTO afolders VALUES(1,1,'/photos'),(2,1,'/photos/Exports/nested'),(3,1,'/photos/Exports-old'),
                (4,1,'/photos/Other/Exports'),(5,1,'/photos/100%_done'),(6,1,'/photos/100XXdone'),
                (7,1,'/photos/客户/深层'),(8,2,'/other');
            CREATE TABLE afiles(id INTEGER PRIMARY KEY, folder_id INTEGER, file_type INTEGER,
                width INTEGER, height INTEGER, live_photo_video_id INTEGER, last_scan_time INTEGER DEFAULT 0, rating INTEGER DEFAULT 5);
            INSERT INTO afiles(id,folder_id,file_type,width,height,live_photo_video_id) VALUES
                (1,1,1,159,159,NULL),(2,1,1,160,100,NULL),(3,1,1,100,160,NULL),(4,1,1,NULL,100,NULL),
                (5,1,1,0,100,NULL),(6,2,1,1000,1000,NULL),(7,3,1,1000,1000,NULL),(8,4,1,1000,1000,NULL),
                (9,5,1,1000,1000,NULL),(10,6,1,1000,1000,NULL),(11,7,1,1000,1000,NULL),
                (12,8,1,10,10,NULL),(13,1,3,1000,1000,14),(14,1,1,1000,1000,NULL),(15,1,2,1000,1000,NULL);").unwrap();
        conn.execute_batch("ALTER TABLE albums ADD COLUMN name TEXT DEFAULT '';
            ALTER TABLE albums ADD COLUMN description TEXT DEFAULT '';
            ALTER TABLE albums ADD COLUMN indexed INTEGER DEFAULT 10;
            ALTER TABLE afiles ADD COLUMN media_subtype TEXT;
            UPDATE afiles SET media_subtype='raw_jpeg_pair' WHERE id=13;").unwrap();
        conn
    }

    #[test]
    fn recently_added_query_uses_insertion_time_and_keeps_other_scope_filters() {
        let conn = fixture();
        conn.execute_batch(
            "ALTER TABLE afolders ADD COLUMN is_excluded_from_search INTEGER DEFAULT 0;
            ALTER TABLE afiles ADD COLUMN added_at INTEGER DEFAULT 0;
            UPDATE afiles SET added_at=100 WHERE id=2;
            UPDATE afiles SET added_at=99 WHERE id=3;
            UPDATE afiles SET added_at=101 WHERE id IN (6,7);",
        )
        .unwrap();
        let mut params: QueryParams = serde_json::from_value(serde_json::json!({
            "searchFileName":"","searchFileType":0,"sortType":0,"sortOrder":0,
            "searchAllSubfolders":"","searchFolder":"","startDate":0,"endDate":0,
            "calendarSort":0,"make":"","model":"","lensMake":"","lensModel":"",
            "locationAdmin1":"","locationName":"","isFavorite":false,"rating":-1,
            "tagId":0,"addedSince":100
        }))
        .unwrap();
        let query = |params: &QueryParams| {
            let (joins, conditions, values) = AFile::build_search_query_parts(params);
            let sql = format!(
                "SELECT a.id FROM afiles a JOIN afolders b ON b.id=a.folder_id {joins}{conditions} ORDER BY a.id"
            );
            conn.prepare(&sql)
                .unwrap()
                .query_map(params_from_iter(values.iter()), |row| row.get::<_, i64>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(query(&params), vec![2, 7]); // Excluded subfolders stay excluded.
        params.search_folder = "/photos".into();
        assert_eq!(query(&params), vec![2]);
    }

    #[test]
    fn text_search_matches_creator_copyright_and_software() {
        let conn = fixture();
        conn.execute_batch(
            "ALTER TABLE afolders ADD COLUMN is_excluded_from_search INTEGER DEFAULT 0;
             ALTER TABLE afiles ADD COLUMN name TEXT;
             ALTER TABLE afiles ADD COLUMN comments TEXT;
             ALTER TABLE afiles ADD COLUMN e_title TEXT;
             ALTER TABLE afiles ADD COLUMN e_headline TEXT;
             ALTER TABLE afiles ADD COLUMN e_artist TEXT;
             ALTER TABLE afiles ADD COLUMN e_copyright TEXT;
             ALTER TABLE afiles ADD COLUMN e_software TEXT;
             ALTER TABLE afiles ADD COLUMN e_sublocation TEXT;
             ALTER TABLE afiles ADD COLUMN e_city TEXT;
             ALTER TABLE afiles ADD COLUMN e_state TEXT;
             ALTER TABLE afiles ADD COLUMN e_country TEXT;
             ALTER TABLE afiles ADD COLUMN e_country_code TEXT;
             UPDATE afiles SET e_artist = 'Morgan Rivera' WHERE id IN (6, 7);
             UPDATE afiles SET e_copyright = 'Copyright Night Studio' WHERE id = 8;
             UPDATE afiles SET e_software = 'Photo Editor 5' WHERE id = 10;
             UPDATE afiles SET e_headline = 'Summer headline' WHERE id = 12;
             UPDATE afiles SET e_sublocation = 'Fushimi Inari', e_city = 'Kyoto', e_state = 'Kansai', e_country = 'Japan', e_country_code = 'JPN' WHERE id = 2;",
        ).unwrap();
        let mut params: QueryParams = serde_json::from_value(serde_json::json!({
            "searchFileName":"","searchFileType":0,"sortType":0,"sortOrder":0,
            "searchAllSubfolders":"","searchFolder":"","startDate":0,"endDate":0,
            "calendarSort":0,"make":"","model":"","lensMake":"","lensModel":"",
            "locationAdmin1":"","locationName":"","isFavorite":false,"rating":-1,
            "tagId":0,"personId":0
        })).unwrap();

        for (term, expected) in [
            ("RIVERA", vec![7]),
            ("night studio", vec![8]),
            ("editor 5", vec![10]),
            ("headline", vec![12]),
            ("fushimi", vec![2]),
            ("KYOTO", vec![2]),
            ("kansai", vec![2]),
            ("japan", vec![2]),
            ("jpn", vec![2]),
            ("unmatched", vec![]),
        ] {
            params.search_file_name = term.into();
            let (joins, conditions, values) =
                AFile::build_search_query_parts_with_index(&params, false);
            assert!(!conditions.contains("afiles_fts"), "LIKE branch expected for {term}");
            let mut stmt = conn.prepare(&format!(
                "SELECT a.id FROM afiles a JOIN afolders b ON b.id=a.folder_id {joins}{conditions} ORDER BY a.id"
            )).unwrap();
            let ids = stmt.query_map(params_from_iter(values.iter()), |row| row.get::<_, i64>(0))
                .unwrap().collect::<Result<Vec<_>, _>>().unwrap();
            assert_eq!(ids, expected, "search term {term}");
        }

        params.search_file_name = "night studio".into();
        let (_, with_index, indexed_values) =
            AFile::build_search_query_parts_with_index(&params, true);
        assert!(with_index.contains("afiles_fts WHERE afiles_fts MATCH ?"));
        assert_eq!(indexed_values.len(), 1);
        let (_, like_only, like_values) =
            AFile::build_search_query_parts_with_index(&params, false);
        assert!(!like_only.contains("afiles_fts"));
        assert!(like_only.contains("a.e_copyright LIKE ? COLLATE NOCASE"));
        assert!(like_values.len() > indexed_values.len());
    }

    #[test]
    fn iptc_location_update_refreshes_unedited_fields_and_preserves_local_edits_and_failures() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afiles(
                id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT, name_pinyin TEXT, size INTEGER,
                file_type INTEGER, format_label TEXT, created_at INTEGER, modified_at INTEGER, inode INTEGER,
                taken_date INTEGER, width INTEGER, height INTEGER, duration INTEGER,
                icc_profile TEXT, color_space TEXT, bit_depth INTEGER,
                rating INTEGER, e_make TEXT, e_model TEXT, e_lens_make TEXT, e_lens_model TEXT,
                e_date_time TEXT, e_exposure_bias TEXT, e_exposure_time TEXT, e_f_number TEXT,
                e_focal_length TEXT, e_iso_speed TEXT, e_flash TEXT, e_orientation INTEGER,
                e_title TEXT, e_headline TEXT, e_description TEXT, e_artist TEXT, e_copyright TEXT,
                e_software TEXT, gps_latitude REAL, gps_longitude REAL, gps_altitude REAL,
                geo_name TEXT, geo_admin1 TEXT, geo_admin2 TEXT, geo_cc TEXT,
                e_sublocation TEXT, e_city TEXT, e_state TEXT, e_country TEXT, e_country_code TEXT,
                last_scan_time INTEGER, content_identifier TEXT, media_subtype TEXT,
                motion_photo_offset INTEGER, metadata_pending INTEGER DEFAULT 0,
                is_favorite INTEGER DEFAULT 0, culling_flag INTEGER DEFAULT 0, comments TEXT, has_tags INTEGER DEFAULT 0
             );
             CREATE TABLE atags(id INTEGER PRIMARY KEY, name TEXT, source TEXT, parent_id INTEGER);
             CREATE TABLE afile_tags(file_id INTEGER, tag_id INTEGER);
             INSERT INTO afiles(id, folder_id, name, file_type, e_city, e_country) VALUES(1, 1, 'a.jpg', 1, 'Paris', 'France');",
        ).unwrap();
        crate::metadata::xmp::initialize(&conn).unwrap();

        let make_file = |city: Option<&str>, country: Option<&str>| AFile {
            id: Some(1),
            folder_id: 1,
            name: "a.jpg".into(),
            name_pinyin: Some("a.jpg".into()),
            size: 100,
            companion_size: 0,
            file_type: Some(1),
            format_label: Some("JPG".into()),
            created_at: Some(1),
            modified_at: Some(1),
            inode: Some(1),
            taken_date: Some(1),
            width: Some(100),
            height: Some(100),
            duration: Some(0),
            icc_profile: None,
            color_space: None,
            bit_depth: None,
            is_favorite: None,
            rating: Some(0),
            culling_flag: Some(0),
            rotate: None,
            comments: None,
            has_tags: Some(false),
            has_faces: Some(0),
            e_make: None,
            e_model: None,
            e_lens_make: None,
            e_lens_model: None,
            e_date_time: None,
            e_exposure_bias: None,
            e_exposure_time: None,
            e_f_number: None,
            e_focal_length: None,
            e_iso_speed: None,
            e_flash: None,
            e_orientation: None,
            e_title: None,
            e_headline: None,
            e_description: None,
            e_artist: None,
            e_copyright: None,
            e_software: None,
            gps_latitude: None,
            gps_longitude: None,
            gps_altitude: None,
            geo_name: None,
            geo_admin1: None,
            geo_admin2: None,
            geo_cc: None,
            e_sublocation: None,
            e_city: city.map(str::to_owned),
            e_state: None,
            e_country: country.map(str::to_owned),
            e_country_code: None,
            file_path: None,
            album_id: None,
            album_name: None,
            has_thumbnail: None,
            has_collections: None,
            has_embedding: None,
            last_scan_time: Some(2),
            content_identifier: None,
            media_subtype: None,
            live_photo_video_id: None,
            live_photo_video_path: None,
            album_accessible: true,
            album_visible: true,
            motion_photo_offset: None,
            cloud_only: false,
            metadata_pending: false,
        };
        let read_loc = |conn: &Connection| {
            conn.query_row("SELECT e_city, e_country FROM afiles WHERE id=1", [], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))
            }).unwrap()
        };

        // 1. External edit (Paris -> Lyon) with XMP import off updates unedited field.
        AFile::update_with_conn(&mut conn, 1, &make_file(Some("Lyon"), Some("France")), false, true).unwrap();
        assert_eq!(read_loc(&conn), (Some("Lyon".into()), Some("France".into())));

        // 2. Extraction failure preserves last successful values.
        AFile::update_with_conn(&mut conn, 1, &make_file(None, None), false, false).unwrap();
        assert_eq!(read_loc(&conn), (Some("Lyon".into()), Some("France".into())));

        // 3. External deletion clears unedited field when extraction succeeds.
        AFile::update_with_conn(&mut conn, 1, &make_file(None, Some("France")), false, true).unwrap();
        assert_eq!(read_loc(&conn), (None, Some("France".into())));

        // 4. Local edit and explicit local clear (with dirty bits 4096 / 16384) are preserved.
        conn.execute("UPDATE afiles SET e_city='Marseille', e_country='' WHERE id=1", []).unwrap();
        conn.execute(
            "INSERT INTO axmp_imports(file_id, dirty) VALUES(1, 4096 | 16384)
             ON CONFLICT(file_id) DO UPDATE SET dirty = excluded.dirty",
            [],
        ).unwrap();
        AFile::update_with_conn(&mut conn, 1, &make_file(Some("Nice"), Some("Italy")), false, true).unwrap();
        assert_eq!(read_loc(&conn), (Some("Marseille".into()), Some("".into())));
    }

    #[test]
    fn offline_album_remains_in_all_files_folder_search_and_smart_queries() {
        let conn = fixture();
        conn.execute_batch(
            "ALTER TABLE afolders ADD COLUMN is_excluded_from_search INTEGER DEFAULT 0;
            ALTER TABLE afiles ADD COLUMN is_favorite INTEGER DEFAULT 1;
            ALTER TABLE afiles ADD COLUMN taken_date INTEGER DEFAULT 0;
            ALTER TABLE afiles ADD COLUMN culling_flag INTEGER DEFAULT 0;
            ALTER TABLE afiles ADD COLUMN added_at INTEGER DEFAULT 0;",
        )
        .unwrap();
        let before = AFile::get_library_visible_counts_on(&conn).unwrap().all;
        let mut album: Album = serde_json::from_value(serde_json::json!({
            "id":1,"name":"Offline","path":"/lap-test-unmounted-volume/photos",
            "file_types":7,"small_image_filter":0,"excluded_folders":[]
        }))
        .unwrap();
        t_utils::refresh_album_accessibility(&mut album);
        assert!(!album.is_accessible);
        assert_eq!(
            AFile::get_library_visible_counts_on(&conn).unwrap().all,
            before
        );
        let mut params: QueryParams = serde_json::from_value(serde_json::json!({
            "searchFileName":"","searchFileType":0,"sortType":0,"sortOrder":0,
            "searchAllSubfolders":"","searchFolder":"","startDate":0,"endDate":0,
            "calendarSort":0,"make":"","model":"","lensMake":"","lensModel":"",
            "locationAdmin1":"","locationName":"","isFavorite":false,"rating":-1,
            "tagId":0,"personId":0
        }))
        .unwrap();
        let query_ids = |params: &QueryParams| {
            let (joins, conditions, values) = AFile::build_search_query_parts(params);
            let sql = format!(
                "SELECT a.id FROM afiles a JOIN afolders b ON b.id=a.folder_id {joins}{conditions} ORDER BY a.id"
            );
            let mut stmt = conn.prepare(&sql).unwrap();
            stmt.query_map(params_from_iter(values.iter()), |r| r.get::<_, i64>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let all = query_ids(&params);
        assert!(all.contains(&2));
        params.search_folder = "/photos".into();
        assert!(query_ids(&params).contains(&2));
        params.search_folder.clear();
        assert_eq!(all, query_ids(&params)); // #351: returning to All Files must retain rows.
        let smart: SmartQueryParams = serde_json::from_value(serde_json::json!({"sortType":0,"sortOrder":0,"rules":[{"id":"rating","field":"rating","operator":"eq","value":5}]})).unwrap();
        let (joins, conditions, values, _) = AFile::build_smart_query_parts(&smart).unwrap();
        let sql = format!(
            "SELECT a.id FROM afiles a JOIN afolders b ON b.id=a.folder_id {joins}{conditions} ORDER BY a.id"
        );
        let ids = conn
            .prepare(&sql)
            .unwrap()
            .query_map(params_from_iter(values.iter()), |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(ids.contains(&2));
        album.path = std::env::temp_dir().to_string_lossy().to_string();
        t_utils::refresh_album_accessibility(&mut album);
        assert!(album.is_accessible);
        assert_eq!(
            AFile::get_library_visible_counts_on(&conn).unwrap().all,
            before
        );
        assert_eq!(all, query_ids(&params));
    }

    fn visible(conn: &Connection) -> Vec<i64> {
        let query = |predicate: String| {
            let sql = format!("SELECT a.id FROM afiles a WHERE {} AND {} ORDER BY a.id",
                AFile::live_photo_companion_exclusion_condition(), predicate);
            conn.prepare(&sql).unwrap().query_map([], |row| row.get(0)).unwrap()
                .collect::<Result<Vec<i64>, _>>().unwrap()
        };
        let bulk = query(AFile::album_query_predicate("a"));
        assert_eq!(bulk, query(AFile::album_filter_predicate("a")));
        let joined_sql = format!("SELECT a.id FROM afiles a LEFT JOIN afolders b ON b.id=a.folder_id
            LEFT JOIN albums c ON c.id=b.album_id WHERE {} AND {} ORDER BY a.id",
            AFile::live_photo_companion_exclusion_condition(), AFile::album_joined_filter_predicate("a", "b", "c"));
        let joined = conn.prepare(&joined_sql).unwrap().query_map([], |row| row.get::<_,i64>(0)).unwrap()
            .collect::<Result<Vec<_>,_>>().unwrap();
        assert_eq!(bulk, joined);
        bulk
    }

    #[test]
    fn lightweight_visibility_matches_album_rules_and_missing_files() {
        let conn = fixture();
        assert!(!AFile::is_album_visible_on(&conn, 999).unwrap());
        assert!(!AFile::is_album_visible_on(&conn, 1).unwrap());
        assert!(!AFile::is_album_visible_on(&conn, 6).unwrap());
        assert!(AFile::is_album_visible_on(&conn, 2).unwrap());
        assert!(AFile::is_album_visible_on(&conn, 12).unwrap());
        conn.execute("UPDATE albums SET file_types=2 WHERE id=1", []).unwrap();
        assert!(!AFile::is_album_visible_on(&conn, 2).unwrap());
        assert!(AFile::is_album_visible_on(&conn, 15).unwrap());
    }

    #[test]
    fn excluded_paths_match_exact_relative_folder_subtrees() {
        let excluded = vec![
            "Exports".to_string(),
            "客户".to_string(),
            "Trip/2024/RAW".to_string(),
        ];
        for path in [
            "/photos/Exports",
            "/photos/Exports/nested",
            "/photos/客户/子目录",
            "/photos/Trip/2024/RAW",
            "/photos/Trip/2024/RAW/sub/img.cr3",
        ] {
            assert!(Album::path_is_excluded(Path::new("/photos"), &excluded, Path::new(path)), "{path}");
        }
        for path in [
            "/photos",
            "/photos/Exports-old",
            "/photos/Other/Exports",
            "/other/Exports",
            "/photos/Trip",
            "/photos/Trip/2024",
            "/photos/Trip/2024/RAW-2",
            "/photos/Other/Trip/2024/RAW",
        ] {
            assert!(!Album::path_is_excluded(Path::new("/photos"), &excluded, Path::new(path)), "{path}");
        }
    }

    #[test]
    fn album_filters_use_own_pixels_and_exact_first_level_folders() {
        let conn = fixture();
        // Pixel thresholds are scoped to each album.
        assert_eq!(visible(&conn), vec![2,3,4,5,7,8,10,12,13,15]);
        conn.execute("UPDATE albums SET small_image_filter=0 WHERE id=1", []).unwrap();
        assert!(visible(&conn).contains(&1));
    }

    #[test]
    fn album_filters_small_images_include_raw_but_never_hide_videos() {
        let conn = fixture();
        conn.execute("UPDATE afiles SET width=100,height=100 WHERE id IN (13,15)", []).unwrap();
        let ids = visible(&conn);
        assert!(!ids.contains(&1)); // Small regular image.
        assert!(!ids.contains(&13)); // Small RAW image.
        assert!(ids.contains(&15)); // Small video stays visible.
        conn.execute("UPDATE albums SET file_types=5 WHERE id=1", []).unwrap();
        assert!(!visible(&conn).contains(&15)); // Video type exclusion still applies.
    }

    #[test]
    fn paired_item_sizes_sum_components_without_changing_physical_sizes() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afiles(id INTEGER PRIMARY KEY, size INTEGER, live_photo_video_id INTEGER);
             INSERT INTO afiles VALUES (1,100,2),(2,200,NULL),(3,400,4),(4,50,NULL),(5,25,NULL);",
        ).unwrap();
        let query = format!(
            "SELECT a.size, {} FROM afiles a WHERE a.id IN (1,3,5) ORDER BY a.id",
            AFile::ITEM_SIZE_SQL,
        );
        let mut stmt = conn.prepare(&query).unwrap();
        let sizes = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .unwrap().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(sizes, [(100, 300), (400, 450), (25, 25)]);
        conn.execute("UPDATE afiles SET live_photo_video_id = NULL WHERE id = 3", []).unwrap();
        let size: i64 = conn.query_row(
            &format!("SELECT {} FROM afiles a WHERE id = 3", AFile::ITEM_SIZE_SQL),
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(size, 400);
    }

    #[test]
    fn album_filters_keep_photos_when_paired_raw_is_excluded() {
        let conn = fixture();
        conn.execute("UPDATE albums SET file_types=1 WHERE id=1", []).unwrap();
        let ids = visible(&conn);
        assert!(ids.contains(&14));
        assert!(!ids.contains(&13));
        assert!(!ids.contains(&15));
        conn.execute("UPDATE albums SET file_types=4 WHERE id=1", []).unwrap();
        assert_eq!(visible(&conn), vec![12,13]);
        conn.execute("UPDATE albums SET file_types=2 WHERE id=1", []).unwrap();
        assert_eq!(visible(&conn), vec![12,15]);
    }

    #[test]
    fn album_filters_sweep_preserves_all_excluded_metadata() {
        let conn = fixture();
        conn.execute("UPDATE albums SET file_types=1 WHERE id=1", []).unwrap();
        conn.execute(&format!("DELETE FROM afiles AS a WHERE last_scan_time < 1 AND {}",
            AFile::album_scan_predicate("a")), []).unwrap();
        let retained: Vec<(i64,i64)> = conn.prepare("SELECT id,rating FROM afiles ORDER BY id").unwrap()
            .query_map([], |row| Ok((row.get(0)?,row.get(1)?))).unwrap().collect::<Result<_,_>>().unwrap();
        assert_eq!(retained, vec![(1,5),(6,5),(9,5),(11,5),(13,5),(15,5)]);
        conn.execute("UPDATE albums SET file_types=7,excluded_folders='[]',small_image_filter=0", []).unwrap();
        assert_eq!(visible(&conn), vec![1,6,9,11,13,15]);
    }

    #[test]
    fn album_filters_save_is_atomic_and_preserves_ratings_on_reinclusion() {
        let mut conn = fixture();
        Album::edit_on(&mut conn,1,"Album","Description",1,320,&["Exports".into()]).unwrap();
        assert_eq!(conn.query_row("SELECT indexed FROM albums WHERE id=1", [], |row| row.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM afiles", [], |row| row.get::<_,i64>(0)).unwrap(),15);
        assert!(conn.query_row("SELECT live_photo_video_id FROM afiles WHERE id=13", [], |row| row.get::<_,Option<i64>>(0)).unwrap().is_none());
        Album::edit_on(&mut conn,1,"Album","Description",7,0,&[]).unwrap();
        assert_eq!(conn.query_row("SELECT rating FROM afiles WHERE id=13", [], |row| row.get::<_,i64>(0)).unwrap(),5);
        assert!(visible(&conn).contains(&13));
    }

    #[test]
    fn album_filters_reject_invalid_scope_without_touching_database() {
        assert!(Album::edit(1,"name","",0,0,&[]).is_err());
        assert!(Album::edit(1,"name","",8,0,&[]).is_err());
        assert!(Album::edit(1,"name","",7,200,&[]).is_err());
        for path in ["", ".", "..", "../sibling", "a/../b", "a/./b", "a//b", "trailing/", "parent\\child", "/absolute"] {
            assert!(Album::edit(1,"name","",7,0,&[path.into()]).is_err(), "{path}");
        }
        let normalized = Album::normalize_excluded_folders(&[
            "Trip/2024/RAW".into(),
            "Trip".into(),
            "Exports".into(),
            "Exports".into(),
        ]).unwrap();
        assert_eq!(normalized, vec!["Exports", "Trip"]);
        assert_eq!(
            Album::normalize_excluded_folders(&["Trip/2024/RAW".into(), "Trip/2024-old".into()]).unwrap(),
            vec!["Trip/2024-old", "Trip/2024/RAW"]
        );
    }

    #[test]
    fn album_filters_exclude_nested_relative_folders_in_sql_queries() {
        let mut conn = fixture();
        conn.execute_batch(
            "INSERT INTO afolders VALUES (90, 1, '/photos/Trip/2024/RAW'), (91, 1, '/photos/Trip/2024/RAW/Day1'), (92, 1, '/photos/Trip/2024/JPEG');
             INSERT INTO afiles (id, folder_id, file_type, width, height, live_photo_video_id) VALUES
               (901, 90, 3, 1000, 1000, NULL),
               (902, 91, 3, 1000, 1000, NULL),
               (903, 92, 1, 1000, 1000, NULL);"
        ).unwrap();
        let before = visible(&conn);
        assert!(before.contains(&901) && before.contains(&902) && before.contains(&903));
        Album::edit_on(&mut conn, 1, "Album", "Description", 7, 0, &["Trip/2024/RAW".into()]).unwrap();
        let after = visible(&conn);
        assert!(!after.contains(&901));
        assert!(!after.contains(&902));
        assert!(after.contains(&903));
    }
}

#[cfg(test)]
mod raw_display_cache_tests {
    use super::*;
    use crate::t_raw_display::RawPreviewMode;

    #[test]
    fn small_webp_is_cached_byte_for_byte_and_large_images_are_resized() {
        let path = std::env::temp_dir().join(format!("lap-thumb-{}.webp", uuid::Uuid::new_v4()));
        image::RgbImage::new(16, 8).save(&path).unwrap();
        let original = fs::read(&path).unwrap();
        let copied = AThumb::small_original_thumbnail(path.to_str().unwrap(), 1, 16);
        let larger_than_limit = AThumb::small_original_thumbnail(path.to_str().unwrap(), 1, 15);
        let rotated = AThumb::small_original_thumbnail(path.to_str().unwrap(), 6, 16);
        fs::remove_file(path).unwrap();
        assert!(rotated.is_none());
        assert_eq!(AThumb::cache_extension(&original), Some("webp"));
        assert_eq!(copied, Some(original));
        assert!(larger_than_limit.is_none());
    }

    #[test]
    fn small_tiff_uses_jpeg_thumbnail_encoding() {
        let path = std::env::temp_dir().join(format!("lap-thumb-{}.tiff", uuid::Uuid::new_v4()));
        image::RgbImage::new(16, 8).save(&path).unwrap();
        let copied = AThumb::small_original_thumbnail(path.to_str().unwrap(), 1, 16);
        let converted = t_image::get_image_thumbnail(path.to_str().unwrap(), 1, 16);
        fs::remove_file(path).unwrap();
        assert!(copied.is_none());
        assert_eq!(AThumb::cache_extension(&converted.unwrap().unwrap()), Some("jpg"));
    }

    #[test]
    fn jpeg_repair_encodes_png_pixels_with_source_orientation_applied() {
        let path = std::env::temp_dir().join(format!("lap-thumb-{}.png", uuid::Uuid::new_v4()));
        image::RgbImage::new(16, 8).save(&path).unwrap();
        let repaired = t_image::get_image_thumbnail_with_encoding(path.to_str().unwrap(), 6, 16, true);
        fs::remove_file(path).unwrap();
        let data = repaired.unwrap().unwrap();
        assert_eq!(AThumb::cache_extension(&data), Some("jpg"));
        let decoded = image::load_from_memory(&data).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 16));
    }

    #[test]
    fn legacy_small_image_row_is_treated_as_a_cache_miss() {
        let legacy = AThumb {
            id: Some(1), file_id: 42, error_code: 2, thumb_data: None,
            thumb_key: None, thumb_mtime: Some(123), thumb_size: Some(256),
            updated_at: Some(123), thumb_data_base64: None,
        };
        assert!(AThumb::resolve_fetched_thumb_if_available(legacy, "small.jpg", false, true)
            .unwrap().is_none());
    }

    #[test]
    fn unavailable_original_preserves_cached_thumbnail_even_during_forced_refresh() {
        let thumb = AThumb {
            id: Some(1),
            file_id: 42,
            error_code: 0,
            thumb_data: Some(vec![1, 2, 3]),
            thumb_key: Some("offline-cache-key".into()),
            thumb_mtime: Some(123),
            thumb_size: Some(256),
            updated_at: Some(123),
            thumb_data_base64: Some("AQID".into()),
        };
        let retained = AThumb::resolve_fetched_thumb_if_available(
            thumb,
            "/lap-test-unmounted-volume/image.jpg",
            true,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(retained.thumb_data, Some(vec![1, 2, 3]));
        assert_eq!(retained.thumb_key.as_deref(), Some("offline-cache-key"));
        assert_eq!(retained.thumb_size, Some(256));
    }

    /// Set LAP_CLOUD_ONLY_FILE to run: a forced refresh must keep the cached thumbnail of an online-only file.
    #[test]
    fn forced_refresh_keeps_cached_thumbnail_of_online_only_file() {
        let Ok(path) = std::env::var("LAP_CLOUD_ONLY_FILE") else { return };
        let thumb = AThumb {
            id: Some(1), file_id: 42, error_code: 0,
            thumb_data: Some(vec![1, 2, 3]), thumb_key: Some("cloud-cache-key".into()),
            thumb_mtime: Some(123), thumb_size: Some(256), updated_at: Some(123),
            thumb_data_base64: Some("AQID".into()),
        };
        let retained = AThumb::resolve_fetched_thumb_if_available(
            thumb, &path, true, true,
        ).unwrap().unwrap();
        assert_eq!(retained.thumb_data, Some(vec![1, 2, 3]));
        assert!(crate::t_utils::is_cloud_only_path(&path), "the thumbnail check downloaded the file");
    }

    /// Set LAP_CLOUD_ONLY_FILE to run: an online-only file keeps its thumbnail even when its date
    /// changed remotely, and a small image is not served from its original.
    #[test]
    fn online_only_thumbnail_skips_staleness_and_original_display() {
        let Ok(path) = std::env::var("LAP_CLOUD_ONLY_FILE") else { return };
        // file_id -1: nothing to delete in the real catalog if the guard is missing.
        let thumb = |error_code| AThumb {
            id: Some(1), file_id: -1, error_code, thumb_data: None, thumb_key: None,
            thumb_mtime: Some(123), thumb_size: Some(256), updated_at: Some(123), thumb_data_base64: None,
        };
        let resolve = |t| AThumb::resolve_fetched_thumb_if_available(
            t, &path, false, true,
        ).unwrap();
        assert_eq!(resolve(thumb(0)).map(|t| t.error_code), Some(0), "a stale-dated cached thumbnail was dropped");
        assert_eq!(resolve(thumb(2)).map(|t| t.error_code), None, "a legacy small image has no cached bytes");
        assert!(crate::t_utils::is_cloud_only_path(&path));
    }

    #[test]
    fn known_offline_album_returns_cache_without_validating_or_deleting_it() {
        let original = std::env::temp_dir().join(format!("lap-offline-thumb-{}.jpg", uuid::Uuid::new_v4()));
        std::fs::write(&original, b"readable original").unwrap();
        let thumb = AThumb {
            id: Some(1), file_id: 42, error_code: 0,
            thumb_data: Some(vec![1, 2, 3]), thumb_key: Some("offline-cache-key".into()),
            thumb_mtime: Some(123), thumb_size: Some(256), updated_at: Some(123),
            thumb_data_base64: Some("AQID".into()),
        };
        // Even an apparently readable source must not be probed or regenerated
        // once its album has been classified as offline.
        let retained = AThumb::resolve_fetched_thumb_if_available(
            thumb, original.to_str().unwrap(), true, false,
        ).unwrap().unwrap();
        assert_eq!(retained.thumb_data, Some(vec![1, 2, 3]));
        assert_eq!(retained.thumb_key.as_deref(), Some("offline-cache-key"));
        std::fs::remove_file(original).unwrap();
    }

    #[test]
    fn thumb_keys_are_unique_for_distinct_files_with_same_size_and_mtime() {
        let first = AThumb::build_thumb_key("collision-test", 1, 512, Some(123), 1, None);
        let second = AThumb::build_thumb_key("collision-test", 2, 512, Some(123), 1, None);
        assert_ne!(first, second);
        assert_eq!(
            first,
            AThumb::build_thumb_key("collision-test", 1, 512, Some(123), 1, None)
        );
    }

    #[test]
    fn raw_display_cache_separates_modes_and_normalizes_missing_orientation() {
        let key = |mode, orientation| AThumb::build_thumb_key(
            "raw-display-test", 42, 512, Some(123), orientation,
            Some(RawDisplayOptions { mode, prefer_pair: false, auto_bright: false }),
        );
        for mode in [RawPreviewMode::Embedded, RawPreviewMode::Rendered] {
            let bright_key = AThumb::build_thumb_key("raw-display-test", 42, 512, Some(123), 1,
                Some(RawDisplayOptions { mode, prefer_pair: false, auto_bright: true }));
            assert_ne!(key(mode, 1), bright_key);
        }
        assert_ne!(key(RawPreviewMode::Embedded, 1), key(RawPreviewMode::Rendered, 1));
        assert_eq!(key(RawPreviewMode::Embedded, 0), key(RawPreviewMode::Embedded, 1));
        assert_ne!(key(RawPreviewMode::Embedded, 6), key(RawPreviewMode::Embedded, 1));
    }
}

#[cfg(test)]
mod file_move_tests {
    use super::*;

    #[test]
    fn moving_a_pair_uses_its_final_names_and_keeps_unreplaced_files() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afiles(
                 id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT, name_pinyin TEXT,
                 UNIQUE(folder_id, name)
             );
             CREATE TABLE athumbs(file_id INTEGER);
             INSERT INTO afiles VALUES
                 (1,1,'A.NEF','old'), (2,1,'A.JPG','old'),
                 (3,2,'A.NEF','existing'), (4,2,'A.JPG','existing'),
                 (5,2,'A(1).NEF','replaced');
             INSERT INTO athumbs VALUES (1), (4), (5);",
        ).unwrap();
        let moved = [(1, "/destination/A(1).NEF"), (2, "/destination/A(1).JPG")];
        assert_eq!(AFile::update_moved_file_group_on(&mut conn, &moved, &[5], 2).unwrap(), 2);

        for (id, name) in [(1, "A(1).NEF"), (2, "A(1).JPG")] {
            let actual = conn.query_row(
                "SELECT folder_id, name, name_pinyin FROM afiles WHERE id=?1",
                [id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
            ).unwrap();
            assert_eq!(actual, (2, name.to_owned(), t_utils::natural_sort_key(&name.to_lowercase())));
        }
        let remaining = conn.query_row(
            "SELECT COUNT(*) FROM afiles WHERE id IN (3,4)",
            [],
            |row| row.get::<_, i64>(0),
        ).unwrap();
        assert_eq!(remaining, 2);
        let thumbs = conn.prepare("SELECT file_id FROM athumbs ORDER BY file_id").unwrap()
            .query_map([], |row| row.get::<_, i64>(0)).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(thumbs, [1, 4]);
    }
}

#[cfg(test)]
mod batch_rename_tests {
    use super::*;

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT, name_pinyin TEXT, rating INTEGER);
            CREATE UNIQUE INDEX uidx_afiles_folder_id_name ON afiles(folder_id, name);
            INSERT INTO afiles VALUES(1,1,'Trip_1.jpg','old1',5),(2,1,'Trip_2.jpg','old2',4),(3,1,'taken.jpg','old3',3);").unwrap();
        conn
    }

    fn names(conn: &Connection) -> Vec<(String, String, i64)> {
        conn.prepare("SELECT name, name_pinyin, rating FROM afiles ORDER BY id").unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap()
            .collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn shifts_and_swaps_names_with_the_real_unique_index() {
        for targets in [["Trip_2.jpg", "Trip_3.jpg"], ["Trip_2.jpg", "Trip_1.jpg"]] {
            let mut conn = fixture();
            let updates = vec![(1, "Trip_1.jpg".into(), targets[0].into(), "new1".into()),
                (2, "Trip_2.jpg".into(), targets[1].into(), "new2".into())];
            AFile::batch_rename_names_with_conn(&mut conn, &updates).unwrap();
            assert_eq!(names(&conn), vec![(targets[0].into(), "new1".into(), 5), (targets[1].into(), "new2".into(), 4), ("taken.jpg".into(), "old3".into(), 3)]);
        }
    }

    #[test]
    fn stale_names_and_final_collisions_roll_back_every_column() {
        for (old, target) in [("stale.jpg", "Trip_3.jpg"), ("Trip_2.jpg", "taken.jpg")] {
            let mut conn = fixture();
            let before = names(&conn);
            let updates = vec![(1, "Trip_1.jpg".into(), "Trip_2.jpg".into(), "new1".into()),
                (2, old.into(), target.into(), "new2".into())];
            assert!(AFile::batch_rename_names_with_conn(&mut conn, &updates).is_err());
            assert_eq!(names(&conn), before);
        }
    }
}

#[cfg(test)]
mod smart_rule_semantics_tests {
    use super::*;

    fn condition(field: &str, operator: &str, value: JsonValue) -> Result<(String, Vec<Box<dyn ToSql>>), String> {
        let rule = SmartRule { id: "test".into(), field: field.into(), operator: operator.into(), value };
        let mut values = Vec::new();
        let sql = AFile::build_smart_rule_condition(&rule, &mut Vec::new(), &mut false, &mut values)?;
        Ok((sql, values))
    }

    #[test]
    fn missing_metadata_and_zero_dimensions_have_consistent_semantics() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER, rating INTEGER, width INTEGER, height INTEGER,
            e_make TEXT, e_model TEXT, e_lens_make TEXT, e_lens_model TEXT, geo_cc TEXT, geo_admin1 TEXT, geo_name TEXT);
            INSERT INTO afiles VALUES
                (1,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL),
                (2,0,0,0,'Canon',NULL,'Canon',NULL,'JP',NULL,NULL),
                (3,3,100,100,'Nikon','Z','Nikon','Lens','US','CA','LA'),
                (4,5,100,0,'Canon','R','Canon','Lens','JP','Tokyo','Tokyo');").unwrap();
        for (field, operator, value, expected) in [
            ("rating", "is", serde_json::json!(0), vec![1_i64,2]),
            ("rating", "is_not", serde_json::json!(0), vec![3,4]),
            ("rating", "empty", JsonValue::Null, vec![1,2]),
            ("orientation", "is", serde_json::json!("square"), vec![3]),
            ("orientation", "is", serde_json::json!("landscape"), vec![]),
            ("camera", "is_not", serde_json::json!("Canon||R"), vec![1,2,3]),
            ("lens", "is_not", serde_json::json!("Canon||Lens"), vec![1,2,3]),
            ("location", "is_not", serde_json::json!("JP||Tokyo||Tokyo"), vec![1,2,3]),
            ("width", "is", serde_json::json!(100), vec![3,4]),
        ] {
            let (sql, values) = condition(field, operator, value).unwrap();
            let mut stmt = conn.prepare(&format!("SELECT a.id FROM afiles a WHERE {sql} ORDER BY a.id")).unwrap();
            let actual = stmt.query_map(params_from_iter(values.iter()), |row| row.get::<_,i64>(0))
                .unwrap().collect::<Result<Vec<_>,_>>().unwrap();
            assert_eq!(actual, expected, "{field} {operator}");
        }
    }

    #[test]
    fn invalid_numbers_ranges_and_relative_overflow_are_rejected() {
        for (field, operator, value) in [
            ("width", "is", serde_json::json!(-1)),
            ("height", "is", serde_json::json!(1.5)),
            ("duration", "is", serde_json::json!("")),
            ("rating", "is", serde_json::json!(6)),
            ("culling", "is", serde_json::json!(3)),
            ("size", "between", serde_json::json!({})),
            ("width", "between", serde_json::json!({"min":2000,"max":1000})),
            ("date_taken", "between", serde_json::json!({"start":20,"end":10})),
            ("date_taken", "in_last", serde_json::json!({"amount":i64::MAX,"unit":"year"})),
        ] {
            assert!(condition(field, operator, value).is_err(), "{field} {operator}");
        }
    }

    #[test]
    fn date_on_and_after_use_local_day_boundaries_and_keep_period_rules() {
        let chosen = chrono::Local.with_ymd_and_hms(2024, 3, 10, 12, 0, 0).earliest().unwrap().timestamp();
        let (start, end) = AFile::smart_rule_day_range(chosen).unwrap();
        assert_eq!(chrono::Local.timestamp_opt(start,0).unwrap().date_naive(), chrono::NaiveDate::from_ymd_opt(2024,3,10).unwrap());
        assert_eq!(chrono::Local.timestamp_opt(end,0).unwrap().date_naive(), chrono::NaiveDate::from_ymd_opt(2024,3,11).unwrap());
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER, taken_date INTEGER);").unwrap();
        for (id, timestamp) in [(1,start-1),(2,start),(3,chosen),(4,end-1),(5,end)] {
            conn.execute("INSERT INTO afiles VALUES (?,?)", params![id,timestamp]).unwrap();
        }
        for (operator, expected) in [("on",vec![2_i64,3,4]),("after",vec![5]),("before",vec![1])] {
            let (sql, values) = condition("date_taken", operator, serde_json::json!({"value":start})).unwrap();
            let mut stmt = conn.prepare(&format!("SELECT a.id FROM afiles a WHERE {sql} ORDER BY a.id")).unwrap();
            let actual = stmt.query_map(params_from_iter(values.iter()), |row| row.get::<_,i64>(0))
                .unwrap().collect::<Result<Vec<_>,_>>().unwrap();
            assert_eq!(actual, expected, "{operator}");
        }
        for period in ["this_week","this_month","this_year"] {
            assert!(condition("date_taken", "is", serde_json::json!(period)).is_ok());
        }
    }
}

#[cfg(test)]
mod smart_empty_metadata_tests {
    use super::*;

    #[test]
    fn empty_rules_handle_missing_partial_and_multiple_memberships() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afiles(id INTEGER PRIMARY KEY, e_make TEXT, e_model TEXT,
                e_lens_make TEXT, e_lens_model TEXT, geo_cc TEXT, geo_admin1 TEXT, geo_name TEXT);
             CREATE TABLE acollections_files(file_id INTEGER, collection_id INTEGER);
             INSERT INTO afiles VALUES
                (1,NULL,NULL,NULL,NULL,NULL,NULL,NULL),
                (2,'','','','','','',''),
                (3,' ',' ',' ',' ',' ',' ',' '),
                (4,'Canon',NULL,'Canon',NULL,'JP',NULL,NULL),
                (5,NULL,'Model',NULL,'Lens',NULL,NULL,'Tokyo'),
                (6,NULL,NULL,NULL,NULL,NULL,'Tokyo',NULL);
             INSERT INTO acollections_files VALUES(4,10),(4,20),(5,20);"
        ).unwrap();
        for (field, present) in [
            ("collection", vec![4_i64, 5]),
            ("camera", vec![4, 5]),
            ("lens", vec![4, 5]),
            ("location", vec![4, 5, 6]),
        ] {
            for operator in ["empty", "not_empty"] {
                // Empty operators must not require a picker value, nor use a stale one.
                for value in [JsonValue::Null, serde_json::json!(123)] {
                    let rule = SmartRule { id: "test".into(), field: field.into(), operator: operator.into(), value };
                    let mut values = Vec::new();
                    let condition = AFile::build_smart_rule_condition(&rule, &mut Vec::new(), &mut false, &mut values).unwrap();
                    assert!(values.is_empty());
                    let mut stmt = conn.prepare(&format!("SELECT a.id FROM afiles a WHERE {condition} ORDER BY a.id")).unwrap();
                    let actual = stmt.query_map([], |row| row.get::<_, i64>(0)).unwrap()
                        .collect::<Result<Vec<_>, _>>().unwrap();
                    let expected: Vec<i64> = (1..=6).filter(|id| present.contains(id) == (operator == "not_empty")).collect();
                    assert_eq!(actual, expected, "{field} {operator}");
                }
            }
        }
    }
}

#[cfg(test)]
mod smart_folder_name_tests {
    use super::*;

    #[test]
    fn folder_name_matches_across_paths_independently_of_file_names() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE afolders(id INTEGER PRIMARY KEY, name TEXT, path TEXT);
             CREATE TABLE afiles(id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT);
             INSERT INTO afolders VALUES
                (1,'Houses','/work/Houses'), (2,'houses','/personal/houses'),
                (3,'Trips','/work/Houses/Trips'), (4,'Other','/other');
             INSERT INTO afiles VALUES
                (1,1,'photo.jpg'), (2,2,'image.jpg'), (3,3,'child.jpg'), (4,4,'Houses.jpg');"
        ).unwrap();
        for (field, operator, expected) in [
            ("folder_name", "contains", vec![1, 2]),
            ("folder_name", "not_contains", vec![3, 4]),
            ("name", "contains", vec![4]),
        ] {
            let rule: SmartRule = serde_json::from_value(serde_json::json!({
                "id": "test", "field": field, "operator": operator, "value": "Houses"
            })).unwrap();
            let mut params = Vec::new();
            let condition = AFile::build_smart_rule_condition(
                &rule, &mut Vec::new(), &mut false, &mut params,
            ).unwrap();
            let ids: Vec<i64> = conn.prepare(&format!(
                "SELECT a.id FROM afiles a JOIN afolders b ON b.id = a.folder_id WHERE {condition} ORDER BY a.id",
            )).unwrap().query_map(rusqlite::params_from_iter(params.iter()), |row| row.get(0))
                .unwrap().collect::<Result<_, _>>().unwrap();
            assert_eq!(ids, expected);
        }
    }
    #[test]
    fn name_filters_treat_like_metacharacters_literally() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE names(name TEXT);
            INSERT INTO names VALUES ('Project_1'), ('ProjectA1'), ('100%'), ('1000'), ('Back\\slash'), ('Backslash');").unwrap();
        for column in ["a.name", "b.name"] {
            for name in ["Project_1", "100%", r"Back\slash"] {
                for operator in ["contains", "not_contains"] {
                    let mut params = Vec::new();
                    let condition = AFile::build_smart_name_condition(
                        column, operator, &serde_json::json!(name), &mut params,
                    ).unwrap();
                    let alias = column.split('.').next().unwrap();
                    let matches: Vec<String> = conn.prepare(&format!(
                        "SELECT name FROM names {alias} WHERE {condition}",
                    )).unwrap().query_map(rusqlite::params_from_iter(params.iter()), |row| row.get(0))
                        .unwrap().collect::<Result<_, _>>().unwrap();
                    if operator == "contains" {
                        assert_eq!(matches, vec![name]);
                    } else {
                        assert_eq!(matches.len(), 5);
                        assert!(!matches.iter().any(|value| value == name));
                    }
                }
            }
        }
    }

    #[test]
    fn empty_name_filters_match_all_or_none_instead_of_erroring() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE names(name TEXT);
            INSERT INTO names VALUES ('Project_1'), ('Houses'), ('photo.jpg');").unwrap();
        for (operator, expected) in [("contains", 3), ("not_contains", 0)] {
            for value in [serde_json::json!(""), serde_json::json!("   ")] {
                let mut params = Vec::new();
                let condition = AFile::build_smart_name_condition(
                    "name", operator, &value, &mut params,
                ).unwrap();
                assert_eq!(condition, if operator == "contains" { "1 = 1" } else { "1 = 0" });
                let matches: usize = conn.prepare(&format!(
                    "SELECT COUNT(*) FROM names WHERE {condition}",
                )).unwrap().query_row([], |row| row.get(0)).unwrap();
                assert_eq!(matches, expected);
            }
        }
        // Non-string values remain a hard error rather than silently matching all.
        assert!(AFile::build_smart_name_condition("name", "contains", &serde_json::json!(null), &mut Vec::new()).is_err());
        assert!(AFile::build_smart_name_condition("name", "contains", &serde_json::json!(5), &mut Vec::new()).is_err());
    }

}

#[cfg(test)]
mod gps_rational_tests {
    use super::*;

    #[test]
    fn unsigned_gps_rationals_reject_nan_and_infinity() {
        for num in [0, 1] {
            assert_eq!(AFile::gps_rational_values(&Value::Rational(vec![exif::Rational { num, denom: 0 }])), None);
        }
        assert_eq!(AFile::gps_rational_values(&Value::Rational(vec![exif::Rational { num: 3, denom: 2 }])), Some(vec![1.5]));
    }

    #[test]
    fn signed_gps_rationals_reject_nan_and_infinity() {
        for num in [0, -1] {
            assert_eq!(AFile::gps_rational_values(&Value::SRational(vec![exif::SRational { num, denom: 0 }])), None);
        }
        assert_eq!(AFile::gps_rational_values(&Value::SRational(vec![exif::SRational { num: -3, denom: 2 }])), Some(vec![-1.5]));
    }
}

#[cfg(test)]
mod cloud_scan_tests {
    use super::*;

    fn stored(size: i64, modified: i64, pending: bool) -> AFile {
        AFile { size, modified_at: Some(modified), metadata_pending: pending, ..Default::default() }
    }

    #[test]
    fn online_only_files_are_never_read() {
        assert_eq!(cloud_scan_action(true, None, 10, Some(1)), CloudScanAction::InsertStub);
        assert_eq!(cloud_scan_action(true, Some(&stored(10, 1, false)), 10, Some(1)), CloudScanAction::MarkSeen);
        assert_eq!(cloud_scan_action(true, Some(&stored(10, 1, true)), 10, Some(1)), CloudScanAction::MarkSeen);
        assert_eq!(cloud_scan_action(true, Some(&stored(10, 1, false)), 11, Some(1)), CloudScanAction::UpdateStat);
        assert_eq!(cloud_scan_action(true, Some(&stored(10, 1, false)), 10, Some(2)), CloudScanAction::UpdateStat);
    }

    #[test]
    fn local_files_are_read_and_pending_ones_in_full() {
        assert_eq!(cloud_scan_action(false, None, 10, Some(1)), CloudScanAction::Read);
        assert_eq!(cloud_scan_action(false, Some(&stored(10, 1, false)), 10, Some(1)), CloudScanAction::Read);
        assert_eq!(cloud_scan_action(false, Some(&stored(10, 1, true)), 10, Some(1)), CloudScanAction::ReadPending);
    }
    #[test]
    fn cloud_state_refresh_preserves_pending_work_and_ignores_missing_or_unrelated_files() {
        let root = std::env::temp_dir().join(format!("lap-cloud-state-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("local.jpg"), b"metadata check only").unwrap();
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT,
            cloud_only INTEGER, metadata_pending INTEGER);
            INSERT INTO afiles VALUES (1,1,'local.jpg',1,1), (2,1,'missing.jpg',1,1),
                                      (3,2,'local.jpg',1,1);").unwrap();
        assert_eq!(AFile::refresh_cloud_state_on(&mut conn, 1, &root).unwrap(), (true, true));
        let states: Vec<(i64, bool, bool)> = conn.prepare(
            "SELECT id, cloud_only, metadata_pending FROM afiles ORDER BY id"
        ).unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(states, vec![(1,false,true), (2,true,true), (3,true,true)]);
        // The flag update must not consume pending work if indexing is interrupted.
        assert_eq!(AFile::refresh_cloud_state_on(&mut conn, 1, &root).unwrap(), (false, true));
        conn.execute("UPDATE afiles SET metadata_pending = 0 WHERE id = 1", []).unwrap();
        let writes = conn.total_changes();
        assert_eq!(AFile::refresh_cloud_state_on(&mut conn, 1, &root).unwrap(), (false, false));
        assert_eq!(conn.total_changes(), writes, "unchanged folders must not write to the DB");
        fs::remove_dir_all(root).unwrap();
    }

}

#[cfg(test)]
mod file_refresh_policy_tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("lap-refresh-policy-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn thumbnail_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE athumbs(id INTEGER PRIMARY KEY,file_id INTEGER,error_code INTEGER,
            thumb_data BLOB,thumb_key TEXT,thumb_mtime INTEGER,thumb_size INTEGER,updated_at INTEGER);
            INSERT INTO athumbs VALUES(1,10,0,zeroblob(1048576),'cached-key',123,512,123);").unwrap();
        conn
    }
    #[test]
    #[ignore = "requires LAP_NIKON_LENS_SAMPLES and an isolated test process"]
    fn explicit_refresh_backfills_lens_on_unchanged_files() {
        let fixture = Fixture::new();
        let profile = fixture.0.join("profile");
        t_config::set_app_identifier(profile.to_str().unwrap());
        assert!(t_config::get_app_data_dir().unwrap().starts_with(&fixture.0));
        create_db().unwrap();
        for path in std::env::var("LAP_NIKON_LENS_SAMPLES").unwrap().split(';') {
            let parent = Path::new(path).parent().unwrap().to_str().unwrap();
            let folder = {
                let conn = open_conn().unwrap();
                conn.execute("INSERT INTO albums(name,path) VALUES('fixture',?1)", [parent]).unwrap();
                let album = conn.last_insert_rowid();
                conn.execute("INSERT INTO afolders(album_id,name,path) VALUES(?1,'fixture',?2)", params![album,parent]).unwrap();
                conn.last_insert_rowid()
            };
            let mut file = AFile::new(folder, path, 3).unwrap();
            let expected_lens = file.e_lens_model.take().expect("sample must have a known lens");
            let expected_make = file.e_lens_make.take();
            file.last_scan_time = Some(i64::MAX);
            file.rating = Some(4);
            file.is_favorite = Some(true);
            file.comments = Some("Keep this comment".into());
            file.insert().unwrap();
            let id = AFile::fetch(folder, path).unwrap().unwrap().id.unwrap();
            let background = AFile::refresh_metadata(id, false).unwrap();
            assert!(background.file.e_lens_model.is_none());
            let refreshed = AFile::refresh_metadata(id, true).unwrap();
            assert!(!refreshed.skipped);
            assert_eq!(refreshed.size_delta, 0);
            assert_eq!(refreshed.file.e_lens_model.as_deref(), Some(expected_lens.as_str()));
            assert_eq!(refreshed.file.e_lens_make, expected_make);
            assert_eq!(refreshed.file.rating, Some(4));
            assert_eq!(refreshed.file.is_favorite, Some(true));
            assert_eq!(refreshed.file.comments.as_deref(), Some("Keep this comment"));
            println!("Refreshed unchanged {path}: {expected_lens}");
        }
        clear_conn_pool();
    }

    #[test]
    fn metadata_uses_source_version_and_pending_without_backfilling_unknown_fields() {
        let f = Fixture::new();
        let path = f.0.join("a.jpg");
        fs::write(&path, b"image").unwrap();
        let info = fs::metadata(&path).unwrap();
        let mut file = AFile {
            size: i64::try_from(info.len()).unwrap_or(i64::MAX),
            modified_at: t_utils::systemtime_to_timestamp(info.modified().ok()),
            last_scan_time: Some(i64::MAX),
            ..Default::default()
        };
        assert!(!file.needs_extraction(&info));
        file.metadata_pending = true;
        assert!(file.needs_extraction(&info));
        file.metadata_pending = false;
        file.cloud_only = true;
        assert!(file.needs_extraction(&info));
        file.cloud_only = false;
        file.size += 1;
        assert!(file.needs_extraction(&info));
        file.size -= 1;
        file.modified_at = Some(1);
        assert!(file.needs_extraction(&info));
    }
    #[test]
    fn lightweight_cache_query_does_not_return_legacy_blob_or_base64() {
        let conn = thumbnail_db();
        let (thumb, has_blob) = AThumb::fetch_record_on(&conn, 10).unwrap().unwrap();
        assert!(has_blob);
        assert!(thumb.thumb_data.is_none());
        assert!(thumb.thumb_data_base64.is_none());
        assert_eq!(thumb.thumb_key.as_deref(), Some("cached-key"));
        assert!(AThumb::fetch_record_on(&conn, 99).unwrap().is_none());
    }
    #[test]
    fn browsing_retains_cached_versions_and_invalidation_markers_without_writes() {
        let f = Fixture::new();
        let path = f.0.join("changed.jpg");
        fs::write(&path, b"not readable metadata: browsing must not extract it").unwrap();
        for stamp in [Some(1), None] {
            for key in [Some("stored-key".to_string()), None] {
                let cached = AThumb {
                    id: Some(1), file_id: 10, error_code: 0,
                    thumb_data: Some(vec![1, 2, 3]), thumb_data_base64: Some("AQID".into()),
                    thumb_key: key.clone(), thumb_mtime: stamp, thumb_size: Some(256), updated_at: Some(1),
                };
                let result = AThumb::resolve_fetched_thumb_if_available(cached, path.to_str().unwrap(), false, true)
                    .unwrap().unwrap();
                assert_eq!(result.thumb_key, key);
                assert_eq!(result.thumb_mtime, stamp);
                assert_eq!(result.thumb_size, Some(256));
                assert_eq!(result.updated_at, Some(1));
                assert_eq!(result.thumb_data, Some(vec![1, 2, 3]));
                assert!(result.is_stale(path.to_str().unwrap()), "scan/refresh must still see stale cache");
            }
        }
        for data in [None, Some(Vec::new())] {
            let cached = AThumb { id: Some(1), file_id: 10, error_code: 0, thumb_data: data,
                thumb_data_base64: None, thumb_key: Some("missing-cache".into()), thumb_mtime: Some(1),
                thumb_size: Some(256), updated_at: Some(1) };
            assert!(AThumb::resolve_fetched_thumb_if_available(cached, path.to_str().unwrap(), false, true).unwrap().is_none());
        }
    }

    #[test]
    fn missing_empty_and_nonempty_cache_files_are_checked_without_decoding() {
        let f = Fixture::new();
        let path = f.0.join("cached.jpg");
        assert!(!AThumb::cache_path_present(&path).unwrap());
        fs::write(&path, b"").unwrap();
        assert!(!AThumb::cache_path_present(&path).unwrap());
        fs::write(&path, b"decoder validates these bytes only when displayed").unwrap();
        assert!(AThumb::cache_path_present(&path).unwrap());
        assert!(!AThumb::cache_path_present(&f.0).unwrap());
    }
    #[test]
    fn marking_cache_stale_preserves_previous_bytes_and_key() {
        let conn = thumbnail_db();
        AThumb::mark_stale_on(&conn, 10).unwrap();
        let (thumb, has_blob) = AThumb::fetch_record_on(&conn, 10).unwrap().unwrap();
        assert!(has_blob);
        assert_eq!(thumb.thumb_key.as_deref(), Some("cached-key"));
        assert_eq!(thumb.thumb_mtime, None);
        let f = Fixture::new();
        let path = f.0.join("a.jpg");
        fs::write(&path, b"original").unwrap();
        assert!(thumb.is_stale(path.to_str().unwrap()));
        assert_eq!(
            conn.query_row(
                "SELECT length(thumb_data) FROM athumbs WHERE file_id=10",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1048576
        );
    }
    #[test]
    fn failure_cache_expires_and_source_version_changes_allow_a_retry() {
        let key = uuid::Uuid::new_v4().to_string();
        remember_refresh_failure(key.clone(), "v1".into(), "decode failed".into(), false);
        assert_eq!(
            recent_refresh_failure(&key, "v1"),
            Some(("decode failed".into(), false))
        );
        assert_eq!(recent_refresh_failure(&key, "v2"), None);
        remember_refresh_failure(key.clone(), "v2".into(), "XMP failed".into(), true);
        REFRESH_FAILURES
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .get_mut(&key)
            .unwrap()
            .at = std::time::Instant::now() - Duration::from_secs(31);
        assert_eq!(recent_refresh_failure(&key, "v2"), None);
    }

    #[test]
    fn stable_metadata_extraction_retries_after_stat_revalidation_and_transient_reads() {
        // First read sees stale pre-open version (SMB stat cache), second read stabilizes.
        let mut versions = ["v1", "v2", "v2", "v2"].into_iter();
        let mut attempts = 0usize;
        let value = AFile::extract_with_stability(
            || versions.next().unwrap_or("v2").to_string(),
            || {
                attempts += 1;
                Ok(attempts)
            },
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(value, 2);
        assert_eq!(attempts, 2);

        // Transient mid-replace IO error retries and succeeds on next attempt.
        let mut attempts = 0usize;
        let value = AFile::extract_with_stability(
            || "v1".to_string(),
            || {
                attempts += 1;
                if attempts == 1 {
                    Err("Resource temporarily unavailable".into())
                } else {
                    Ok("recovered")
                }
            },
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(value, "recovered");
        assert_eq!(attempts, 2);

        // Continuously changing source still fails after max attempts.
        let mut seq = 0usize;
        let err = AFile::extract_with_stability(
            || {
                seq += 1;
                format!("v{seq}")
            },
            || Ok(()),
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(err, "Source changed during metadata extraction");
    }
}

#[cfg(test)]
mod location_group_tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("lap-location-group-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            TEST_DB_PATH.with(|path| path.replace(None));
            clear_conn_pool();
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn seed(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE albums (id INTEGER PRIMARY KEY, path TEXT,
                file_types INTEGER NOT NULL DEFAULT 7,
                small_image_filter INTEGER NOT NULL DEFAULT 0,
                excluded_folders TEXT NOT NULL DEFAULT '[]');
             CREATE TABLE afolders (id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT,
                is_excluded_from_search INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE afiles (id INTEGER PRIMARY KEY, folder_id INTEGER, file_type INTEGER,
                width INTEGER, height INTEGER, geo_cc TEXT, geo_admin1 TEXT, geo_name TEXT,
                live_photo_video_id INTEGER);
             INSERT INTO albums (id, path) VALUES (1, '/library');
             INSERT INTO afolders (id, album_id, path) VALUES (1, 1, '/library');
             -- No location at all: must never reach the sidebar.
             INSERT INTO afiles (id, folder_id, file_type) VALUES (1, 1, 1);
             INSERT INTO afiles (id, folder_id, file_type, geo_cc) VALUES (2, 1, 1, 'US');
             INSERT INTO afiles (id, folder_id, file_type, geo_cc, geo_admin1)
                 VALUES (3, 1, 1, 'US', 'California');
             INSERT INTO afiles (id, folder_id, file_type, geo_cc, geo_admin1, geo_name)
                 VALUES (4, 1, 1, 'US', 'California', 'San Francisco');
             INSERT INTO afiles (id, folder_id, file_type, geo_cc, geo_admin1, geo_name)
                 VALUES (5, 1, 1, 'DE', 'Berlin', 'Berlin');
             -- Live Photo video components stay out of the counts.
             INSERT INTO afiles (id, folder_id, file_type, geo_cc, geo_admin1, geo_name)
                 VALUES (6, 1, 1, 'IT', 'Lazio', 'Rome');
             INSERT INTO afiles (id, folder_id, file_type, live_photo_video_id) VALUES (7, 1, 2, 6);",
        )
        .unwrap();
    }

    #[test]
    fn unknown_country_query_matches_sidebar_count() {
        let fixture = Fixture::new();
        TEST_DB_PATH.with(|path| {
            path.replace(Some(
                fixture.0.join("catalog.db").to_str().unwrap().to_string(),
            ))
        });
        let conn = open_conn().unwrap();
        seed(&conn);
        conn.execute_batch("INSERT INTO afiles (id, folder_id, file_type, geo_admin1) VALUES (8, 1, 1, 'California');
            INSERT INTO afiles (id, folder_id, file_type, geo_cc, geo_admin1, geo_name) VALUES (9, 1, 1, '', '', 'Paris');
            INSERT INTO afiles (id, folder_id, file_type, geo_cc, geo_admin1, geo_name) VALUES (10, 1, 1, '', '', '');").unwrap();
        let mut params: QueryParams = serde_json::from_value(serde_json::json!({
            "searchFileName":"", "searchFileType":0, "sortType":0, "sortOrder":0,
            "searchAllSubfolders":"", "searchFolder":"", "startDate":0, "endDate":0,
            "calendarSort":0, "make":"", "model":"", "lensMake":"", "lensModel":"",
            "locationCc":"", "locationDepth":1, "locationAdmin1":"", "locationName":"",
            "isFavorite":false, "rating":-1, "tagId":0, "personId":0
        }))
        .unwrap();
        let sidebar_count: i64 = ALocation::get_from_db(0)
            .unwrap()
            .iter()
            .filter(|location| location.cc.is_empty())
            .flat_map(|location| location.counts.iter())
            .sum();
        assert_eq!(sidebar_count, 2);
        for (depth, admin1, name, expected) in [
            (1, "", "", vec![8_i64, 9]),
            (2, "", "", vec![9]),
            (3, "", "Paris", vec![9]),
        ] {
            params.location_depth = depth;
            params.location_admin1 = admin1.into();
            params.location_name = name.into();
            let (joins, conditions, values) = AFile::build_search_query_parts(&params);
            let mut stmt = conn.prepare(&format!("SELECT a.id FROM afiles a JOIN afolders b ON b.id = a.folder_id {joins} {conditions} ORDER BY a.id")).unwrap();
            let ids: Vec<i64> = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(ids, expected);
            if depth == 1 {
                assert_eq!(i64::try_from(ids.len()).unwrap_or(i64::MAX), sidebar_count);
            }
        }
    }

    #[test]
    fn sidebar_groups_partial_locations_and_skips_files_without_any_location() {
        let fixture = Fixture::new();
        TEST_DB_PATH.with(|path| {
            path.replace(Some(
                fixture.0.join("catalog.db").to_str().unwrap().to_string(),
            ))
        });
        {
            let conn = open_conn().unwrap();
            seed(&conn);
        }

        let mut grouped: Vec<(String, String, Vec<String>, Vec<i64>)> = ALocation::get_from_db(0)
            .unwrap()
            .into_iter()
            .map(|location| {
                (
                    location.cc,
                    location.admin1,
                    location.names,
                    location.counts,
                )
            })
            .collect();
        grouped.sort();

        assert_eq!(
            grouped,
            vec![
                ("DE".into(), "Berlin".into(), vec!["Berlin".into()], vec![1]),
                ("US".into(), "".into(), vec!["".into()], vec![1]),
                (
                    "US".into(),
                    "California".into(),
                    vec!["".into(), "San Francisco".into()],
                    vec![1, 1]
                ),
            ]
        );
    }
}


#[cfg(test)]
mod multi_tag_filter_tests {
    use super::*;

    #[test]
    fn all_any_empty_and_subtree_filters() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE albums(id INTEGER PRIMARY KEY, path TEXT, file_types INTEGER, small_image_filter INTEGER, excluded_folders TEXT);
            INSERT INTO albums VALUES(1,'/',7,NULL,'[]');
            CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER);
            INSERT INTO afolders VALUES(1,1,'/photos',0);
            CREATE TABLE afiles(id INTEGER PRIMARY KEY, folder_id INTEGER, live_photo_video_id INTEGER, width INTEGER, height INTEGER, file_type INTEGER);
            INSERT INTO afiles VALUES(1,1,NULL,1000,1000,1),(2,1,NULL,1000,1000,1),(3,1,NULL,1000,1000,1);
            CREATE TABLE atags(id INTEGER PRIMARY KEY,parent_id INTEGER);
            INSERT INTO atags VALUES(10,NULL),(11,10),(20,NULL);
            CREATE TABLE afile_tags(file_id INTEGER, tag_id INTEGER, PRIMARY KEY(file_id,tag_id));
            INSERT INTO afile_tags VALUES(1,11),(1,20),(2,10),(3,20);").unwrap();
        let mut params: QueryParams = serde_json::from_value(serde_json::json!({
            "searchFileName":"","searchFileType":0,"sortType":0,"sortOrder":0,
            "searchAllSubfolders":"","searchFolder":"","startDate":0,"endDate":0,
            "calendarSort":0,"make":"","model":"","lensMake":"","lensModel":"",
            "locationAdmin1":"","locationName":"","isFavorite":false,"rating":-1,"tagId":0
        })).unwrap();
        for (ids, any, expected) in [
            (vec![10,20],false,vec![1_i64]),
            (vec![10,20],true,vec![1,2,3]),
            (vec![10,11],false,vec![1]),
            (vec![10,10],true,vec![1,2]),
            (vec![],false,vec![]),
            (vec![],true,vec![]),
        ] {
            params.tag_filter = Some(TagFilter { ids, any });
            let (joins, conditions, values) = AFile::build_search_query_parts(&params);
            let mut stmt = conn.prepare(&format!("SELECT a.id FROM afiles a JOIN afolders b ON b.id=a.folder_id {joins}{conditions} ORDER BY a.id")).unwrap();
            let actual = stmt.query_map(rusqlite::params_from_iter(values.iter()), |row| row.get::<_,i64>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
            assert_eq!(actual, expected);
        }
    }
}

#[cfg(test)]
mod browser_filter_tests {
    use super::*;

    #[test]
    fn rating_comparisons() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER, rating INTEGER); CREATE TABLE atags(id INTEGER, parent_id INTEGER);
            CREATE TABLE afile_tags(file_id INTEGER, tag_id INTEGER);
            INSERT INTO afiles VALUES(1,0),(2,3),(3,4),(4,5);
            INSERT INTO atags VALUES(10,NULL),(11,10),(20,NULL);
            INSERT INTO afile_tags VALUES(2,11),(3,10),(3,20),(4,20);").unwrap();
        let count = |filters: BrowserFilters| {
            let mut conditions = Vec::new();
            AFile::append_browser_filters(&filters, &mut conditions);
            conn.query_row(&format!("SELECT COUNT(*) FROM afiles a WHERE {}", conditions.join(" AND ")), [], |row| row.get::<_, i64>(0)).unwrap()
        };
        for (op, expected) in [("gte", 2), ("eq", 1), ("lte", 3)] {
            assert_eq!(count(BrowserFilters { rating: Some(4), rating_op: op.into(), ..Default::default() }), expected);
        }
    }

    #[test]
    fn filters_intersect_and_untagged_uses_membership() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER, is_favorite INTEGER, rating INTEGER, culling_flag INTEGER);
            CREATE TABLE afile_tags(file_id INTEGER, tag_id INTEGER);
            INSERT INTO afiles VALUES(1,1,0,1),(2,1,0,1),(3,0,0,1),(4,1,5,1);
            INSERT INTO afile_tags VALUES(2,10);").unwrap();
        let filters = BrowserFilters { favorite: Some(1), rating: Some(0), culling: Some(1), tags: Some(0), ..Default::default() };
        let mut conditions = Vec::new();
        AFile::append_browser_filters(&filters, &mut conditions);
        let sql = format!("SELECT a.id FROM afiles a WHERE {}", conditions.join(" AND "));
        let ids = conn.prepare(&sql).unwrap().query_map([], |row| row.get::<_, i64>(0)).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(ids, vec![1]);
        conditions.clear();
        AFile::append_browser_filters(&BrowserFilters::default(), &mut conditions);
        assert!(conditions.is_empty());
        AFile::append_browser_filters(&BrowserFilters { rating: Some(-2), ..Default::default() }, &mut conditions);
        let sql = format!("SELECT COUNT(*) FROM afiles a WHERE {}", conditions.join(" AND "));
        assert_eq!(conn.query_row(&sql, [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    }
}

#[cfg(test)]
mod synchronized_group_sort_tests {
    use super::*;

    #[test]
    fn group_direction_follows_item_direction_without_changing_group_basis() {
        for group in [GROUP_BY_DATE_DAY, GROUP_BY_DATE_MONTH, GROUP_BY_DATE_YEAR, GROUP_BY_FOLDER_PATH,
            GROUP_BY_RATING, GROUP_BY_FILE_TYPE, GROUP_BY_CULLING, GROUP_BY_LOCATION, GROUP_BY_CAMERA, GROUP_BY_LENS] {
            let asc = AFile::synchronized_group_order(group, 0, 0, 0, 0);
            let desc = AFile::synchronized_group_order(group, 0, 0, 0, 1);
            assert_ne!(asc, desc, "group {group}");
            assert!(asc.contains("ASC"), "{asc}");
            assert!(desc.contains("DESC"), "{desc}");
        }
        assert!(AFile::synchronized_group_order(GROUP_BY_FOLDER_PATH, 3, 0, 0, 0).contains("MAX(group_sort) ASC"));
        assert!(AFile::synchronized_group_order(GROUP_BY_CAMERA, 0, 0, 2, 1).contains("COUNT(*) DESC"));
    }

    #[test]
    fn group_order_applies_to_real_sqlite_rows() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE grouped(group_id TEXT, label TEXT, group_sort TEXT);
             INSERT INTO grouped VALUES
                ('folder-b', 'B', '2'),
                ('folder-a', 'A', '1'),
                ('5', 'Five', '5'),
                ('1', 'One', '1'),
                ('unknown-camera', 'Unknown', '0'),
                ('Canon', 'Canon', '2'),
                ('Sony', 'Sony', '1');"
        ).unwrap();

        let ids = |group_by: i64, folder_sort: i64, category_sort: i64, sort_order: i64, scope: &str| {
            let order = AFile::synchronized_group_order(group_by, folder_sort, 0, category_sort, sort_order);
            let sql = format!("SELECT group_id FROM grouped WHERE {scope} GROUP BY group_id, label ORDER BY {order}");
            conn.prepare(&sql).unwrap()
                .query_map([], |row| row.get::<_, String>(0)).unwrap()
                .collect::<Result<Vec<_>, _>>().unwrap()
        };

        assert_eq!(ids(GROUP_BY_FOLDER_PATH, 2, 0, 0, "group_id LIKE 'folder-%'"), vec!["folder-a", "folder-b"]);
        assert_eq!(ids(GROUP_BY_FOLDER_PATH, 2, 0, 1, "group_id LIKE 'folder-%'"), vec!["folder-b", "folder-a"]);
        assert_eq!(ids(GROUP_BY_RATING, 0, 0, 0, "group_id IN ('1','5')"), vec!["1", "5"]);
        assert_eq!(ids(GROUP_BY_RATING, 0, 0, 1, "group_id IN ('1','5')"), vec!["5", "1"]);
        assert_eq!(ids(GROUP_BY_CAMERA, 0, 0, 0, "group_id IN ('Canon','Sony','unknown-camera')"), vec!["Sony", "Canon", "unknown-camera"]);
        assert_eq!(ids(GROUP_BY_CAMERA, 0, 0, 1, "group_id IN ('Canon','Sony','unknown-camera')"), vec!["Canon", "Sony", "unknown-camera"]);
    }
}

#[cfg(test)]
mod scoped_image_search_tests {
    use super::*;

    #[test]
    fn scope_restricts_embedding_candidates_including_empty_scope() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE afiles(id INTEGER, embeds BLOB); INSERT INTO afiles VALUES(1,x'00'),(2,x'00'),(3,x'00');").unwrap();
        for (scope, expected) in [(Some(&[1_i64, 3][..]), vec![1, 3]), (Some(&[][..]), vec![])] {
            let (clause, scope_json): (String, Option<String>) = AFile::image_search_scope_condition(scope).unwrap();
            let sql = format!("SELECT a.id FROM afiles a WHERE a.embeds IS NOT NULL{clause} ORDER BY a.id");
            let mut stmt = conn.prepare(&sql).unwrap();
            let ids = stmt.query_map(rusqlite::params_from_iter(scope_json.iter()), |row| row.get::<_, i64>(0))
                .unwrap().collect::<Result<Vec<_>, _>>().unwrap();
            assert_eq!(ids, expected);
        }
    }
}

#[cfg(test)]
mod album_relink_tests {
    use super::*;
    struct Catalog {
        dir: PathBuf,
        conn: rusqlite::Connection,
        old: String,
        target: String,
    }
    impl Drop for Catalog {
        fn drop(&mut self) {
            if let Ok(empty) = rusqlite::Connection::open_in_memory() {
                drop(std::mem::replace(&mut self.conn, empty));
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    impl Catalog {
        fn apply(&mut self) -> Result<(), String> {
            let locations = Album::relink_locations(&self.conn, 1, &self.old)?;
            let target = t_utils::validate_relink_location(&self.old, &self.target, &locations)?;
            Album::apply_relink(&mut self.conn, 1, &self.old, target.to_str().unwrap(), &locations)
        }

        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("lap-relink-{}", uuid::Uuid::new_v4()));
            let old = dir.join("offline").to_str().unwrap().to_owned();
            let target = dir.join("new");
            fs::create_dir_all(target.join("child")).unwrap();
            fs::write(target.join("same.jpg"), b"123").unwrap();
            fs::write(target.join("child/changed.jpg"), b"12345").unwrap();
            let conn = rusqlite::Connection::open(dir.join("catalog.db")).unwrap();
            conn.execute_batch("PRAGMA foreign_keys=ON;
                CREATE TABLE albums(id INTEGER PRIMARY KEY,path TEXT UNIQUE);
                CREATE TABLE afolders(id INTEGER PRIMARY KEY,album_id INTEGER REFERENCES albums(id) ON DELETE CASCADE,path TEXT,name TEXT,inode INTEGER);
                CREATE TABLE afiles(id INTEGER PRIMARY KEY,folder_id INTEGER REFERENCES afolders(id) ON DELETE CASCADE,name TEXT,size INTEGER,rating INTEGER,comments TEXT,inode INTEGER);
                CREATE TABLE tags(file_id INTEGER REFERENCES afiles(id) ON DELETE CASCADE,tag TEXT);
                CREATE TABLE collections(file_id INTEGER REFERENCES afiles(id) ON DELETE CASCADE,collection TEXT);").unwrap();
            conn.execute("INSERT INTO albums VALUES(1,?1)", [&old])
                .unwrap();
            conn.execute("INSERT INTO afolders(id,album_id,path,name) VALUES(10,1,?1,'offline')", [&old])
                .unwrap();
            conn.execute(
                "INSERT INTO afolders(id,album_id,path,name) VALUES(11,1,?1,'child')",
                [Path::new(&old).join("child").to_str().unwrap()],
            )
            .unwrap();
            conn.execute_batch("INSERT INTO afiles(id,folder_id,name,size,rating,comments) VALUES(100,10,'same.jpg',3,5,'keep'),(101,11,'changed.jpg',3,4,'changed'),(102,11,'missing.jpg',4,3,'missing');
                INSERT INTO tags VALUES(102,'important'); INSERT INTO collections VALUES(100,'archive');").unwrap();
            Self {
                dir,
                conn,
                old,
                target: target.to_str().unwrap().to_owned(),
            }
        }
    }
    #[test]
    fn relink_invalidates_old_inodes_before_scanning_another_filesystem() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_DB_PATH.with(|path| path.replace(None));
            }
        }
        let mut c = Catalog::new();
        let inode = t_utils::FileInfo::new(&c.target).unwrap().inode.cast_signed();
        assert_ne!(inode, 0);
        c.conn
            .execute("UPDATE afolders SET inode=?1 WHERE id=11", [inode])
            .unwrap();
        c.conn.execute("UPDATE afiles SET inode=123", []).unwrap();
        c.conn
            .execute(
                "INSERT INTO afolders(id,album_id,path,name,inode) VALUES(12,1,?1,'legacy',?2)",
                params![c.dir.join("legacy").to_str().unwrap(), inode],
            )
            .unwrap();
        c.apply().unwrap();
        assert_eq!(
            c.conn
                .query_row(
                    "SELECT COUNT(*) FROM afolders WHERE inode IS NOT NULL",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            c.conn
                .query_row(
                    "SELECT COUNT(*) FROM afiles WHERE inode IS NOT NULL",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        TEST_DB_PATH
            .with(|path| path.replace(Some(c.dir.join("catalog.db").to_str().unwrap().to_owned())));
        let _reset = Reset;
        let target = fs::canonicalize(&c.target).unwrap();
        assert!(
            AFolder::migrate_path_by_inode(1, target.to_str().unwrap(), Some(inode))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            c.conn
                .query_row("SELECT COUNT(*) FROM afiles", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
        assert_eq!(
            c.conn
                .query_row("SELECT tag FROM tags WHERE file_id=102", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            "important"
        );
    }

    #[test]
    fn relink_commit_rechecks_catalog_changes_without_touching_the_filesystem() {
        let mut c = Catalog::new();
        let locations = Album::relink_locations(&c.conn, 1, &c.old).unwrap();
        let target = t_utils::validate_relink_location(&c.old, &c.target, &locations).unwrap();
        c.conn
            .execute(
                "INSERT INTO albums VALUES(2,?1)",
                [target.to_str().unwrap()],
            )
            .unwrap();
        assert_eq!(
            Album::apply_relink(&mut c.conn, 1, &c.old, target.to_str().unwrap(), &locations)
                .unwrap_err(),
            "album.relink.errors.changed"
        );
        assert_eq!(
            c.conn
                .query_row("SELECT path FROM albums WHERE id=1", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            c.old
        );
        c.conn.execute("DELETE FROM albums WHERE id=2", []).unwrap();
        // Losing access after preflight must not trigger a filesystem probe under commit locks.
        fs::remove_dir_all(&target).unwrap();
        Album::apply_relink(&mut c.conn, 1, &c.old, target.to_str().unwrap(), &locations).unwrap();
        assert_eq!(
            c.conn
                .query_row("SELECT path FROM albums WHERE id=1", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            target.to_str().unwrap()
        );
    }

    #[test]
    fn relink_checks_offline_catalog_and_preserves_identities_and_missing_metadata() {
        let mut c = Catalog::new();
        let catalog = Album::relink_catalog(&c.conn, 1, &c.old, true).unwrap();
        assert_eq!(catalog.files, 3); assert_eq!(catalog.folders, 2); assert_eq!(catalog.size, 10);
        assert_eq!(catalog.entries.len(), 3);
        let before: Vec<(i64, i64, String, i64, String)> = c
            .conn
            .prepare("SELECT id,folder_id,name,rating,comments FROM afiles ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        c.apply().unwrap();
        let after: Vec<(i64, i64, String, i64, String)> = c
            .conn
            .prepare("SELECT id,folder_id,name,rating,comments FROM afiles ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(before, after);
        let path: String = c
            .conn
            .query_row("SELECT path FROM afolders WHERE id=11", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            Path::new(&path),
            t_utils::strip_windows_verbatim_prefix(fs::canonicalize(&c.target).unwrap()).join("child")
        );
        assert_eq!(
            c.conn
                .query_row("SELECT tag FROM tags WHERE file_id=102", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            "important"
        );
        assert_eq!(
            c.conn
                .query_row(
                    "SELECT collection FROM collections WHERE file_id=100",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "archive"
        );
        assert!(!Path::new(&c.old).exists());
        assert_eq!(
            fs::read(Path::new(&c.target).join("same.jpg")).unwrap(),
            b"123"
        );
    }
    #[test]
    fn relink_catalog_reads_100_000_rows_into_one_path_index() {
        let c = Catalog::new();
        c.conn.execute_batch("WITH RECURSIVE n(id) AS (SELECT 1000 UNION ALL SELECT id+1 FROM n WHERE id<100999) INSERT INTO afiles(id,folder_id,name,size,rating,comments) SELECT id,10,printf('image-%d.jpg',id),1,0,'' FROM n;").unwrap();
        let catalog = Album::relink_catalog(&c.conn, 1, &c.old, true).unwrap();
        assert_eq!(catalog.files, 100003);
        assert_eq!(catalog.entries.len(), 100003);
    }

    #[test]
    fn mixed_historical_roots_are_missing_and_preserved_during_relink() {
        let mut c = Catalog::new();
        let legacy = c.dir.join("legacy").to_str().unwrap().to_owned();
        c.conn.execute("INSERT INTO afolders(id,album_id,path,name) VALUES(12,1,?1,'legacy')", [&legacy]).unwrap();
        c.conn.execute("INSERT INTO afiles(id,folder_id,name,size,rating,comments) VALUES(103,12,'same.jpg',3,5,'historic metadata')", []).unwrap();
        c.conn.execute("INSERT INTO afolders(id,album_id,path,name) VALUES(13,1,?1,'duplicate root')", [format!("{}{}", c.old, std::path::MAIN_SEPARATOR)]).unwrap();
        c.conn.execute("INSERT INTO afiles(id,folder_id,name,size,rating,comments) VALUES(104,13,'same.jpg',3,4,'duplicate metadata')", []).unwrap();
        let catalog = Album::relink_catalog(&c.conn, 1, &c.old, true).unwrap();
        assert_eq!(catalog.files, 5);
        assert_eq!(catalog.unmatched, 1);
        assert_eq!(catalog.entries[Path::new("same.jpg")].len(), 2);
        c.apply().unwrap();
        assert_eq!(c.conn.query_row("SELECT path FROM afolders WHERE id=12", [], |r| r.get::<_,String>(0)).unwrap(), legacy);
        assert_eq!(c.conn.query_row("SELECT comments FROM afiles WHERE id=103", [], |r| r.get::<_,String>(0)).unwrap(), "historic metadata");
        assert_eq!(c.conn.query_row("SELECT COUNT(*) FROM afiles", [], |r| r.get::<_,i64>(0)).unwrap(), 5);
    }

    #[test]
    fn root_folder_migration_updates_the_album_root_in_the_same_transaction() {
        let mut c = Catalog::new();
        let renamed = c.dir.join("renamed").to_str().unwrap().to_owned();
        AFolder::apply_path_migrations(&mut c.conn, 1, vec![(c.old.clone(), renamed.clone())]).unwrap();
        let album: String = c.conn.query_row("SELECT path FROM albums WHERE id=1", [], |r| r.get(0)).unwrap();
        assert_eq!(album, renamed);
        assert_eq!(c.conn.query_row("SELECT COUNT(*) FROM afiles", [], |r| r.get::<_,i64>(0)).unwrap(), 3);
    }

    #[test]
    fn relink_preserves_outside_records_without_guessing_the_root() {
        let mut c = Catalog::new();
        let renamed = c.dir.join("renamed");
        c.conn.execute("UPDATE afolders SET path=?1 WHERE id=10", [renamed.to_str().unwrap()]).unwrap();
        c.conn.execute("UPDATE afolders SET path=?1 WHERE id=11", [renamed.join("child").to_str().unwrap()]).unwrap();
        let catalog = Album::relink_catalog(&c.conn, 1, &c.old, true).unwrap();
        assert_eq!(catalog.unmatched, 3);
        assert!(catalog.entries.is_empty());
        c.apply().unwrap();
        assert_eq!(c.conn.query_row("SELECT path FROM afolders WHERE id=10", [], |r| r.get::<_,String>(0)).unwrap(), renamed.to_str().unwrap());
        assert_eq!(c.conn.query_row("SELECT COUNT(*) FROM afiles", [], |r| r.get::<_,i64>(0)).unwrap(), 3);
    }

    #[test]
    fn relink_rejects_overlap_inaccessible_and_stale_locations() {
        let c = Catalog::new();
        assert!(Album::relink_locations(&c.conn, 1, "stale").is_err());
        assert!(t_utils::validate_relink_location(&c.old, &c.old, &[]).is_err());
        c.conn
            .execute(
                "INSERT INTO albums VALUES(2,?1)",
                [Path::new(&c.target).join("child").to_str().unwrap()],
            )
            .unwrap();
        assert!(t_utils::validate_relink_location(
            &c.old,
            &c.target,
            &Album::relink_locations(&c.conn, 1, &c.old).unwrap()
        )
        .unwrap_err()
        .contains("album.relink.errors.overlap"));
        c.conn.execute("DELETE FROM albums WHERE id=2", []).unwrap();
        assert!(t_utils::validate_relink_location(
            &c.old,
            Path::new(&c.target).join("child").to_str().unwrap(),
            &[],
        )
        .is_ok());
    }
    #[test]
    fn relink_rolls_back_all_folder_updates_when_a_later_update_fails() {
        let mut c = Catalog::new();
        c.conn.execute_batch("CREATE TRIGGER reject_relink BEFORE UPDATE OF path ON afolders WHEN OLD.id=11 BEGIN SELECT RAISE(ABORT,'rejected'); END;").unwrap();
        assert!(c.apply().is_err());
        let root: String = c
            .conn
            .query_row("SELECT path FROM afolders WHERE id=10", [], |r| r.get(0))
            .unwrap();
        let album: String = c
            .conn
            .query_row("SELECT path FROM albums WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(root, c.old);
        assert_eq!(album, c.old);
    }
}

#[cfg(test)]
mod capture_date_tests {
    use super::*;

    struct Photo {
        dir: PathBuf,
        path: PathBuf,
    }
    impl Drop for Photo {
        fn drop(&mut self) {
            TEST_DB_PATH.with(|path| path.replace(None));
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    impl Photo {
        fn new(original: Option<&str>, digitized: Option<&str>, modified: Option<&str>) -> Self {
            let dir = std::env::temp_dir().join(format!("lap-capture-date-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            let path = dir.join("developed.jpg");
            image::RgbImage::new(2, 2).save(&path).unwrap();
            let fields: Vec<_> = [(Tag::DateTimeOriginal, original), (Tag::DateTimeDigitized, digitized), (Tag::DateTime, modified)]
                .into_iter().filter_map(|(tag, date)| date.map(|date| exif::Field {
                    tag, ifd_num: In::PRIMARY, value: Value::Ascii(vec![date.as_bytes().to_vec()]),
                })).collect();
            if !fields.is_empty() {
                let mut writer = exif::experimental::Writer::new();
                for field in &fields { writer.push_field(field); }
                let mut tiff = std::io::Cursor::new(Vec::new());
                writer.write(&mut tiff, true).unwrap();
                let tiff = tiff.into_inner();
                let jpeg = fs::read(&path).unwrap();
                let mut output = jpeg[..2].to_vec();
                output.extend_from_slice(&[0xff, 0xe1]);
                output.extend_from_slice(&u16::try_from(tiff.len() + 8).unwrap_or(u16::MAX).to_be_bytes());
                output.extend_from_slice(b"Exif\0\0");
                output.extend_from_slice(&tiff);
                output.extend_from_slice(&jpeg[2..]);
                fs::write(&path, output).unwrap();
            }
            Self { dir, path }
        }
    }

    #[test]
    fn capture_dates_match_for_scan_import_and_native_refresh() {
        let original = "2020:01:02 03:04:05";
        let digitized = "2021:02:03 04:05:06";
        let modified = "2026:12:01 08:00:00";
        for (original, digitized, modify, expected) in [
            (Some(original), Some(digitized), Some(modified), Some(original)),
            (None, Some(digitized), Some(modified), Some(digitized)),
            (Some("invalid"), Some(digitized), Some(modified), Some(digitized)),
            (None, None, Some(modified), Some(modified)),
            (None, None, None, None),
        ] {
            let photo = Photo::new(original, digitized, modify);
            let path = photo.path.to_str().unwrap();
            let file = AFile::new(0, path, 1).unwrap();
            let taken = expected.and_then(t_utils::meta_date_to_timestamp)
                .or_else(|| t_utils::FileInfo::new(path).unwrap().modified);
            assert_eq!(file.e_date_time.as_deref(), expected);
            assert_eq!(file.taken_date, taken);
            assert_eq!(AFile::native_capture_date(path, 1, None).unwrap(), (file.e_date_time.clone(), taken));
            assert_eq!(Some(AFile::capture_timestamp_with_raw_info(path, 1, None).unwrap()), taken);
        }
    }

    #[test]
    fn capture_date_prefers_backend_original_over_native_create_date_and_preserves_raw_timestamp() {
        let photo = Photo::new(None, Some("2021:02:03 04:05:06"), Some("2026:12:01 08:00:00"));
        let exif = t_image::read_exif_permissive(photo.path.to_str().unwrap());
        let header = fs::read(&photo.path).unwrap();
        let original = "2020:01:02 03:04:05";
        let deep = crate::metadata::embedded::Metadata { date: Some(original.into()), ..Default::default() };
        let taken = t_utils::meta_date_to_timestamp(original).unwrap();
        assert_eq!(AFile::photo_capture_date(&exif, Some(&header), &deep, None, Some(1)), (Some(original.into()), Some(taken)));
        let selected = AFile::photo_capture_date(&exif, Some(&header), &Default::default(), Some(taken), Some(1));
        assert_eq!(selected.1, Some(taken));
        assert_eq!(selected.0.as_deref().and_then(t_utils::meta_date_to_timestamp), Some(taken));
        let deep = crate::metadata::embedded::read(&photo.path);
        assert_eq!(deep.digitized_date.as_deref().and_then(t_utils::meta_date_to_timestamp), t_utils::meta_date_to_timestamp("2021:02:03 04:05:06"));
        let raw_info = t_libraw::RawInfo {
            dimensions: Some((2, 2)),
            meta: t_libraw::RawMeta {
                make: None, model: None, software: None, artist: None, description: None,
                timestamp: Some(taken), iso_speed: None, shutter: None, aperture: None,
                focal_len: None, flash_used: None, lens_make: None, lens_model: None,
            },
        };
        let path = photo.path.to_str().unwrap();
        let file = AFile::new_with_raw_info(0, path, 3, Some(raw_info.clone())).unwrap();
        assert_eq!(AFile::native_capture_date(path, 3, Some(&raw_info)).unwrap(), (file.e_date_time, file.taken_date));
        assert_eq!(AFile::capture_timestamp_with_raw_info(path, 3, Some(&raw_info)).unwrap(), taken);
    }

    #[test]
    fn explicit_refresh_repairs_saved_dates_without_losing_catalog_edits() {
        let original = "2020:01:02 03:04:05";
        let exported = "2026:12:01 08:00:00";
        let photo = Photo::new(None, Some(original), Some(exported));
        TEST_DB_PATH.with(|path| path.replace(Some(photo.dir.join("catalog.db").to_str().unwrap().to_owned())));
        create_db_internal().unwrap();
        let conn = open_conn().unwrap();
        conn.execute("INSERT INTO albums(id,name,path) VALUES(910627,'fixture',?1)", [photo.dir.to_str().unwrap()]).unwrap();
        let folder = AFolder::add_to_db(910627, photo.dir.to_str().unwrap()).unwrap();
        let mut old = AFile::new(folder.id.unwrap(), photo.path.to_str().unwrap(), 1).unwrap();
        old.e_date_time = Some(exported.into());
        old.taken_date = t_utils::meta_date_to_timestamp(exported);
        old.rating = Some(4);
        old.is_favorite = Some(true);
        old.comments = Some("Keep this comment".into());
        old.insert().unwrap();
        let id = AFile::fetch(folder.id.unwrap(), photo.path.to_str().unwrap()).unwrap().unwrap().id.unwrap();
        conn.execute_batch("INSERT INTO atags(id,name) VALUES(910627,'keep');
            INSERT INTO acollections(id,name,created_at,updated_at) VALUES(910627,'keep',0,0);").unwrap();
        conn.execute("INSERT INTO afile_tags(file_id,tag_id) VALUES(?1,910627)", [id]).unwrap();
        conn.execute("INSERT INTO acollections_files(collection_id,file_id,added_at) VALUES(910627,?1,0)", [id]).unwrap();
        let refreshed = AFile::refresh_metadata(id, true).unwrap();
        assert!(!refreshed.skipped);
        assert_eq!(refreshed.file.id, Some(id));
        assert_eq!(refreshed.file.e_date_time.as_deref(), Some(original));
        assert_eq!(refreshed.file.taken_date, t_utils::meta_date_to_timestamp(original));
        assert_eq!(refreshed.file.rating, Some(4));
        assert_eq!(refreshed.file.is_favorite, Some(true));
        assert_eq!(refreshed.file.comments.as_deref(), Some("Keep this comment"));
        for table in ["afile_tags", "acollections_files"] {
            assert_eq!(conn.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE file_id=?1"), [id], |r| r.get::<_, i64>(0)).unwrap(), 1);
        }
    }

    #[test]
    fn edited_capture_date_and_gps_survive_xmp_save_and_explicit_refresh() {
        struct RestoreImport(bool);
        impl Drop for RestoreImport {
            fn drop(&mut self) {
                crate::metadata::xmp::set_xmp_import_enabled(self.0);
            }
        }
        let _restore = RestoreImport(crate::metadata::xmp::is_xmp_import_enabled());

        for (import_enabled, exif_date) in [(true, None), (false, None), (false, Some("2020:01:02 03:04:05"))] {
            crate::metadata::xmp::set_xmp_import_enabled(import_enabled);
            let photo = Photo::new(None, exif_date, None);
            TEST_DB_PATH.with(|path| path.replace(Some(photo.dir.join("catalog.db").to_str().unwrap().to_owned())));
            create_db_internal().unwrap();
            let conn = open_conn().unwrap();
            conn.execute("INSERT INTO albums(id,name,path) VALUES(910628,'fixture',?1)", [photo.dir.to_str().unwrap()]).unwrap();
            let folder = AFolder::add_to_db(910628, photo.dir.to_str().unwrap()).unwrap();
            let file = AFile::new(folder.id.unwrap(), photo.path.to_str().unwrap(), 1).unwrap();
            file.insert().unwrap();
            let id = AFile::fetch(folder.id.unwrap(), photo.path.to_str().unwrap()).unwrap().unwrap().id.unwrap();

            let edited = "2026:12:11 23:34:07";
            let edited_ts = t_utils::meta_date_to_timestamp(edited).unwrap();
            conn.execute(
                "UPDATE afiles SET e_date_time=?1, taken_date=?2, gps_latitude=35.6762, gps_longitude=139.6503 WHERE id=?3",
                params![edited, edited_ts, id],
            ).unwrap();
            conn.execute(
                "INSERT INTO axmp_imports(file_id, dirty) VALUES(?1, ?2)
                 ON CONFLICT(file_id) DO UPDATE SET dirty = dirty | excluded.dirty",
                params![id, crate::metadata::schema::CAPTURE_DATE_BIT | crate::metadata::schema::GPS_BIT],
            ).unwrap();

            assert_eq!(crate::metadata::xmp::save_batch(&conn, &[id]).saved_ids, vec![id]);

            let refreshed = AFile::refresh_metadata(id, true).unwrap();
            assert_eq!(
                refreshed.file.e_date_time.as_deref(),
                Some(edited),
                "import_enabled={import_enabled}: e_date_time lost after save + refresh"
            );
            assert_eq!(
                refreshed.file.taken_date,
                Some(edited_ts),
                "import_enabled={import_enabled}: taken_date lost after save + refresh"
            );
            assert!(
                (refreshed.file.gps_latitude.unwrap() - 35.6762).abs() < 1e-4,
                "import_enabled={import_enabled}: gps_latitude lost after save + refresh"
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod scan_test_support {
    use super::*;

    pub struct Catalog(pub PathBuf);
    impl Catalog {
        pub fn new() -> Self {
            let id = uuid::Uuid::new_v4().to_string();
            let fixture = Self(std::env::temp_dir().join(format!("lap-directory-scan-{id}")));
            fs::create_dir_all(&fixture.0).unwrap();
            TEST_DB_PATH.with(|path| path.replace(Some(fixture.0.join("catalog.db").to_str().unwrap().to_owned())));
            crate::t_config::set_test_library_id(Some(format!("test-library-{id}")));
            create_db_internal().unwrap();
            fixture
        }

        pub fn album(&self, name: &str, scan_immediately: bool) -> (Album, AFolder) {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            let path = path.to_str().unwrap();
            let album = Album::add_album_to_db(path).unwrap();
            let id = album.id.unwrap();
            Album::edit(id, name, "", 7, 0, &[]).unwrap();
            if !scan_immediately { FolderScanState::defer_album(id, path).unwrap(); }
            (Album::get_album_by_id(id).unwrap(), AFolder::add_to_db(id, path).unwrap())
        }
    }
    impl Drop for Catalog {
        fn drop(&mut self) {
            TEST_DB_PATH.with(|path| path.replace(None));
            crate::t_config::set_test_library_id(None);
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod directory_scan_tests {
    use super::*;
    use super::scan_test_support::Catalog;

    #[test]
    fn migrations_26_27_preserve_legacy_counts_until_backfill_and_ignore_new_folders() {
        let fixture = Catalog::new();
        let (album, root) = fixture.album("legacy", true);
        let id = album.id.unwrap();
        let child_path = fixture.0.join("legacy/child");
        fs::create_dir(&child_path).unwrap();
        let child = AFolder::add_to_db(id, child_path.to_str().unwrap()).unwrap();
        let conn = open_conn().unwrap();
        conn.execute("UPDATE albums SET last_scan_time=123,skipped_count=95,skipped_size=950,failed_count=2,failed_size=20 WHERE id=?1", [id]).unwrap();
        for column in ["skipped_count", "skipped_size", "failed_count", "failed_size"] {
            conn.execute(&format!("ALTER TABLE folder_scan_state DROP COLUMN {column}"), []).unwrap();
        }
        conn.execute_batch("PRAGMA user_version=25;").unwrap();
        crate::t_migration::check_and_migrate(&conn).unwrap();
        crate::t_migration::check_and_migrate(&conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 39);
        let history = FolderScanCounts { skipped_count: 95, skipped_size: 950, failed_count: 2, failed_size: 20 };
        assert_eq!(FolderScanState::album_counts(id).unwrap(), history);
        assert_eq!(FolderScanState::directory_scan_failed(root.id.unwrap()).unwrap(), Some(false));
        let current = FolderScanCounts { skipped_count: 1, skipped_size: 10, ..Default::default() };
        FolderScanState::save_counts([(root.id.unwrap(), &current)]).unwrap();
        assert_eq!(FolderScanState::album_counts(id).unwrap(), history);
        FolderScanState::save_counts([(child.id.unwrap(), &FolderScanCounts::default())]).unwrap();
        assert_eq!(FolderScanState::album_counts(id).unwrap(), current);
        let added = fixture.0.join("legacy/new");
        fs::create_dir(&added).unwrap();
        AFolder::add_to_db(id, added.to_str().unwrap()).unwrap();
        assert_eq!(FolderScanState::album_counts(id).unwrap(), current);
        FolderScanState::save_counts([(root.id.unwrap(), &FolderScanCounts::default())]).unwrap();
        assert_eq!(FolderScanState::album_counts(id).unwrap(), FolderScanCounts::default());
    }

    #[test]
    fn deferred_album_tracks_visits_and_full_scan_cleans_only_its_marker() {
        let fixture = Catalog::new();
        let (album, root) = fixture.album("deferred", false);
        let id = album.id.unwrap();
        let child_path = fixture.0.join("deferred/child");
        fs::create_dir(&child_path).unwrap();
        let child = AFolder::add_to_db(id, child_path.to_str().unwrap()).unwrap();
        let (other, _) = fixture.album("other", false);
        assert!(FolderScanState::deferred_albums().unwrap().contains(&id));
        let unvisited = FolderScanState::unvisited_deferred_folders().unwrap();
        assert!(unvisited.contains(&root.id.unwrap()) && unvisited.contains(&child.id.unwrap()));
        assert!(AFolder::get_all_with_scan_state().unwrap().iter().find(|f| f.id == root.id).unwrap().is_unscanned);
        FolderScanState::save_counts([(root.id.unwrap(), &FolderScanCounts::default())]).unwrap();
        assert!(!AFolder::get_all_with_scan_state().unwrap().iter().find(|f| f.id == root.id).unwrap().is_unscanned);
        assert!(FolderScanState::unvisited_deferred_folders().unwrap().contains(&child.id.unwrap()));
        Album::update_last_scan_time(id, 123).unwrap();
        let deferred = FolderScanState::deferred_albums().unwrap();
        assert!(!deferred.contains(&id));
        assert!(deferred.contains(&other.id.unwrap()));
        let conn = open_conn().unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM folder_scan_state s JOIN afolders f ON f.id=s.folder_id WHERE f.album_id=?1 AND s.scanner=?2", params![id, FolderScanState::DEFERRED_ALBUM], |row| row.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(FolderScanState::directory_scan_failed(root.id.unwrap()).unwrap(), Some(false));
    }

    #[test]
    fn visible_counts_bind_the_album_scope_and_keep_global_queries_working() {
        let fixture = Catalog::new();
        let (first, first_folder) = fixture.album("first", true);
        let (second, second_folder) = fixture.album("second", true);
        let conn = open_conn().unwrap();
        for (folder_id, name) in [(first_folder.id.unwrap(), "a.jpg"), (first_folder.id.unwrap(), "b.jpg"), (second_folder.id.unwrap(), "c.jpg")] {
            conn.execute("INSERT INTO afiles(folder_id,name,size,file_type) VALUES(?1,?2,0,1)", params![folder_id, name]).unwrap();
        }
        let all = Album::get_visible_counts(None).unwrap();
        assert_eq!(all.get(&first.id.unwrap()), Some(&2));
        assert_eq!(all.get(&second.id.unwrap()), Some(&1));
        let scoped = Album::get_visible_counts(first.id).unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped.get(&first.id.unwrap()), Some(&2));
        assert!(Album::get_visible_counts(Some(i64::MAX)).unwrap().is_empty());
    }

    #[test]
    fn album_scan_checkpoint_roundtrips_and_keeps_completed_directories_seen() {
        let fixture = Catalog::new();
        let (album, root) = fixture.album("resume", true);
        let id = album.id.unwrap();
        let folder_id = root.id.unwrap();
        let root_path = root.path.clone();
        let conn = open_conn().unwrap();
        conn.execute(
            "INSERT INTO afiles(folder_id,name,size,file_type,last_scan_time) VALUES(?1,'a.jpg',10,1,0)",
            params![folder_id],
        )
        .unwrap();
        drop(conn);

        AlbumScanCheckpoint::mark(id, &root_path, 1234).unwrap();
        assert_eq!(AlbumScanCheckpoint::load(id).unwrap().get(&root_path), Some(&1234));
        assert_eq!(
            AlbumScanCheckpoint::touch_folder_files(id, &root_path, 5678).unwrap(),
            1
        );
        let conn = open_conn().unwrap();
        assert_eq!(
            conn.query_row("SELECT last_scan_time FROM afiles WHERE folder_id=?1", [folder_id], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
            5678
        );
        drop(conn);

        AlbumScanCheckpoint::clear(id).unwrap();
        assert!(AlbumScanCheckpoint::load(id).unwrap().is_empty());
    }

    #[test]
    fn thumb_backfill_roundtrips_batches_per_library() {
        let _fixture = Catalog::new();
        let row = |library_id: &str, file_id: i64| ThumbBackfillRow {
            library_id: library_id.to_string(),
            file_id,
            album_id: 1,
            kind: 0,
            thumbnail_size: 512,
            raw_mode: 0,
            prefer_pair: false,
            auto_bright: false,
            orientation: 1,
            invalidate: false,
        };
        ThumbBackfill::insert_batch(&[
            row("default", 11),
            row("default", 12),
            row("other", 13),
        ])
        .unwrap();
        assert_eq!(ThumbBackfill::take_batch("default", 1).unwrap().len(), 1);
        let remaining = ThumbBackfill::take_batch("default", 10).unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(ThumbBackfill::take_batch("default", 10).unwrap().is_empty());
        assert_eq!(ThumbBackfill::take_batch("other", 10).unwrap().len(), 1);
    }

    #[test]
    fn failed_counts_are_an_attempted_scan_for_every_previous_state() {
        let fixture = Catalog::new();
        let (album, folder) = fixture.album("failures", false);
        let id = folder.id.unwrap();
        assert_eq!(FolderScanState::directory_scan_failed(id).unwrap(), None);
        for version in [-1, 0, 2] {
            let conn = open_conn().unwrap();
            conn.execute("INSERT INTO folder_scan_state(folder_id,scanner,version,updated_at) VALUES(?1,?2,?3,0) ON CONFLICT(folder_id,scanner) DO UPDATE SET version=excluded.version", params![id, FolderScanState::DIRECTORY_CONTENTS, version]).unwrap();
            let counts = FolderScanCounts { failed_count: 1, failed_size: 99, ..Default::default() };
            FolderScanState::save_counts([(id, &counts)]).unwrap();
            assert!(!FolderScanState::needs_version(id, FolderScanState::DIRECTORY_CONTENTS, 2).unwrap());
            assert_eq!(FolderScanState::directory_scan_failed(id).unwrap(), Some(true));
            assert!(!FolderScanState::unvisited_deferred_folders().unwrap().contains(&id));
            assert_eq!(FolderScanState::album_counts(album.id.unwrap()).unwrap(), counts);
            assert_eq!(serde_json::to_value(&counts).unwrap(), serde_json::json!({"skippedCount":0,"skippedSize":0,"failedCount":1,"failedSize":99}));
            let updated: i64 = conn.query_row("SELECT updated_at FROM folder_scan_state WHERE folder_id=?1 AND scanner=?2", params![id, FolderScanState::DIRECTORY_CONTENTS], |row| row.get(0)).unwrap();
            FolderScanState::save_counts([(id, &counts)]).unwrap();
            assert_eq!(conn.query_row("SELECT updated_at FROM folder_scan_state WHERE folder_id=?1 AND scanner=?2", params![id, FolderScanState::DIRECTORY_CONTENTS], |row| row.get::<_,i64>(0)).unwrap(), updated);
        }
    }
}

/// Result of [`AFile::prune_missing_files`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct PruneReport {
    pub album_id: i64,
    pub catalog_rows: usize,
    pub disk_files: usize,
    pub missing: usize,
    pub deleted: usize,
    pub dry_run: bool,
    pub error: Option<String>,
}

/// Result of [AFile::migrate_thumbs_to_store].
#[derive(Debug, Clone, serde::Serialize)]
pub struct MigrateThumbsReport {
    pub moved: usize,
    pub failed: usize,
    pub bytes_moved: u64,
}

/// Result of [`AFile::purge_thumbnail_cache`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct PurgeThumbsReport {
    pub cleared_rows: usize,
    pub freed_bytes: u64,
}

#[cfg(test)]
mod search_param_tests {
    use super::*;

    /// Audit item M2: user-supplied search text must travel as a bound
    /// parameter, never as part of the SQL text.
    #[test]
    fn search_text_is_bound_not_interpolated() {
        let params: QueryParams = serde_json::from_value(serde_json::json!({
            "searchFileName": "x'; DROP TABLE afiles;--",
            "searchFileType": 0,
            "sortType": 0,
            "sortOrder": 0,
            "searchAllSubfolders": "1",
            "searchFolder": "",
            "startDate": 0,
            "endDate": 0,
            "calendarSort": 0,
            "make": "",
            "model": "",
            "lensMake": "",
            "lensModel": "",
            "locationAdmin1": "",
            "locationName": "",
            "isFavorite": false,
            "rating": 0,
            "cullingFlag": 0,
            "tagId": 0
        }))
        .expect("QueryParams from json");
        let (_joins, conditions, bound) = AFile::build_search_query_parts(&params);
        assert!(
            !conditions.contains("DROP TABLE"),
            "search text leaked into SQL: {conditions}"
        );
        assert!(
            conditions.contains("LIKE ?") || conditions.contains("MATCH ?"),
            "expected a bound placeholder, got: {conditions}"
        );
        // Every search predicate contributes one placeholder, so the bound value
        // list must not be empty either.
        assert!(
            !bound.is_empty(),
            "search text must be passed as a bound value"
        );
    }
}

#[cfg(test)]
mod update_column_sql_tests {
    use super::update_column_statement;

    #[test]
    fn accepts_the_identifier_literals_the_callers_use() {
        for (table, column) in [
            ("afiles", "is_favorite"),
            ("afiles", "motion_photo_offset"),
            ("afiles", "metadata_pending"),
            ("albums", "cover_file_id"),
            ("afolders", "is_excluded_from_search"),
        ] {
            assert_eq!(
                update_column_statement(table, column).unwrap(),
                format!("UPDATE {table} SET {column} = ?1 WHERE id = ?2")
            );
        }
    }

    #[test]
    fn rejects_anything_that_is_not_a_bare_identifier() {
        for column in [
            "",
            "is_favorite = 1, embeds = NULL",
            "is_favorite; DROP TABLE afiles",
            "Is_Favorite",
            "1st",
            "is favorite",
            "is_favorite\" --",
            "is_favorite)",
        ] {
            assert!(
                update_column_statement("afiles", column).is_err(),
                "accepted {column:?}"
            );
        }
        assert!(update_column_statement("afiles; --", "is_favorite").is_err());
    }
}

#[cfg(test)]
mod metadata_pending_warning_tests {
    use super::take_metadata_pending_warning_slot_with_limit;

    #[test]
    fn one_warning_per_file_and_a_hard_cap_on_distinct_files() {
        let first = i64::MAX - 1;
        let second = i64::MAX - 2;
        let third = i64::MAX - 3;

        assert!(take_metadata_pending_warning_slot_with_limit(first, 2));
        assert!(
            !take_metadata_pending_warning_slot_with_limit(first, 2),
            "the same file must not warn twice"
        );
        assert!(take_metadata_pending_warning_slot_with_limit(second, 2));
        assert!(
            !take_metadata_pending_warning_slot_with_limit(third, 2),
            "a full slot table must stop the flood instead of growing"
        );
    }
}

#[cfg(test)]
mod thumb_store_integration_tests {
    use super::scan_test_support::Catalog;
    use super::*;

    fn catalog_photo(name: &str) -> (Catalog, AFile, i64, PathBuf) {
        let fixture = Catalog::new();
        let (_album, root) = fixture.album("thumbs", true);
        let dir = fixture.0.join("thumbs");
        let path = dir.join(name);
        image::RgbImage::new(32, 24).save(&path).unwrap();
        let file = AFile::new(root.id.unwrap(), path.to_str().unwrap(), 1).unwrap();
        file.insert().unwrap();
        let id = AFile::fetch(root.id.unwrap(), path.to_str().unwrap())
            .unwrap()
            .unwrap()
            .id
            .unwrap();
        let file = AFile::get_file_info(id).unwrap().unwrap();
        (fixture, file, id, path)
    }

    #[test]
    fn shard_backed_thumbnail_is_not_reported_missing_and_batch_delete_cleans_it() {
        let (_fixture, file, id, path) = catalog_photo("photo.jpg");
        let library_id = AThumb::get_current_library_id();
        let options = RawDisplayOptions::default();
        let thumb = AThumb::new_for_library(
            id,
            path.to_str().unwrap(),
            1,
            1,
            64,
            options,
            &library_id,
            None,
            None,
            false,
        )
        .unwrap()
        .unwrap();
        let key = thumb.thumb_key.clone().unwrap();
        thumb.insert().unwrap();
        {
            let conn = open_conn().unwrap();
            let inline: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT thumb_data FROM athumbs WHERE file_id=?1",
                    params![id],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(inline.is_none(), "pixels must live in the shard, not the catalog");
        }
        let file = AFile::get_file_info(file.id.unwrap()).unwrap().unwrap();
        assert!(
            !AThumb::needs_refresh(&file, 64, options).unwrap(),
            "a shard-backed thumbnail must not be treated as missing by scan/refresh"
        );
        assert_eq!(
            crate::t_thumb_store::get(&library_id, &key, 64).as_deref(),
            thumb.thumb_data.as_deref()
        );
        AFile::batch_delete(&[id]).unwrap();
        assert!(
            !crate::t_thumb_store::contains(&library_id, &key, 64),
            "batch_delete must remove the shard row too"
        );
    }

    #[test]
    fn delete_unseen_in_album_removes_shard_rows() {
        let (_fixture, _file, id, path) = catalog_photo("unseen.jpg");
        let album_id: i64 = {
            let conn = open_conn().unwrap();
            conn.query_row(
                "SELECT album_id FROM afolders WHERE id = (SELECT folder_id FROM afiles WHERE id = ?1)",
                params![id],
                |row| row.get(0),
            )
            .unwrap()
        };
        let library_id = AThumb::get_current_library_id();
        let thumb = AThumb::new_for_library(
            id,
            path.to_str().unwrap(),
            1,
            1,
            64,
            RawDisplayOptions::default(),
            &library_id,
            None,
            None,
            false,
        )
        .unwrap()
        .unwrap();
        let key = thumb.thumb_key.clone().unwrap();
        thumb.insert().unwrap();
        assert!(crate::t_thumb_store::contains(&library_id, &key, 64));
        let deleted = AFile::delete_unseen_in_album(album_id, i64::MAX / 2).unwrap();
        assert_eq!(deleted, 1);
        assert!(
            !crate::t_thumb_store::contains(&library_id, &key, 64),
            "delete_unseen_in_album must remove the shard row"
        );
    }

    #[test]
    fn inline_blob_migration_moves_pixels_to_shard() {
        let (_fixture, _file, id, path) = catalog_photo("migrate.jpg");
        let library_id = AThumb::get_current_library_id();
        let data = b"inline-thumbnail-payload".to_vec();
        let key = format!("migrate-inline-{}", uuid::Uuid::new_v4());
        let mtime = AThumb::get_source_mtime(path.to_str().unwrap());
        {
            let conn = open_conn().unwrap();
            conn.execute(
                "INSERT OR REPLACE INTO athumbs
                 (file_id, error_code, thumb_data, thumb_key, thumb_mtime, thumb_size, updated_at)
                 VALUES (?1, 0, ?2, ?3, ?4, 64, 1)",
                params![id, &data, &key, mtime],
            )
            .unwrap();
        }
        let report = AFile::migrate_thumbs_to_store().unwrap();
        assert_eq!(report.moved, 1);
        assert_eq!(report.failed, 0);
        {
            let conn = open_conn().unwrap();
            let inline: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT thumb_data FROM athumbs WHERE file_id=?1",
                    params![id],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(inline.is_none(), "migration must clear the inline BLOB");
        }
        assert!(crate::t_thumb_store::contains(&library_id, &key, 64));
        assert_eq!(
            crate::t_thumb_store::get(&library_id, &key, 64).as_deref(),
            Some(&data[..])
        );
        crate::t_thumb_store::remove(&library_id, &key, 64);
    }

    #[test]
    fn catalog_freelist_bytes_detects_and_vacuum_reclaims_space() {
        let _fixture = Catalog::new();
        {
            let conn = open_conn().unwrap();
            conn.execute_batch("CREATE TABLE vacuum_probe(payload BLOB);").unwrap();
            let payload = vec![7u8; 512 * 1024];
            conn.execute("INSERT INTO vacuum_probe(payload) VALUES (?1)", params![payload])
                .unwrap();
            conn.execute("DELETE FROM vacuum_probe", []).unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }
        let db_path = _fixture.0.join("catalog.db");
        let size_before = fs::metadata(&db_path).unwrap().len();
        let free_before = AFile::catalog_freelist_bytes().unwrap();
        assert!(free_before > 0, "deleted payload must leave free pages");
        AFile::vacuum_catalog().unwrap();
        assert_eq!(AFile::catalog_freelist_bytes().unwrap(), 0);
        let size_after = fs::metadata(&db_path).unwrap().len();
        assert!(
            size_after < size_before,
            "VACUUM must shrink the main catalog file in WAL mode: {size_before} -> {size_after}"
        );
    }
}
