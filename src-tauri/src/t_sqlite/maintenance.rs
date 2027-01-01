//! Catalog maintenance helpers: WAL checkpoint planning, background write
//! backpressure and lightweight `PRAGMA optimize` passes. Split out of
//! `t_sqlite.rs` to keep the catalog module reviewable.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use super::open_conn;
use crate::t_storage;

/// WAL size above which background maintenance starts passive checkpoints.
pub const WAL_SOFT_CHECKPOINT_BYTES: u64 = 32 * 1024 * 1024;
/// Backward-compatible alias for the soft checkpoint threshold.
#[allow(dead_code)]
pub const WAL_CHECKPOINT_THRESHOLD_BYTES: u64 = WAL_SOFT_CHECKPOINT_BYTES;
/// WAL size above which idle maintenance tries to truncate the WAL file.
pub const WAL_TRUNCATE_THRESHOLD_BYTES: u64 = 256 * 1024 * 1024;
/// WAL size above which background writes are paused until hysteresis clears.
pub const WAL_HARD_PAUSE_BYTES: u64 = 512 * 1024 * 1024;
/// SQLite's per-commit automatic checkpoint safety net.
pub const WAL_AUTOCHECKPOINT_PAGES: i64 = 1000;
/// Cadence of the resident WAL maintenance thread.
pub const WAL_MAINTENANCE_TICK: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointMode {
    Passive,
    Truncate,
}

/// Pick the checkpoint mode for the current WAL size and foreground state.
/// Small WALs are left alone. From the soft threshold upward a non-blocking
/// PASSIVE checkpoint is always allowed (PASSIVE never blocks readers), while
/// a full TRUNCATE only runs when the foreground is idle.
pub fn plan_checkpoint(wal_bytes: u64, foreground_active: bool) -> Option<CheckpointMode> {
    if wal_bytes < WAL_SOFT_CHECKPOINT_BYTES {
        None
    } else if wal_bytes >= WAL_TRUNCATE_THRESHOLD_BYTES {
        if foreground_active {
            Some(CheckpointMode::Passive)
        } else {
            Some(CheckpointMode::Truncate)
        }
    } else {
        Some(CheckpointMode::Passive)
    }
}

/// Hard-cap hysteresis for background writes: enter pause at the hard limit
/// and stay paused until the WAL drains back to the soft threshold.
pub fn next_background_pause(was_paused: bool, wal_bytes: u64) -> bool {
    if wal_bytes >= WAL_HARD_PAUSE_BYTES {
        true
    } else if was_paused {
        wal_bytes > WAL_SOFT_CHECKPOINT_BYTES
    } else {
        false
    }
}

static BACKGROUND_WRITES_PAUSED: AtomicBool = AtomicBool::new(false);
static CHECKPOINT_BUSY_EVENTS: AtomicU64 = AtomicU64::new(0);

pub fn checkpoint_busy_events() -> u64 {
    CHECKPOINT_BUSY_EVENTS.load(Ordering::Relaxed)
}

fn note_checkpoint_busy() {
    CHECKPOINT_BUSY_EVENTS.fetch_add(1, Ordering::Relaxed);
}

pub fn background_writes_paused() -> bool {
    BACKGROUND_WRITES_PAUSED.load(Ordering::Acquire)
}

pub fn set_background_writes_paused(paused: bool) {
    let previous = BACKGROUND_WRITES_PAUSED.swap(paused, Ordering::AcqRel);
    if previous != paused {
        // Wake paced workers immediately when the WAL pause clears so they do
        // not sit out the rest of a wait timeout.
        crate::t_background_pacer::notify_pacing_changed();
    }
}

/// Size of the current catalog's `-wal` sidecar, or 0 when absent/unavailable.
pub fn wal_size_bytes() -> u64 {
    match current_catalog_path() {
        Ok(path) => fs::metadata(format!("{path}-wal")).map_or(0, |meta| meta.len()),
        Err(_) => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointOutcome {
    /// Not attempted: foreground work is active or the WAL is under threshold.
    Skipped,
    /// Passive checkpoint finished (busy means a reader held a snapshot).
    Checkpointed {
        busy: bool,
        log: i64,
        checkpointed: i64,
    },
    /// The checkpoint could not acquire the database lock right now.
    Busy,
}

fn current_catalog_path() -> Result<String, String> {
    #[cfg(test)]
    if let Some(path) = super::TEST_DB_PATH.with(|path| path.borrow().clone()) {
        return Ok(path);
    }
    t_storage::get_current_db_path().map_err(|e| format!("Failed to get the database file path: {e}"))
}

/// Exponential backoff after a checkpoint collides with a scan write
/// transaction (OPT-G3): 5s → 10s → 20s → 30s, with a 30s cooldown after a
/// successful checkpoint so maintenance never hammers the WAL lock.
pub const CHECKPOINT_BACKOFF_STEPS_MS: [u64; 4] = [5_000, 10_000, 20_000, 30_000];
pub const CHECKPOINT_SUCCESS_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Default, Debug)]
pub struct CheckpointBackoff {
    busy_streak: usize,
    next_attempt: Option<Instant>,
    busy_events: u64,
}

