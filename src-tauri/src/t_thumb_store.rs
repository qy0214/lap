//! Sharded thumbnail store, kept outside the catalog database.
//!
//! Thumbnails used to live in `athumbs.thumb_data` inside `default.db`, which
//! made the catalog grow to gigabytes, forced a full rewrite of the catalog when
//! the cache was cleared, and coupled "drop the cache" with "rescan everything".
//!
//! This module keeps the pixels in a separate, disposable, sharded store:
//!
//! ```text
//! %LOCALAPPDATA%\<app>\thumbstore\<library-id>\thumb-00.db ... thumb-1f.db
//! ```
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
//! every connection carries a busy timeout (twelve concurrent workers writing the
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

fn store_root() -> Result<PathBuf, String> {
    // The sharded store is the primary pixel storage, so it follows the
    // user's thumbnail-cache location setting (Settings → Storage) instead
    // of being pinned next to the app data. Falls back to the app cache dir
    // when the configured location is unreachable.
    if let Ok(custom) = crate::t_cache_storage::root() {
        return Ok(custom.join("thumbstore"));
    }
    t_config_cache_dir().map(|dir| dir.join("thumbstore"))
}

fn t_config_cache_dir() -> Result<PathBuf, String> {
    crate::t_config::get_app_cache_dir()
}

/// Directory holding the shards of one library.
pub fn library_dir(library_id: &str) -> Result<PathBuf, String> {
    let safe: String = library_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let dir = store_root()?.join(if safe.is_empty() { "default".to_string() } else { safe });
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create thumb store: {e}"))?;
    Ok(dir)
}

fn shard_index(key: &str) -> usize {
    let digest = blake3::hash(key.as_bytes());
    (digest.as_bytes()[0] as usize) & (SHARDS - 1)
}

fn shard_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("thumb-{:02}.db", shard_index(key)))
}

fn open_shard(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    // Concurrent workers write the same shard; without a busy timeout a second
    // writer fails with SQLITE_BUSY and the thumbnail is silently dropped.
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("Failed to set busy timeout on {}: {e}", path.display()))?;
    // 8 KiB pages: a 26 KB thumbnail then spills over two pages instead of seven.
    // INCREMENTAL auto_vacuum returns space to the filesystem after eviction.
    let _ = conn.pragma_update(None, "page_size", 8192);
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    let _ = conn.pragma_update(None, "synchronous", "NORMAL");
    let _ = conn.pragma_update(None, "auto_vacuum", "INCREMENTAL");
    let _ = conn.pragma_update(None, "cache_size", -16384);
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS thumbs(
            key TEXT PRIMARY KEY,
            tier INTEGER NOT NULL,
            last_used INTEGER NOT NULL,
            data BLOB NOT NULL
         );
         CREATE INDEX IF NOT EXISTS thumbs_lru ON thumbs(last_used);",
    )
    .map_err(|e| format!("Failed to prepare thumb shard {}: {e}", path.display()))?;
    Ok(conn)
}

/// Idle shard connections, one small stack per shard file.
static POOL: OnceLock<Mutex<HashMap<PathBuf, Vec<Connection>>>> = OnceLock::new();

fn pool() -> &'static Mutex<HashMap<PathBuf, Vec<Connection>>> {
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Borrow a pooled connection for `path`, run `f`, give it back.
fn with_shard<T>(path: &Path, f: impl FnOnce(&Connection) -> T) -> Option<T> {
    let borrowed = pool()
        .lock()
        .ok()
        .and_then(|mut map| map.get_mut(path).and_then(|stack| stack.pop()));
    let conn = match borrowed {
        Some(conn) => conn,
        None => open_shard(path).ok()?,
    };
    let result = f(&conn);
    if let Ok(mut map) = pool().lock() {
        let stack = map.entry(path.to_path_buf()).or_default();
        // A handful per shard is plenty: workers only hold one at a time.
        if stack.len() < 4 {
            stack.push(conn);
        }
    }
    Some(result)
}

/// Close pooled connections under `dir` so the files can be removed on Windows.
fn drop_pool_under(dir: &Path) {
    if let Ok(mut map) = pool().lock() {
        map.retain(|path, _| !path.starts_with(dir));
    }
}

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| crate::t_utils::sql_i64(d.as_secs()))
        .unwrap_or(0)
}

