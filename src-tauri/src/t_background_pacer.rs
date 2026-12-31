//! Cooperative pacing for background writers (round2 Task 4).
//!
//! Background work (folder sync, scans, background thumbnails, embeddings)
//! backs off while the user is actively querying and pauses completely while
//! the WAL hard cap is engaged (`background_writes_paused`). Interactive
//! thumbnail requests never call into this module: they must stay responsive
//! even under WAL backpressure.

use std::time::{Duration, Instant};

use crate::t_query_timing::foreground_query_active;
use crate::t_sqlite::background_writes_paused;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundWork {
    /// Foreground-active backoff for scan/import batches; the dedicated
    /// dispatch helper no longer sleeps per file (the thumbnail worker paces
    /// FolderSync jobs before they write).
    #[allow(dead_code)]
    Scan,
    FolderSync,
    ThumbBackground,
    Embedding,
}

/// Poll interval while waiting for the WAL hard pause to clear.
pub const PAUSE_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Minimum wait when background writes are paused.
pub const PAUSED_WAIT: Duration = Duration::from_millis(200);

const SCAN_BACKOFF: Duration = Duration::from_millis(80);
const FOLDER_SYNC_BACKOFF: Duration = Duration::from_millis(60);
const THUMB_BACKOFF: Duration = Duration::from_millis(40);
const EMBEDDING_BACKOFF: Duration = Duration::from_millis(200);

/// Pure delay policy: paused > busy foreground > idle (zero).
pub fn delay_for(
    work: BackgroundWork,
    base_interval: Duration,
    foreground_active: bool,
    writes_paused: bool,
) -> Duration {
    if writes_paused {
        return PAUSED_WAIT.max(base_interval);
    }
    if !foreground_active {
        return Duration::ZERO;
    }
    let backoff = match work {
        BackgroundWork::Scan => SCAN_BACKOFF,
        BackgroundWork::FolderSync => FOLDER_SYNC_BACKOFF,
        BackgroundWork::ThumbBackground => THUMB_BACKOFF,
        BackgroundWork::Embedding => EMBEDDING_BACKOFF,
    };
    base_interval.max(backoff)
}

/// True when background work should yield to the foreground right now.
pub fn should_pace_background() -> bool {
    foreground_query_active() || background_writes_paused()
}

/// Wait while the WAL hard pause is engaged, polling without a busy loop.
/// Returns `true` once writes are allowed again, `false` if `timeout` elapsed
/// while still paused. Never call this with a SQLite transaction or a cache
/// mutex held.
pub fn wait_while_background_paused(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while background_writes_paused() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(PAUSE_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    }
    true
}

/// Per-worker pacing state. Call [`BackgroundPacer::delay_before`] between
/// units of background work (one folder, one batch) and sleep on the returned
/// duration outside any lock or transaction.
pub struct BackgroundPacer {
    base_interval: Duration,
}

impl BackgroundPacer {
    pub fn new(base_interval: Duration) -> Self {
        Self { base_interval }
    }

    pub fn delay_before(&mut self, work: BackgroundWork) -> Duration {
        delay_for(
            work,
            self.base_interval,
            foreground_query_active(),
            background_writes_paused(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_blocks_every_kind_and_idle_is_free() {
        for work in [
            BackgroundWork::Scan,
            BackgroundWork::FolderSync,
            BackgroundWork::ThumbBackground,
            BackgroundWork::Embedding,
        ] {
            assert!(delay_for(work, Duration::ZERO, false, true) >= PAUSED_WAIT);
            assert_eq!(delay_for(work, Duration::ZERO, false, false), Duration::ZERO);
            assert!(delay_for(work, Duration::ZERO, true, false) > Duration::ZERO);
            assert_eq!(
                delay_for(work, Duration::from_millis(900), false, false),
                Duration::ZERO
            );
        }
    }

    #[test]
    fn wait_while_paused_returns_once_resumed() {
        let previous = background_writes_paused();
        crate::t_sqlite::set_background_writes_paused(true);
        let handle = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(150));
            crate::t_sqlite::set_background_writes_paused(false);
        });
        let resumed = wait_while_background_paused(Duration::from_secs(3));
        handle.join().unwrap();
        assert!(resumed, "waiting should end when the pause clears");
        crate::t_sqlite::set_background_writes_paused(previous);
    }

    #[test]
    fn wait_while_paused_times_out_while_still_paused() {
        let previous = background_writes_paused();
        crate::t_sqlite::set_background_writes_paused(true);
        let resumed = wait_while_background_paused(Duration::from_millis(120));
        crate::t_sqlite::set_background_writes_paused(previous);
        assert!(!resumed);
    }
}
