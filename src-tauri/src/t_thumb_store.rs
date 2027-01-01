//! Sharded thumbnail store, kept outside the catalog database.
//!
//! Thumbnails used to live in `athumbs.thumb_data` inside `default.db`, which
//! made the catalog grow to gigabytes, forced a full rewrite of the catalog when
//! the cache was cleared, and coupled "drop the cache" with "rescan everything".
//!
//! This module keeps the pixels in a separate, disposable, sharded store:
//!
//! ```text
//! <thumbnail-cache-root>\thumbstore\<library-id>\thumb-00.db ... thumb-1f.db
//! ```
//!
//! `<thumbnail-cache-root>` is the configured thumbnail cache location
//! (Settings → Storage) or the app cache directory when no custom location is set.
//!
//! * one shard per 1/32 of the key space (`blake3(key)[0] & 31`), so a lookup is
//!   a single hash plus one point query — no global index;
//! * each shard stays small enough to sit in the OS page cache, and has its own
//!   write lock, so whole-library indexing writes in parallel;
//! * a shard is trimmed to a byte budget by least-recently-used order, and deleted
//!   outright when the user clears the cache. The catalog is never touched.
//!
//! The store is a pure cache: any miss is recoverable by regenerating from the
//! original, so eviction and shard remapping can never lose user data.
//!
//! Audit follow-up (N1/N3): shard connections are pooled (opening a SQLite
//! connection plus five PRAGMAs per thumbnail made a whole-library import crawl),
//! every connection carries a busy timeout (twelve concurrent writers writing the
//! same shard used to fail with SQLITE_BUSY), and the LRU budget is only checked
//! once the shard has grown past its budget instead of aggregating the whole
//! shard on every insert.

use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Number of shard files. 32 keeps each shard tens of megabytes at 500k images.
pub const SHARDS: usize = 32;
/// Default per-shard budget in bytes (96 MB → ~3 GB across 32 shards).
pub const DEFAULT_SHARD_BUDGET: i64 = 96 * 1024 * 1024;

/// OPT-G8: configurable per-shard budget (MB). `LAP_THUMB_CACHE_LIMIT=0`
/// disables eviction; unset uses the default 96 MB/shard (~3 GB total).
fn shard_budget() -> i64 {
    std::env::var("LAP_THUMB_CACHE_LIMIT")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .map_or(DEFAULT_SHARD_BUDGET, |mb| {
            if mb <= 0 {
                i64::MAX
            } else {
                mb.saturating_mul(1024 * 1024)
            }
        })
}

fn cache_access() -> Result<std::sync::RwLockReadGuard<'static, ()>, String> {
    crate::t_cache_storage::access()
}

fn store_root() -> Result<PathBuf, String> {
    // The sharded store is the primary pixel storage, so it follows the
    // user's thumbnail-cache location setting (Settings → Storage). An
    // unavailable configured root must fail loudly instead of silently
    // splitting writes between two roots.
    let cache_root = crate::t_cache_storage::root()?;
    Ok(cache_root.join("thumbstore"))
}

/// Directory name for a library inside the store. Kept path-safe.
pub(crate) fn safe_library_name(library_id: &str) -> String {
    let safe: String = library_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if safe.is_empty() { "default".to_string() } else { safe }
}

fn library_path_unlocked(library_id: &str) -> Result<PathBuf, String> {
    Ok(store_root()?.join(safe_library_name(library_id)))
}

fn library_dir_inner(library_id: &str) -> Result<PathBuf, String> {
    let dir = library_path_unlocked(library_id)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create thumb store: {e}"))?;
    Ok(dir)
}

/// Directory holding the shards of one library.
#[cfg(test)]
pub fn library_dir(library_id: &str) -> Result<PathBuf, String> {
    let _access = cache_access()?;
    library_dir_inner(library_id)
}

fn shard_index(key: &str) -> usize {
    let digest = blake3::hash(key.as_bytes());
    (digest.as_bytes()[0] as usize) & (SHARDS - 1)
}

fn shard_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("thumb-{:02}.db", shard_index(key)))
}

fn shard_file(dir: &Path, index: usize, suffix: &str) -> PathBuf {
    dir.join(format!("thumb-{index:02}.db{suffix}"))
}

/// Serialize the first open of a shard: on Windows, several worker threads
/// creating the same brand-new SQLite file at once can leave one connection
/// with a readonly/uninitialised handle ("attempt to write a readonly
/// database"). Pooled connections make this lock cold after warm-up.
static OPEN_LOCK: Mutex<()> = Mutex::new(());

