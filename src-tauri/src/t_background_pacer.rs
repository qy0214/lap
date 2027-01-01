//! Cooperative pacing for background writers (round2 Task 4, stateful in round3).
//!
//! Background work (folder sync, scans, background thumbnails, embeddings)
//! backs off while the user is actively querying and pauses completely while
//! the WAL hard cap is engaged (`background_writes_paused`). Interactive
//! thumbnail requests never call into this module: they must stay responsive
//! even under WAL backpressure.
//!
//! Round3: pacing is stateful (a per-worker `last_run` timestamp acts as a
//! token-bucket rate limit instead of a blind sleep per unit) and waits park
//! on a shared condition variable that is notified when the pause clears, a
//! foreground query ends or a maintenance thread asks workers to stop, so
//! background work resumes immediately once the UI is idle.

use std::sync::{Condvar, LazyLock, Mutex};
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

/// Wake-up signal for paced workers. The counter lets a waiter detect that a
/// notification arrived even when several waiters share the condvar.
static PACING_SIGNAL: LazyLock<(Mutex<u64>, Condvar)> =
    LazyLock::new(|| (Mutex::new(0), Condvar::new()));

/// Wake every paced waiter: called when the WAL pause flips, when a foreground
/// query finishes and when the application asks workers to stop.
pub fn notify_pacing_changed() {
    match PACING_SIGNAL.0.lock() {
        Ok(mut generation) => {
            *generation = generation.wrapping_add(1);
            PACING_SIGNAL.1.notify_all();
        }
        Err(poisoned) => {
            let mut generation = poisoned.into_inner();
            *generation = generation.wrapping_add(1);
            PACING_SIGNAL.1.notify_all();
        }
    }
}

/// Wait up to `timeout` for a pacing notification. Returns `true` when a
/// notification arrived early, `false` when the timeout elapsed.
pub fn wait_for_pacing_signal(timeout: Duration) -> bool {
    if timeout.is_zero() {
        return false;
    }
    let deadline = Instant::now() + timeout;
    let mut generation = match PACING_SIGNAL.0.lock() {
        Ok(generation) => generation,
        Err(poisoned) => poisoned.into_inner(),
    };
    let observed = *generation;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let (next, _) = match PACING_SIGNAL.1.wait_timeout(generation, remaining) {
            Ok(result) => result,
            Err(poisoned) => poisoned.into_inner(),
        };
        generation = next;
        if *generation != observed {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
    }
}

/// Wait while the WAL hard pause is engaged, parking on the wake signal and
/// re-checking at least every `PAUSE_POLL_INTERVAL`. Returns `true` once writes
/// are allowed again, `false` if `timeout` elapsed while still paused. Never
/// call this with a SQLite transaction or a cache mutex held.
pub fn wait_while_background_paused(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !background_writes_paused() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        wait_for_pacing_signal(remaining.min(PAUSE_POLL_INTERVAL));
    }
}

/// Interruptible background yield used by long folder-sync loops: waits up to
/// one pacing backoff (or the pause wait) while the foreground is active and
/// exits early when `keep_valid` turns false (cancelled generation). Returns
/// the last value of `keep_valid`.
pub fn yield_to_foreground(
    work: BackgroundWork,
    mut keep_valid: impl FnMut() -> bool,
) -> bool {
    if !keep_valid() {
        return false;
    }
    if !should_pace_background() {
        return true;
    }
    let wait = delay_for(
        work,
        Duration::ZERO,
        foreground_query_active(),
        background_writes_paused(),
    );
    let deadline = Instant::now() + wait.max(PAUSE_POLL_INTERVAL.min(wait));
    loop {
        if !keep_valid() {
            return false;
        }
        if !should_pace_background() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return keep_valid();
        }
        wait_for_pacing_signal(remaining.min(PAUSE_POLL_INTERVAL));
    }
}

/// Per-worker pacing state: a `last_run` timestamp acts as a token bucket so
/// consecutive units are spaced by at least the active-foreground backoff,
/// while slow units are never artificially slowed and idle work never waits.
pub struct BackgroundPacer {
    base_interval: Duration,
    last_run: Option<Instant>,
}

impl BackgroundPacer {
    pub fn new(base_interval: Duration) -> Self {
        Self {
            base_interval,
            last_run: None,
        }
    }

    /// How long the caller must still wait before running the next unit.
    /// Records `last_run` when no wait is needed so bursts are rate limited.
    pub fn delay_before(&mut self, work: BackgroundWork) -> Duration {
        let desired = delay_for(
            work,
            self.base_interval,
            foreground_query_active(),
            background_writes_paused(),
        );
        let now = Instant::now();
        if desired.is_zero() {
            self.last_run = Some(now);
            return Duration::ZERO;
        }
        let elapsed = self
            .last_run
            .map_or(desired, |last| now.saturating_duration_since(last));
        let wait = desired.saturating_sub(elapsed);
        if wait.is_zero() {
            self.last_run = Some(now);
        }
        wait
    }

    /// Park on the pacing signal for the computed delay; wakes early when the
    /// pacing state changes so callers can immediately re-check pauses.
    pub fn wait_before(&mut self, work: BackgroundWork) {
        let delay = self.delay_before(work);
        if delay.is_zero() {
            return;
        }
        wait_for_pacing_signal(delay);
        self.last_run = Some(Instant::now());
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
        assert!(!resumed, "still paused after the timeout");
        crate::t_sqlite::set_background_writes_paused(previous);
    }

    #[test]
    fn pacing_signal_wakes_waiter_before_timeout() {
        let handle = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(80));
            notify_pacing_changed();
        });
        let started = Instant::now();
        let notified = wait_for_pacing_signal(Duration::from_secs(3));
        handle.join().unwrap();
        assert!(notified, "notification should wake the waiter");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn yield_to_foreground_stops_when_generation_is_invalidated() {
        // With a cancelled generation the yield returns false immediately.
        assert!(!yield_to_foreground(BackgroundWork::FolderSync, || false));
    }
}