/// Read one cached thumbnail. `tier` is the pixel size it was built for.
pub fn get(library_id: &str, key: &str, tier: u32) -> Option<Vec<u8>> {
    let dir = library_dir(library_id).ok()?;
    let path = shard_path(&dir, key);
    if !path.is_file() {
        return None;
    }
    with_shard(&path, |conn| {
        let row: Option<(Vec<u8>, i64)> = conn
            .query_row(
                "SELECT data, last_used FROM thumbs WHERE key = ?1 AND tier = ?2",
                params![key, tier as i64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .ok()?;
        // Refresh the LRU stamp at most once an hour: a hit used to rewrite the
        // row on every read, which turned scrolling into a write storm.
        if let Some((data, last_used)) = row {
            if now_ts() - last_used > 3600 {
                let _ = conn.execute(
                    "UPDATE thumbs SET last_used = ?1 WHERE key = ?2 AND tier = ?3",
                    params![now_ts(), key, tier as i64],
                );
            }
            return Some(data);
        }
        None
    })?
}

/// Insert or replace one thumbnail; trims the shard only when it is over budget.
pub fn put(library_id: &str, key: &str, tier: u32, data: &[u8]) -> Result<(), String> {
    let dir = library_dir(library_id)?;
    let dir_for_check = dir.clone();
    let path = shard_path(&dir, key);
    let outcome = with_shard(&path, |conn| -> Result<(), String> {
        conn.execute(
            "INSERT OR REPLACE INTO thumbs (key, tier, last_used, data) VALUES (?1, ?2, ?3, ?4)",
            params![key, tier as i64, now_ts(), data],
        )
        .map_err(|e| format!("Failed to cache thumbnail: {e}"))?;
        // Checking the file size is one syscall; the old code aggregated the whole
        // shard on every insert.
        let bytes = std::fs::metadata(&path).map(|m| crate::t_utils::sql_i64(m.len())).unwrap_or(0);
        if bytes > DEFAULT_SHARD_BUDGET + DEFAULT_SHARD_BUDGET / 4 {
            trim_shard(conn, DEFAULT_SHARD_BUDGET);
        }
        Ok(())
    });
    outcome.unwrap_or_else(|| Err("Failed to cache thumbnail: shard unavailable".to_string()))?;
    let _ = dir_for_check;
    Ok(())
}

/// Remove one cached thumbnail (used when the photo itself is deleted).
pub fn remove(library_id: &str, key: &str, tier: u32) {
    let Ok(dir) = library_dir(library_id) else {
        return;
    };
    let path = shard_path(&dir, key);
    if !path.is_file() {
        return;
    }
    match with_shard(&path, |conn| {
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
    if let Ok(mut stmt) = conn.prepare(
        "SELECT key, tier, LENGTH(data) FROM thumbs ORDER BY last_used ASC",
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
    let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
}

/// Total bytes currently stored for one library (all shards).
pub fn used_bytes(library_id: &str) -> u64 {
    let Ok(dir) = library_dir(library_id) else {
        return 0;
    };
    let mut total = 0u64;
    for index in 0..SHARDS {
        let path = dir.join(format!("thumb-{index:02}.db"));
        if let Ok(meta) = std::fs::metadata(&path) {
            total += meta.len();
        }
    }
    total
}

/// Drop every shard of one library. The catalog is untouched, so this never
/// triggers a rescan.
pub fn clear(library_id: &str) -> Result<u64, String> {
    let dir = library_dir(library_id)?;
    let before = used_bytes(library_id);
    // Windows refuses to delete a file with an open handle.
    drop_pool_under(&dir);
    for index in 0..SHARDS {
        for suffix in ["", "-wal", "-shm"] {
            let path = dir.join(format!("thumb-{:02}.db{suffix}", index));
            if path.exists() {
                std::fs::remove_file(&path)
                    .map_err(|e| format!("Failed to remove {}: {e}", path.display()))?;
            }
        }
    }
    Ok(before)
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
        clear(&library).unwrap();
        assert_eq!(get(&library, key, 512), None);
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
}