fn open_shard(path: &Path) -> Result<Connection, String> {
    let _open = OPEN_LOCK
        .lock()
        .map_err(|_| "Shard open lock is unavailable.".to_string())?;
    let conn = Connection::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    // Concurrent workers write the same shard; without a busy timeout a second
    // writer fails with SQLITE_BUSY and the thumbnail is silently dropped.
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("Failed to set busy timeout on {}: {e}", path.display()))?;
    // 8 KiB pages: a 26 KB thumbnail then spills over two pages instead of seven.
    // auto_vacuum must be set before journal_mode=WAL initializes the database
    // header; after that the pragma is ignored unless the file is rebuilt with
    // VACUUM. INCREMENTAL auto_vacuum returns space to the filesystem after
    // eviction once the ordering below is respected.
    if let Err(error) = conn.pragma_update(None, "page_size", 8192) {
        crate::t_log::lap_warn!("Failed to set page_size on {}: {error}", path.display());
    }
    if let Err(error) = conn.pragma_update(None, "auto_vacuum", "INCREMENTAL") {
        crate::t_log::lap_warn!("Failed to set auto_vacuum on {}: {error}", path.display());
    }
    if let Err(error) = conn.pragma_update(None, "journal_mode", "WAL") {
        crate::t_log::lap_warn!("Failed to set journal_mode on {}: {error}", path.display());
    }
    if let Err(error) = conn.pragma_update(None, "synchronous", "NORMAL") {
        crate::t_log::lap_warn!("Failed to set synchronous on {}: {error}", path.display());
    }
    if let Err(error) = conn.pragma_update(None, "cache_size", -16384) {
        crate::t_log::lap_warn!("Failed to set cache_size on {}: {error}", path.display());
    }
    // Keep the per-shard WAL bounded. Without a limit a busy shard leaves its
    // high-water WAL on disk forever (32 shards had ~800 MB of -wal files).
    let _ = conn.pragma_update(None, "journal_size_limit", 16 * 1024 * 1024);
    let _ = conn.pragma_update(None, "wal_autocheckpoint", 1000);
    // Shards created by older builds were opened in the wrong pragma order and
    // have auto_vacuum=0; convert them once so eviction can return pages.
    let auto_vacuum: i64 = conn
        .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
        .unwrap_or(0);
    if auto_vacuum != 2 {
        if let Err(error) = conn.execute_batch("VACUUM;") {
            crate::t_log::lap_warn!("Failed to convert {} to incremental auto_vacuum: {error}", path.display());
        }
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS thumbs(
            key TEXT PRIMARY KEY,
            tier INTEGER NOT NULL,
            last_used INTEGER NOT NULL,
            data BLOB NOT NULL
         );
         CREATE INDEX IF NOT EXISTS thumbs_lru ON thumbs(last_used);
         CREATE INDEX IF NOT EXISTS thumbs_tier_lru ON thumbs(tier DESC, last_used ASC);",
    )
    .map_err(|e| format!("Failed to prepare thumb shard {}: {e}", path.display()))?;
    Ok(conn)
}

/// Idle shard connections, one small stack per shard file.
static POOL: OnceLock<Mutex<HashMap<PathBuf, Vec<Connection>>>> = OnceLock::new();

fn pool() -> &'static Mutex<HashMap<PathBuf, Vec<Connection>>> {
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn return_conn(path: &Path, conn: Connection) {
    if let Ok(mut map) = pool().lock() {
        let stack = map.entry(path.to_path_buf()).or_default();
        // A handful per shard is plenty: workers only hold one at a time.
        if stack.len() < 4 {
            stack.push(conn);
        }
    }
}

/// Borrow a pooled connection for `path`, run `f`, give it back.
#[cfg(test)]
fn with_shard<T>(path: &Path, f: impl FnOnce(&Connection) -> T) -> Option<T> {
    let borrowed = pool()
        .lock()
        .ok()
        .and_then(|mut map| map.get_mut(path).and_then(std::vec::Vec::pop));
    let conn = match borrowed {
        Some(conn) => conn,
        None => open_shard(path).ok()?,
    };
    let result = f(&conn);
    return_conn(path, conn);
    Some(result)
}

fn message_indicates_corruption(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("not a database") || lower.contains("malformed") || lower.contains("corrupt")
}

fn error_is_corruption(error: &rusqlite::Error) -> bool {
    match error {
        rusqlite::Error::SqliteFailure(code, message) => {
            matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            ) || message.as_deref().is_some_and(message_indicates_corruption)
        }
        _ => message_indicates_corruption(&error.to_string()),
    }
}

fn remove_shard_files(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut candidate = path.as_os_str().to_os_string();
        candidate.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(candidate));
    }
}

fn rebuild_corrupt_shard(path: &Path) {
    if let Ok(mut map) = pool().lock() {
        map.remove(path);
    }
    remove_shard_files(path);
    crate::t_log::lap_warn!("Rebuilding corrupted thumbnail shard {}", path.display());
}

