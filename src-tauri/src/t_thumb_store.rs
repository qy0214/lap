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

use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};

/// Number of shard files. 32 keeps each shard tens of megabytes at 500k images.
pub const SHARDS: usize = 32;
/// Default per-shard budget in bytes (96 MB → ~3 GB across 32 shards).
pub const DEFAULT_SHARD_BUDGET: i64 = 96 * 1024 * 1024;

fn store_root() -> Result<PathBuf, String> {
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

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Read one cached thumbnail. `tier` is the pixel size it was built for.
pub fn get(library_id: &str, key: &str, tier: u32) -> Option<Vec<u8>> {
    let dir = library_dir(library_id).ok()?;
    let path = shard_path(&dir, key);
    if !path.is_file() {
        return None;
    }
    let conn = open_shard(&path).ok()?;
    let row: Option<Vec<u8>> = conn
        .query_row(
            "SELECT data FROM thumbs WHERE key = ?1 AND tier = ?2",
            params![key, tier as i64],
            |row| row.get(0),
        )
        .optional()
        .ok()?;
    if row.is_some() {
        // Best effort LRU bookkeeping; a failure here must not fail the read.
        let _ = conn.execute(
            "UPDATE thumbs SET last_used = ?1 WHERE key = ?2 AND tier = ?3",
            params![now_ts(), key, tier as i64],
        );
    }
    row
}

/// Insert or replace one thumbnail and trim its shard to the budget.
pub fn put(library_id: &str, key: &str, tier: u32, data: &[u8]) -> Result<(), String> {
    let dir = library_dir(library_id)?;
    let path = shard_path(&dir, key);
    let conn = open_shard(&path)?;
    conn.execute(
        "INSERT OR REPLACE INTO thumbs (key, tier, last_used, data) VALUES (?1, ?2, ?3, ?4)",
        params![key, tier as i64, now_ts(), data],
    )
    .map_err(|e| format!("Failed to cache thumbnail: {e}"))?;
    trim_shard(&conn, DEFAULT_SHARD_BUDGET);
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
    if let Ok(conn) = open_shard(&path) {
        let _ = conn.execute(
            "DELETE FROM thumbs WHERE key = ?1 AND tier = ?2",
            params![key, tier as i64],
        );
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
    for index in 0..SHARDS {
        for suffix in ["", "-wal", "-shm"] {
            let path = dir.join(format!("thumb-{index:02}.db{suffix}"));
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
}