impl CheckpointBackoff {
    pub fn allow_attempt(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|deadline| now >= deadline)
    }

    pub fn record_busy(&mut self, now: Instant) {
        self.busy_events += 1;
        let step = CHECKPOINT_BACKOFF_STEPS_MS[self.busy_streak.min(CHECKPOINT_BACKOFF_STEPS_MS.len() - 1)];
        self.busy_streak = (self.busy_streak + 1).min(CHECKPOINT_BACKOFF_STEPS_MS.len() - 1);
        self.next_attempt = Some(now + Duration::from_millis(step));
    }

    pub fn record_success(&mut self, now: Instant) {
        self.busy_streak = 0;
        self.next_attempt = Some(now + CHECKPOINT_SUCCESS_COOLDOWN);
    }

    #[cfg(test)]
    pub fn busy_events(&self) -> u64 {
        self.busy_events
    }
}

/// Execute a PASSIVE or TRUNCATE checkpoint on the current catalog with a
/// short busy timeout; lock contention is reported as `Busy` rather than an
/// error. Checkpoints run on their own connection and never hold the pool lock.
pub fn checkpoint_with_mode(mode: CheckpointMode) -> Result<CheckpointOutcome, String> {
    let path = current_catalog_path()?;
    if !Path::new(&path).exists() {
        return Ok(CheckpointOutcome::Skipped);
    }
    let conn = match Connection::open(&path) {
        Ok(conn) => conn,
        Err(error) => return Err(format!("Failed to open database for checkpoint: {error}")),
    };
    let _ = conn.busy_timeout(Duration::from_millis(250));
    let statement = match mode {
        CheckpointMode::Passive => "PRAGMA wal_checkpoint(PASSIVE)",
        CheckpointMode::Truncate => "PRAGMA wal_checkpoint(TRUNCATE)",
    };
    let result = conn.query_row(statement, [], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    });
    match result {
        Ok((busy, log, checkpointed)) => {
            if busy != 0 {
                note_checkpoint_busy();
            }
            Ok(CheckpointOutcome::Checkpointed {
                busy: busy != 0,
                log,
                checkpointed,
            })
        }
        Err(error) => {
            let message = error.to_string().to_ascii_lowercase();
            if message.contains("busy") || message.contains("locked") {
                note_checkpoint_busy();
                Ok(CheckpointOutcome::Busy)
            } else {
                Err(format!("wal checkpoint failed: {error}"))
            }
        }
    }
}

/// Checkpoint the WAL only when it is safe: foreground heavy queries are idle
/// (unless `force`) and the WAL has crossed the threshold (unless `force`).
/// Uses `plan_checkpoint` so a large WAL still gets a non-blocking PASSIVE
/// checkpoint while the foreground is busy. `force` always runs PASSIVE.
pub fn checkpoint_if_idle(force: bool) -> Result<CheckpointOutcome, String> {
    let path = current_catalog_path()?;
    if !Path::new(&path).exists() {
        return Ok(CheckpointOutcome::Skipped);
    }
    if force {
        return checkpoint_with_mode(CheckpointMode::Passive);
    }
    let wal_size = fs::metadata(format!("{path}-wal")).map_or(0, |meta| meta.len());
    let active = crate::t_query_timing::foreground_query_active();
    match plan_checkpoint(wal_size, active) {
        None => Ok(CheckpointOutcome::Skipped),
        Some(mode) => checkpoint_with_mode(mode),
    }
}


/// Lightweight `PRAGMA optimize`: SQLite analyses only the tables where
/// planner statistics are missing or stale. Safe to run while the foreground
/// is idle; never runs VACUUM.
pub fn run_pragma_optimize() -> Result<(), String> {
    let conn = open_conn()?;
    conn.execute_batch("PRAGMA optimize;")
        .map_err(|e| format!("PRAGMA optimize failed: {e}"))
}

/// Path-based form used on clean exit after the connection pool has closed.
pub fn run_pragma_optimize_at(path: &str) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Ok(());
    }
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(Duration::from_millis(250));
    conn.execute_batch("PRAGMA optimize;")
        .map_err(|e| format!("PRAGMA optimize failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_backoff_escalates_then_cooldowns_after_success() {
        let now = Instant::now();
        let mut backoff = CheckpointBackoff::default();
        assert!(backoff.allow_attempt(now));
        for expected_ms in CHECKPOINT_BACKOFF_STEPS_MS {
            backoff.record_busy(now);
            assert!(!backoff.allow_attempt(now + Duration::from_millis(expected_ms - 1)));
            assert!(backoff.allow_attempt(now + Duration::from_millis(expected_ms)));
        }
        assert_eq!(backoff.busy_events(), CHECKPOINT_BACKOFF_STEPS_MS.len() as u64);
        backoff.record_success(now);
        assert!(!backoff.allow_attempt(now + CHECKPOINT_SUCCESS_COOLDOWN - Duration::from_millis(1)));
        assert!(backoff.allow_attempt(now + CHECKPOINT_SUCCESS_COOLDOWN));
    }

    #[test]
    fn checkpoint_plan_prefers_passive_while_foreground_active() {
        assert_eq!(plan_checkpoint(1024, false), None);
        assert_eq!(plan_checkpoint(WAL_SOFT_CHECKPOINT_BYTES, true), Some(CheckpointMode::Passive));
        assert_eq!(plan_checkpoint(WAL_TRUNCATE_THRESHOLD_BYTES, true), Some(CheckpointMode::Passive));
        assert_eq!(plan_checkpoint(WAL_TRUNCATE_THRESHOLD_BYTES, false), Some(CheckpointMode::Truncate));
    }
}