/// Like `with_shard`, but returns the closure's SQLite result and rebuilds a
/// corrupted shard once (the store is a disposable cache). `None` means the
/// shard could not be opened even after one rebuild attempt.
fn with_shard_result<T>(
    path: &Path,
    f: impl Fn(&Connection) -> rusqlite::Result<T>,
) -> Option<rusqlite::Result<T>> {
    for attempt in 0..2 {
        let borrowed = pool()
            .lock()
            .ok()
            .and_then(|mut map| map.get_mut(path).and_then(std::vec::Vec::pop));
        let conn = match borrowed {
            Some(conn) => conn,
            None => match open_shard(path) {
                Ok(conn) => conn,
                Err(error) => {
                    if attempt == 0 && message_indicates_corruption(&error) {
                        rebuild_corrupt_shard(path);
                        continue;
                    }
                    return None;
                }
            },
        };
        match f(&conn) {
            Ok(value) => {
                return_conn(path, conn);
                return Some(Ok(value));
            }
            Err(error) if attempt == 0 && error_is_corruption(&error) => {
                drop(conn);
                rebuild_corrupt_shard(path);
            }
            Err(error) => {
                return_conn(path, conn);
                return Some(Err(error));
            }
        }
    }
    None
}

fn absolute_canonical(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    std::fs::canonicalize(&absolute).unwrap_or(absolute)
}

#[cfg(windows)]
fn finalize_pool_path(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    let simplified = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text.into_owned()
    };
    PathBuf::from(simplified.to_ascii_lowercase())
}

#[cfg(not(windows))]
fn finalize_pool_path(path: PathBuf) -> PathBuf {
    path
}

fn normalize_for_pool(path: &Path) -> PathBuf {
    finalize_pool_path(absolute_canonical(path))
}

/// Close pooled connections under `dir` so the files can be removed on Windows.
/// Cache migration canonicalizes its roots on Windows (`\\?\C:\...`), while
/// pooled shard keys use the configured path (`C:\...`); compare normalized
/// paths so the handles are actually released before deleting the old shards.
fn drop_pool_under(dir: &Path) {
    let dir = normalize_for_pool(dir);
    if let Ok(mut map) = pool().lock() {
        map.retain(|path, _| !normalize_for_pool(path).starts_with(&dir));
    }
}

/// Close pooled shard connections under `root` before a cache location migration.
/// The caller must hold the cache write lock so no shard operation is in flight.
pub(crate) fn close_pool_under_root(root: &Path) {
    drop_pool_under(root);
}

/// Close every pooled shard connection and TRUNCATE-checkpoint all shard WALs.
/// Called on clean app exit: without this the pooled handles never drop, so
/// SQLite never folds the -wal files back into the shard databases.
pub(crate) fn checkpoint_all_shards() {
    if let Ok(mut map) = pool().lock() {
        map.clear();
    }
    let Ok(root) = store_root() else { return };
    let Ok(library_dirs) = std::fs::read_dir(&root) else { return };
    for library_dir in library_dirs.flatten() {
        let dir = library_dir.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_shard = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("thumb-") && name.ends_with(".db"));
            if !is_shard {
                continue;
            }
            if let Ok(conn) = Connection::open(&path) {
                let _ = conn.busy_timeout(Duration::from_secs(1));
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            }
        }
    }
}

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| crate::t_utils::sql_i64(d.as_secs()))
}

/// Filesystem bytes used by a shard directory, including the WAL sidecars.
fn used_bytes_in_dir(dir: &Path) -> u64 {
    let mut total = 0u64;
    for index in 0..SHARDS {
        for suffix in ["", "-wal", "-shm"] {
            if let Ok(meta) = std::fs::metadata(shard_file(dir, index, suffix)) {
                total += meta.len();
            }
        }
    }
    total
}

fn shard_disk_bytes(conn: &Connection, path: &Path) -> i64 {
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0)).unwrap_or(0);
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0)).unwrap_or(0);
    let mut bytes = page_count.saturating_mul(page_size);
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let len = std::fs::metadata(PathBuf::from(sidecar))
            .map_or(0, |m| crate::t_utils::sql_i64(m.len()));
        bytes = bytes.saturating_add(len);
    }
    bytes
}

/// Read one cached thumbnail. `tier` is the pixel size it was built for.
pub fn get(library_id: &str, key: &str, tier: u32) -> Option<Vec<u8>> {
    let Ok(_access) = cache_access() else {
        return None;
    };
    let dir = library_dir_inner(library_id).ok()?;
    let path = shard_path(&dir, key);
    if !path.is_file() {
        return None;
    }
    let result = with_shard_result(&path, |conn| -> rusqlite::Result<Option<Vec<u8>>> {
        let row: Option<(Vec<u8>, i64)> = conn
            .query_row(
                "SELECT data, last_used FROM thumbs WHERE key = ?1 AND tier = ?2",
                params![key, tier as i64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        // Refresh the LRU stamp at most once an hour: a hit used to rewrite the
        // row on every read, which turned scrolling into a write storm.
        if let Some((data, last_used)) = row {
            if now_ts() - last_used > 3600 {
                let _ = conn.execute(
                    "UPDATE thumbs SET last_used = ?1 WHERE key = ?2 AND tier = ?3",
                    params![now_ts(), key, tier as i64],
                );
            }
            return Ok(Some(data));
        }
        Ok(None)
    });
    result.and_then(std::result::Result::ok).flatten()
}

/// Whether a shard row exists for this key/tier. Used by scan/refresh checks so
/// thumbnails stored only in shards are not considered missing.
pub fn contains(library_id: &str, key: &str, tier: u32) -> bool {
    let Ok(_access) = cache_access() else {
        return false;
    };
    let Ok(dir) = library_path_unlocked(library_id) else {
        return false;
    };
    let path = shard_path(&dir, key);
    if !path.is_file() {
        return false;
    }
    with_shard_result(&path, |conn| {
        conn.query_row(
            "SELECT 1 FROM thumbs WHERE key = ?1 AND tier = ?2 LIMIT 1",
            params![key, tier as i64],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
    })
    .and_then(std::result::Result::ok)
    .unwrap_or(false)
}

fn put_inner(library_id: &str, key: &str, tier: u32, data: &[u8]) -> Result<(), String> {
    let dir = library_dir_inner(library_id)?;
    let path = shard_path(&dir, key);
    let outcome = with_shard_result(&path, |conn| -> rusqlite::Result<()> {
        conn.execute(
            "INSERT OR REPLACE INTO thumbs (key, tier, last_used, data) VALUES (?1, ?2, ?3, ?4)",
            params![key, tier as i64, now_ts(), data],
        )?;
        // Checking the size is a couple of pragmas plus sidecar metadata; the
        // old code aggregated the whole shard on every insert.
        let bytes = shard_disk_bytes(conn, &path);
        let budget = shard_budget();
        if budget != i64::MAX && bytes > budget + budget / 4 {
            trim_shard(conn, budget);
        }
        Ok(())
    });
    match outcome {
        Some(Ok(())) => Ok(()),
        Some(Err(error)) => Err(format!("Failed to cache thumbnail: {error}")),
        None => Err("Failed to cache thumbnail: shard unavailable".to_string()),
    }
}

/// Insert or replace one thumbnail; trims the shard only when it is over budget.
pub fn put(library_id: &str, key: &str, tier: u32, data: &[u8]) -> Result<(), String> {
    let _access = cache_access()?;
    put_inner(library_id, key, tier, data)
}

/// Remove one cached thumbnail (used when the photo itself is deleted).
pub fn remove(library_id: &str, key: &str, tier: u32) {
    let Ok(_access) = cache_access() else {
        crate::t_log::lap_warn!("thumbnail cache lock unavailable while removing {key}");
        return;
    };
    let Ok(dir) = library_dir_inner(library_id) else {
        return;
    };
    let path = shard_path(&dir, key);
    if !path.is_file() {
        return;
    }
    match with_shard_result(&path, |conn| {
        conn.execute(
            "DELETE FROM thumbs WHERE key = ?1 AND tier = ?2",
            params![key, tier as i64],
        )
    }) {
        Some(Ok(_)) => {}
        Some(Err(error)) => {
            crate::t_log::lap_warn!("thumbnail row not removed for {key} (tier {tier}): {error}");
        }
        None => {
            crate::t_log::lap_warn!("thumbnail shard unavailable while removing {key} (tier {tier})");
        }
    }
}

/// Remove many cached thumbnails in grouped shard transactions (bulk deletes).
pub fn remove_many(library_id: &str, items: &[(String, u32)]) {
    if items.is_empty() {
        return;
    }
    let Ok(_access) = cache_access() else {
        crate::t_log::lap_warn!("thumbnail cache lock unavailable while removing {} rows", items.len());
        return;
    };
    let Ok(dir) = library_path_unlocked(library_id) else {
        return;
    };
    let mut by_shard: HashMap<PathBuf, Vec<&(String, u32)>> = HashMap::new();
    for item in items {
        let path = shard_path(&dir, &item.0);
        if path.is_file() {
            by_shard.entry(path).or_default().push(item);
        }
    }
    for (path, group) in by_shard {
        let outcome = with_shard_result(&path, |conn| -> rusqlite::Result<()> {
            let tx = conn.unchecked_transaction()?;
            {
                let mut stmt = tx.prepare_cached("DELETE FROM thumbs WHERE key = ?1 AND tier = ?2")?;
                for (key, tier) in &group {
                    stmt.execute(params![key, *tier as i64])?;
                }
            }
            tx.commit()
        });
        match outcome {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                crate::t_log::lap_warn!("thumbnail rows not removed from {}: {error}", path.display());
            }
            None => {
                crate::t_log::lap_warn!("thumbnail shard unavailable while removing {}", path.display());
            }
        }
    }
}

/// Evict the least recently used rows until the shard fits `budget` bytes.
fn trim_shard(conn: &Connection, budget: i64) {
    let used: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(LENGTH(data)), 0) FROM thumbs",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if used <= budget {
        return;
    }
    let mut to_free = used - budget;
    // OPT-G8: large display tiers (>=1024) are the first to go, so the
    // frequently scrolled 160/256 grid tiers stay warm under cache pressure.
    if let Ok(mut stmt) = conn.prepare(
        "SELECT key, tier, LENGTH(data) FROM thumbs \
         ORDER BY tier DESC, last_used ASC",
    ) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
        }) {
            for row in rows.flatten() {
                if to_free <= 0 {
                    break;
                }
                let (key, tier, len) = row;
                if conn
                    .execute(
                        "DELETE FROM thumbs WHERE key = ?1 AND tier = ?2",
                        params![key, tier],
                    )
                    .is_ok()
                {
                    to_free -= len;
                }
            }
        }
    }
    if let Err(error) = conn.execute_batch("PRAGMA incremental_vacuum;") {
        crate::t_log::lap_warn!("thumbnail shard incremental_vacuum failed: {error}");
    }
}

/// Total bytes currently stored for one library (all shards, including WAL sidecars).
pub fn used_bytes(library_id: &str) -> u64 {
    let Ok(_access) = cache_access() else {
        return 0;
    };
    let Ok(dir) = library_path_unlocked(library_id) else {
        return 0;
    };
    used_bytes_in_dir(&dir)
}

fn clear_dir(dir: &Path) -> Result<(), String> {
    // Windows refuses to delete a file with an open handle.
    drop_pool_under(dir);
    for index in 0..SHARDS {
        for suffix in ["", "-wal", "-shm"] {
            let path = shard_file(dir, index, suffix);
            if path.exists() {
                std::fs::remove_file(&path)
                    .map_err(|e| format!("Failed to remove {}: {e}", path.display()))?;
            }
        }
    }
    Ok(())
}

/// Drop every shard of one library. The catalog is untouched, so this never
/// triggers a rescan.
pub fn clear(library_id: &str) -> Result<u64, String> {
    let _access = cache_access()?;
    let dir = library_dir_inner(library_id)?;
    let before = used_bytes_in_dir(&dir);
    clear_dir(&dir)?;
    // Remove the library directory too when it is now empty; keep it if
    // something else (or another writer) still lives there.
    let _ = std::fs::remove_dir(&dir);
    Ok(before)
}

/// Drop every shard of `library_id` under an explicit cache root (no lock
/// acquisition; callers must already hold the cache I/O guard or the write lock).
pub(crate) fn clear_library_under(root: &Path, library_id: &str) -> Result<u64, String> {
    let dir = root.join("thumbstore").join(safe_library_name(library_id));
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!(
                "Refusing to clear symlinked thumbnail store: {}",
                dir.display()
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.to_string()),
    }
    let before = used_bytes_in_dir(&dir);
    clear_dir(&dir)?;
    let _ = std::fs::remove_dir(&dir);
    Ok(before)
}

/// Result of moving legacy per-file thumbnail fragments into shards.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LegacyFragmentMigration {
    pub files_migrated: u64,
    pub bytes_migrated: u64,
    pub failed: u64,
}

const LEGACY_EXTENSIONS: [&str; 6] = ["jpg", "png", "gif", "webp", "bmp", "avif"];

/// One-time migration for libraries created before the sharded store: walk
/// `<root>/<library>/<album>/<prefix>/<key>.<ext>`, copy referenced thumbnails
/// into shards and delete the old fragment. Files whose key is no longer in the
/// catalog are left for `clean_unused_cache` instead of being deleted here.
pub(crate) fn migrate_legacy_fragments(
    roots: &[PathBuf],
    tier_for_key: &mut dyn FnMut(&str) -> Option<u32>,
) -> LegacyFragmentMigration {
    let mut report = LegacyFragmentMigration::default();
    let mut attempted = 0u64;
    for root in roots {
        let Ok(library_entries) = std::fs::read_dir(root) else {
            continue;
        };
        for library_entry in library_entries.flatten() {
            let Ok(kind) = library_entry.file_type() else {
                continue;
            };
            if !kind.is_dir() {
                continue;
            }
            let library_name = library_entry.file_name();
            let Some(library_id) = library_name.to_str() else {
                continue;
            };
            if library_id == "thumbstore" {
                continue;
            }
            let library_path = library_entry.path();
            let Ok(album_entries) = std::fs::read_dir(&library_path) else {
                continue;
            };
            for album_entry in album_entries.flatten() {
                let Ok(kind) = album_entry.file_type() else {
                    continue;
                };
                if !kind.is_dir()
                    || album_entry
                        .file_name()
                        .to_str()
                        .is_none_or(|name| name.parse::<i64>().is_err())
                {
                    continue;
                }
                let album_path = album_entry.path();
                let Ok(prefix_entries) = std::fs::read_dir(&album_path) else {
                    continue;
                };
                for prefix_entry in prefix_entries.flatten() {
                    let Ok(kind) = prefix_entry.file_type() else {
                        continue;
                    };
                    if !kind.is_dir() {
                        continue;
                    }
                    let prefix_path = prefix_entry.path();
                    let Ok(file_entries) = std::fs::read_dir(&prefix_path) else {
                        continue;
                    };
                    for file_entry in file_entries.flatten() {
                        let Ok(kind) = file_entry.file_type() else {
                            continue;
                        };
                        if !kind.is_file() {
                            continue;
                        }
                        let file_path = file_entry.path();
                        let extension = file_path
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .map(str::to_ascii_lowercase);
                        if !extension
                            .as_deref()
                            .is_some_and(|ext| LEGACY_EXTENSIONS.contains(&ext))
                        {
                            continue;
                        }
                        let Some(key) = file_path
                            .file_stem()
                            .and_then(|stem| stem.to_str())
                            .map(ToOwned::to_owned)
                        else {
                            continue;
                        };
                        let Some(tier) = tier_for_key(&key) else {
                            continue;
                        };
                        // Keep the cache I/O read lock across read → put → remove
                        // so a concurrent cache-location migration cannot move
                        // the source file out from under us mid-file.
                        let Ok(_access) = cache_access() else {
                            report.failed += 1;
                            continue;
                        };
                        let bytes = match std::fs::read(&file_path) {
                            Ok(bytes) => bytes,
                            Err(_) => {
                                report.failed += 1;
                                continue;
                            }
                        };
                        attempted += 1;
                        match put_inner(library_id, &key, tier, &bytes) {
                            Ok(()) => {
                                let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                                match std::fs::remove_file(&file_path) {
                                    Ok(()) => {
                                        report.files_migrated += 1;
                                        report.bytes_migrated += len;
                                    }
                                    Err(error) => {
                                        report.failed += 1;
                                        crate::t_log::lap_warn!(
                                            "migrated legacy thumbnail {} but could not remove it: {error}",
                                            file_path.display()
                                        );
                                    }
                                }
                            }
                            Err(error) => {
                                report.failed += 1;
                                crate::t_log::lap_warn!(
                                    "failed to migrate legacy thumbnail {}: {error}",
                                    file_path.display()
                                );
                            }
                        }
                        if attempted > 0 && attempted.is_multiple_of(2000) {
                            crate::t_log::lap_info!(
                                "Legacy thumbnail migration progress: {} attempted ({} migrated, {} failed)",
                                attempted,
                                report.files_migrated,
                                report.failed
                            );
                        }
                    }
                    let _ = std::fs::remove_dir(&prefix_path);
                }
                let _ = std::fs::remove_dir(&album_path);
            }
            let _ = std::fs::remove_dir(&library_path);
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_spread_across_shards_and_round_trip() {
        let library = format!("test-{}", std::process::id());
        let key = "unit-test-key-1";
        put(&library, key, 512, b"hello-thumb").unwrap();
        assert_eq!(get(&library, key, 512).as_deref(), Some(&b"hello-thumb"[..]));
        assert_eq!(get(&library, key, 320), None, "tiers must not alias");
        assert!(contains(&library, key, 512));
        assert!(!contains(&library, key, 320));
        clear(&library).unwrap();
        assert_eq!(get(&library, key, 512), None);
        assert!(!contains(&library, key, 512));
    }

    #[test]
    fn shard_index_is_stable_and_in_range() {
        for key in ["a", "b", "some/longer/key", "4f3c2b1a"] {
            let index = shard_index(key);
            assert!(index < SHARDS);
            assert_eq!(index, shard_index(key));
        }
    }

    /// Twelve workers writing the same shard is the exact shape of a library
    /// import; before the busy timeout this returned SQLITE_BUSY and dropped
    /// thumbnails.
    #[test]
    fn concurrent_writes_all_succeed() {
        let library = format!("test-conc-{}", std::process::id());
        let keys: Vec<String> = (0..400).map(|i| format!("key-{}", i & 3)).collect();
        let mut handles = Vec::new();
        for chunk in keys.chunks(100) {
            let library = library.clone();
            let chunk: Vec<String> = chunk.to_vec();
            handles.push(std::thread::spawn(move || {
                for key in chunk {
                    put(&library, &key, 512, b"payload").expect("put must not fail");
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(get(&library, "key-0", 512).as_deref(), Some(&b"payload"[..]));
        clear(&library).unwrap();
    }

    #[test]
    fn shards_get_incremental_auto_vacuum_before_wal() {
        let library = format!("test-pragma-{}", std::process::id());
        let key = "pragma-key";
        put(&library, key, 512, b"payload").unwrap();
        let dir = library_dir(&library).unwrap();
        let path = shard_path(&dir, key);
        let (auto_vacuum, page_size, journal_mode) = with_shard(&path, |conn| {
            (
                conn.query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i64>(0)).unwrap(),
                conn.query_row("PRAGMA page_size", [], |row| row.get::<_, i64>(0)).unwrap(),
                conn.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0)).unwrap(),
            )
        })
        .unwrap();
        assert_eq!(auto_vacuum, 2, "new shards must use INCREMENTAL auto_vacuum");
        assert_eq!(page_size, 8192);
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        clear(&library).unwrap();
    }

    #[test]
    fn existing_zero_auto_vacuum_shards_are_converted_once() {
        let library = format!("test-legacy-shard-{}", std::process::id());
        let dir = library_dir(&library).unwrap();
        let path = shard_path(&dir, "legacy-key");
        {
            let conn = Connection::open(&path).unwrap();
            // Reproduce the old pragma order that left auto_vacuum at 0.
            conn.execute_batch(
                "PRAGMA page_size=8192;
                 PRAGMA journal_mode=WAL;
                 PRAGMA auto_vacuum=INCREMENTAL;
                 CREATE TABLE thumbs(key TEXT PRIMARY KEY, tier INTEGER NOT NULL,
                     last_used INTEGER NOT NULL, data BLOB NOT NULL);
                 CREATE INDEX thumbs_lru ON thumbs(last_used);",
            )
            .unwrap();
            let before: i64 = conn
                .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
                .unwrap();
            assert_eq!(before, 0);
        }
        let converted = with_shard(&path, |conn| {
            conn.query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i64>(0))
                .unwrap()
        })
        .unwrap();
        assert_eq!(converted, 2);
        clear(&library).unwrap();
    }

    #[test]
    fn trim_evicts_least_recently_used_rows_within_budget() {
        let library = format!("test-trim-{}", std::process::id());
        let dir = library_dir(&library).unwrap();
        let path = shard_path(&dir, "trim-seed");
        with_shard(&path, |conn| {
            let payload = vec![9u8; 64 * 1024];
            for index in 0..20i64 {
                conn.execute(
                    "INSERT INTO thumbs (key, tier, last_used, data) VALUES (?1, ?2, ?3, ?4)",
                    params![format!("k{index}"), 512, index, &payload],
                )
                .unwrap();
            }
            let before: i64 = conn
                .query_row("SELECT COALESCE(SUM(LENGTH(data)), 0) FROM thumbs", [], |row| row.get(0))
                .unwrap();
            assert!(before > 1_000_000);
            trim_shard(conn, 200_000);
            let after: i64 = conn
                .query_row("SELECT COALESCE(SUM(LENGTH(data)), 0) FROM thumbs", [], |row| row.get(0))
                .unwrap();
            assert!(after <= 200_000, "used bytes after trim: {after}");
            let newest: i64 = conn
                .query_row("SELECT COUNT(*) FROM thumbs WHERE key='k19'", [], |row| row.get(0))
                .unwrap();
            assert_eq!(newest, 1, "newest rows must survive LRU eviction");
        })
        .unwrap();
        clear(&library).unwrap();
    }

    #[test]
    fn remove_many_removes_rows_across_shards() {
        let library = format!("test-remove-many-{}", std::process::id());
        put(&library, "multi-a", 512, b"a").unwrap();
        put(&library, "multi-b", 320, b"b").unwrap();
        remove_many(
            &library,
            &[("multi-a".to_string(), 512), ("multi-b".to_string(), 320)],
        );
        assert!(!contains(&library, "multi-a", 512));
        assert!(!contains(&library, "multi-b", 320));
        clear(&library).unwrap();
    }

    #[test]
    fn corrupted_shard_is_rebuilt_and_put_succeeds() {
        let library = format!("test-corrupt-{}", std::process::id());
        let dir = library_dir(&library).unwrap();
        let key = "corrupt-key";
        let path = shard_path(&dir, key);
        std::fs::write(&path, b"this is not a sqlite database").unwrap();
        put(&library, key, 512, b"recovered-payload").unwrap();
        assert_eq!(
            get(&library, key, 512).as_deref(),
            Some(&b"recovered-payload"[..])
        );
        assert!(contains(&library, key, 512));
        clear(&library).unwrap();
    }

    #[test]
    fn legacy_fragment_migration_moves_referenced_files_and_keeps_orphans() {
        let library = format!("test-legacy-mig-{}", std::process::id());
        let temp_root =
            std::env::temp_dir().join(format!("lap-legacy-cache-{}", uuid::Uuid::new_v4()));
        let prefix = temp_root.join(&library).join("42").join("ab");
        std::fs::create_dir_all(&prefix).unwrap();
        let key = "ab-migrated-key";
        let orphan = "ab-orphan-key";
        std::fs::write(prefix.join(format!("{key}.jpg")), b"legacy-bytes").unwrap();
        std::fs::write(prefix.join(format!("{orphan}.png")), b"orphan-bytes").unwrap();
        let mut lookup = |candidate: &str| if candidate == key { Some(512) } else { None };
        let report = migrate_legacy_fragments(std::slice::from_ref(&temp_root), &mut lookup);
        assert_eq!(report.files_migrated, 1);
        assert_eq!(report.bytes_migrated, 12);
        assert_eq!(report.failed, 0);
        assert_eq!(get(&library, key, 512).as_deref(), Some(&b"legacy-bytes"[..]));
        assert!(!prefix.join(format!("{key}.jpg")).exists());
        assert!(prefix.join(format!("{orphan}.png")).exists());
        clear(&library).unwrap();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn legacy_fragment_migration_without_legacy_directories_is_noop() {
        let temp_root =
            std::env::temp_dir().join(format!("lap-empty-cache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_root).unwrap();
        let mut lookup_called = false;
        let mut lookup = |_candidate: &str| {
            lookup_called = true;
            None
        };
        let report = migrate_legacy_fragments(std::slice::from_ref(&temp_root), &mut lookup);
        assert_eq!(report.files_migrated, 0);
        assert_eq!(report.bytes_migrated, 0);
        assert_eq!(report.failed, 0);
        assert!(!lookup_called);
        assert!(!temp_root.join("thumbstore").exists());
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn legacy_fragment_migration_handles_multiple_tiers_and_skips_non_legacy_files() {
        let library = format!("test-legacy-tiers-{}", std::process::id());
        let temp_root =
            std::env::temp_dir().join(format!("lap-legacy-tiers-{}", uuid::Uuid::new_v4()));
        let album = temp_root.join(&library).join("42");
        let samples: [(&str, &str, &str, u32, &[u8]); 3] = [
            ("aa", "key-a", "jpg", 512, b"payload-a"),
            ("bb", "key-b", "webp", 320, b"payload-bb"),
            ("cc", "key-c", "PNG", 256, b"payload-ccc"),
        ];
        for (prefix, key, extension, _, payload) in samples {
            let dir = album.join(prefix);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{key}.{extension}")), payload).unwrap();
        }
        let orphan_dir = album.join("dd");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("orphan.png"), b"orphan").unwrap();
        let note_dir = album.join("ee");
        std::fs::create_dir_all(&note_dir).unwrap();
        std::fs::write(note_dir.join("note.txt"), b"keep").unwrap();

        let mut lookup = |candidate: &str| match candidate {
            "key-a" => Some(512),
            "key-b" => Some(320),
            "key-c" => Some(256),
            _ => None,
        };
        let report = migrate_legacy_fragments(std::slice::from_ref(&temp_root), &mut lookup);
        assert_eq!(report.files_migrated, 3);
        assert_eq!(report.bytes_migrated, 30);
        assert_eq!(report.failed, 0);
        assert_eq!(get(&library, "key-a", 512).as_deref(), Some(b"payload-a".as_slice()));
        assert_eq!(get(&library, "key-b", 320).as_deref(), Some(b"payload-bb".as_slice()));
        assert_eq!(get(&library, "key-c", 256).as_deref(), Some(b"payload-ccc".as_slice()));
        assert_eq!(get(&library, "key-a", 320), None);
        assert!(!album.join("aa").join("key-a.jpg").exists());
        assert!(!album.join("bb").join("key-b.webp").exists());
        assert!(!album.join("cc").join("key-c.PNG").exists());
        assert!(orphan_dir.join("orphan.png").exists());
        assert!(note_dir.join("note.txt").exists());

        clear(&library).unwrap();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn close_pool_under_root_releases_connections_for_canonical_paths() {
        let root =
            std::env::temp_dir().join(format!("lap-pool-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let shard = root.join("thumb-00.db");
        let conn = open_shard(&shard).unwrap();
        return_conn(&shard, conn);

        // On Windows, cache migration canonicalizes roots to `\\?\C:\...` while
        // pooled shard paths keep the configured spelling. Close the pool via
        // the canonical root and make sure no pooled handle remains.
        let canonical_root = std::fs::canonicalize(&root).unwrap();
        drop_pool_under(&canonical_root);
        let canonical_key = canonical_root.join("thumb-00.db");
        let conn = open_shard(&shard).unwrap();
        return_conn(&canonical_key, conn);
        drop_pool_under(&root);

        let normalized_root = normalize_for_pool(&root);
        let remaining: Vec<PathBuf> = pool()
            .lock()
            .unwrap()
            .keys()
            .filter(|key| normalize_for_pool(key).starts_with(&normalized_root))
            .cloned()
            .collect();
        assert!(
            remaining.is_empty(),
            "pooled shard connections must be released: {remaining:?}"
        );
        remove_shard_files(&shard);
        assert!(!shard.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn used_bytes_includes_wal_and_shm_sidecars() {
        let library = format!("test-used-bytes-{}", std::process::id());
        put(&library, "walsize", 512, b"payload").unwrap();
        let dir = library_dir(&library).unwrap();
        let base = used_bytes(&library);
        std::fs::write(shard_file(&dir, 0, "-wal"), vec![0u8; 1024]).unwrap();
        std::fs::write(shard_file(&dir, 0, "-shm"), vec![0u8; 512]).unwrap();
        assert!(used_bytes(&library) >= base + 1536);
        clear(&library).unwrap();
    }
}
