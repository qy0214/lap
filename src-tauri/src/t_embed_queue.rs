//! Background image-search (CLIP) embedding queue.
//!
//! The library scan used to run every photo through the CLIP vision tower in the
//! same per-file task that built its thumbnail. Measured on a real library, that
//! embedding costs ~0.39 CPU-seconds per image — 25x the thumbnail itself — so a
//! 146k-photo import took the better part of an hour and the user watched a
//! single-digit-per-second counter.
//!
//! Scanning now does the fast work (walk, metadata, thumbnail) and hands the
//! file id to this queue. A small pool of background workers drains it, so the
//! library is visible in minutes and the search index catches up behind it.
//! Progress is exposed through [`status`] and an `embedding_progress` event.

use crate::t_ai::AiState;
use crate::t_sqlite::AFile;
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, Once};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

/// How many workers drain the queue. On CPU the vision tower is compute bound
/// and `embedding_budget()` caps active workers at 2 so extra threads would only
/// contend. On CUDA/DirectML the workers feed a single wide batch to the GPU:
/// a few producers keep the device saturated while preprocessing and SQLite
/// writes overlap with inference.
const WORKERS: usize = 6;
const CPU_WORKERS: usize = 2;

/// Queue depth cap. Overflow drops the job: the row keeps `has_embedding`
/// unset, so the next album scan re-enqueues it.
const MAX_QUEUE: usize = 4096;

/// Deferred requests from scan/backfill paths are coalesced and flushed after
/// a short delay (or when the batch is large) so embedding does not compete
/// with thumbnail generation one image at a time.
const DEFERRED_DELAY: Duration = Duration::from_millis(75);
const DEFERRED_MAX_BATCH: usize = 512;

/// One queued embedding. `thumb` carries freshly generated thumbnail bytes
/// from the thumbnail queue so the worker skips the shard-store re-read.
#[derive(Debug)]
struct EmbedJob {
    library_id: String,
    file_id: i64,
    thumb: Option<std::sync::Arc<Vec<u8>>>,
}

/// Shared job queue plus the condition variable workers wait on.
type JobQueue = (Mutex<VecDeque<EmbedJob>>, Condvar);

static QUEUE: LazyLock<JobQueue> =
    LazyLock::new(|| (Mutex::new(VecDeque::new()), Condvar::new()));
static STARTED: Once = Once::new();
static QUEUED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

/// Rows per catalog sweep when the in-memory queue runs dry.
const PENDING_SWEEP_BATCH: i64 = 64;

/// A file whose embedding attempt failed recently is not re-enqueued until
/// this cooldown expires; the row itself keeps `embeds IS NULL`, so the sweep
/// naturally retries it later instead of hot-looping on a broken file.
const PENDING_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(600);

/// How long an idle worker waits before the next catalog sweep tick.
const WORKER_IDLE_WAIT: std::time::Duration = std::time::Duration::from_millis(1_500);

/// Sweep state: last file id handed out plus recent attempt timestamps.
#[derive(Default)]
struct PendingSweep {
    cursor: i64,
    attempts: std::collections::HashMap<i64, std::time::Instant>,
}

static PENDING_SWEEP: LazyLock<Mutex<PendingSweep>> =
    LazyLock::new(|| Mutex::new(PendingSweep::default()));

/// Pull up to `PENDING_SWEEP_BATCH` photo rows that still miss an embedding
/// and hand them to the in-memory queue. `embeds IS NULL` is the durable
/// pending marker (the same role `metadata_pending` plays for the XMP
/// queue), so jobs dropped by a full in-memory queue — and the historical
/// backlog — drain here instead of being lost.
fn enqueue_db_pending() -> usize {
    let Ok(library_id) = crate::t_config::current_library_id() else {
        return 0;
    };
    let mut sweep = match PENDING_SWEEP.lock() {
        Ok(sweep) => sweep,
        Err(poisoned) => poisoned.into_inner(),
    };
    let cursor = sweep.cursor;
    let fetched: Result<Vec<i64>, String> = crate::t_cmds::with_current_library(&library_id, || {
        let conn = crate::t_sqlite::open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT a.id FROM afiles a
                 WHERE a.embeds IS NULL AND a.file_type IN (1, 3)
                   AND a.cloud_only = 0 AND a.id > ?1
                 ORDER BY a.id
                 LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![cursor, PENDING_SWEEP_BATCH], |row| row.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    });
    let rows = match fetched {
        Ok(rows) => rows,
        Err(error) => {
            crate::t_log::lap_warn!("[embed-queue] failed to sweep missing embeddings: {error}");
            return 0;
        }
    };
    let fetched_len = rows.len();
    let now = std::time::Instant::now();
    sweep
        .attempts
        .retain(|_, attempted| now.duration_since(*attempted) < PENDING_RETRY_AFTER);
    let mut queued = 0usize;
    let mut next_cursor = cursor;
    for file_id in rows {
        next_cursor = file_id;
        if sweep.attempts.contains_key(&file_id) {
            continue;
        }
        let accepted = match QUEUE.0.lock() {
            Ok(mut queue) if queue.len() < MAX_QUEUE => {
                queue.push_back(EmbedJob {
                    library_id: library_id.clone(),
                    file_id,
                    thumb: None,
                });
                true
            }
            _ => false,
        };
        if accepted {
            sweep.attempts.insert(file_id, now);
            queued += 1;
        } else {
            break;
        }
    }
    sweep.cursor = if (fetched_len as i64) < PENDING_SWEEP_BATCH {
        0
    } else {
        next_cursor
    };
    if queued > 0 {
        QUEUE.1.notify_all();
    }
    queued
}
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Independent budget for CLIP embeddings, decoupled from the thumbnail
/// worker pool: during active foreground browsing only one embedding worker
/// runs; during a WAL hard pause none runs.
///
/// The thumbnail backlog no longer throttles this budget: on CPU the vision
/// tower is compute bound while thumbnails are I/O+decode bound, and coupling
/// the two starved scene preparation to ~0.65 embeddings/s for days (the
/// 2027-01-02 measurement: 553k photos at 0.65/s ≈ 10 days). When the GPU
/// execution provider is active, all workers can feed the device concurrently.
pub fn embedding_budget() -> usize {
    if crate::t_sqlite::background_writes_paused() {
        0
    } else if crate::t_query_timing::foreground_query_active() {
        1
    } else if crate::t_ai::ai_uses_gpu() {
        WORKERS
    } else {
        CPU_WORKERS
    }
}

/// First failure this process hit. Without it a missing AI runtime only shows
/// up as a large "failed" counter with no explanation.
static FIRST_FAILURE: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

fn record_failure(reason: String) {
    if let Ok(mut slot) = FIRST_FAILURE.lock()
        && slot.is_none()
    {
        crate::t_log::lap_warn!("[embed-queue] {reason}");
        *slot = Some(reason);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EmbeddingQueueStatus {
    /// Photos waiting for their first embedding.
    pub pending: usize,
    /// Photos embedded since this process started.
    pub done: u64,
    /// Photos whose embedding failed (missing file, engine error).
    pub failed: u64,
    pub queued_total: u64,
    /// First error encountered, so the UI can say why the index is stalled.
    pub failure: Option<String>,
}

pub fn status() -> EmbeddingQueueStatus {
    EmbeddingQueueStatus {
        pending: PENDING.load(Ordering::Relaxed),
        done: DONE.load(Ordering::Relaxed),
        failed: FAILED.load(Ordering::Relaxed),
        queued_total: QUEUED.load(Ordering::Relaxed),
        failure: FIRST_FAILURE.lock().ok().and_then(|slot| slot.clone()),
    }
}

/// Ensure the embedding workers are running at startup, so the persisted
/// `embeds IS NULL` backlog drains even when the app restarts with no new
/// scan or enqueue activity.
pub(crate) fn start_workers(app: &AppHandle) {
    STARTED.call_once(|| {
        for index in 0..WORKERS {
            let app = app.clone();
            if let Err(error) = std::thread::Builder::new()
                .name(format!("lap-embed-{index}"))
                .spawn(move || worker(app, index))
            {
                record_failure(format!("could not start embedding worker {index}: {error}"));
            }
        }
        QUEUE.1.notify_all();
    });
}

fn enqueue_ready(library_id: &str, file_id: i64, thumb: Option<std::sync::Arc<Vec<u8>>>) {
        if let Ok(mut queue) = QUEUE.0.lock() {
            if queue.len() >= MAX_QUEUE {
                // Dropped jobs are safe: the row keeps `embeds IS NULL`, and
                // the idle-worker catalog sweep re-enqueues it (with a retry
                // cooldown) without waiting for the next album scan.
                crate::t_log::lap_warn!("[embed-queue] full, file {file_id} deferred to catalog sweep");
                return;
            }
        queue.push_back(EmbedJob { library_id: library_id.to_string(), file_id, thumb });
        QUEUED.fetch_add(1, Ordering::Relaxed);
        PENDING.fetch_add(1, Ordering::Relaxed);
    }
    QUEUE.1.notify_one();
}

/// Queue one file for background embedding. Safe to call from any thread.
#[allow(dead_code)]
pub fn enqueue(app: &AppHandle, library_id: &str, file_id: i64) {
    enqueue_with_thumb(app, library_id, file_id, None);
}

/// Queue one file for background embedding, reusing bytes the thumbnail
/// queue just generated (decode-once across derivative jobs).
pub fn enqueue_with_thumb(
    app: &AppHandle,
    library_id: &str,
    file_id: i64,
    thumb: Option<std::sync::Arc<Vec<u8>>>,
) {
    start_workers(app);
    enqueue_ready(library_id, file_id, thumb);
}

#[derive(Default)]
struct DeferredQueue {
    pending: VecDeque<(String, i64)>,
    seen: HashSet<(String, i64)>,
    started: Option<Instant>,
}

impl DeferredQueue {
    fn push(&mut self, library_id: &str, file_ids: &[i64]) {
        for &file_id in file_ids {
            if file_id <= 0 {
                continue;
            }
            let key = (library_id.to_string(), file_id);
            if !self.seen.insert(key.clone()) {
                continue;
            }
            if self.pending.len() >= MAX_QUEUE {
                self.seen.remove(&key);
                continue;
            }
            if self.pending.is_empty() {
                self.started = Some(Instant::now());
            }
            self.pending.push_back(key);
        }
    }

    fn should_flush(&self, now: Instant) -> bool {
        !self.pending.is_empty()
            && (self.pending.len() >= DEFERRED_MAX_BATCH
                || self
                    .started
                    .is_some_and(|started| now.saturating_duration_since(started) >= DEFERRED_DELAY))
    }

    fn take_batch(&mut self) -> Vec<(String, i64)> {
        let batch: Vec<(String, i64)> = self.pending.drain(..).collect();
        self.seen.clear();
        self.started = None;
        batch
    }
}

static DEFERRED: LazyLock<(Mutex<DeferredQueue>, Condvar)> =
    LazyLock::new(|| (Mutex::new(DeferredQueue::default()), Condvar::new()));
static DEFERRED_STARTED: Once = Once::new();

fn deferred_flusher() {
    loop {
        let batch = {
            let mut state = match DEFERRED.0.lock() {
                Ok(state) => state,
                Err(poisoned) => poisoned.into_inner(),
            };
            loop {
                if state.should_flush(Instant::now()) {
                    break state.take_batch();
                }
                let wait = state
                    .started
                    .map(|started| {
                        DEFERRED_DELAY
                            .saturating_sub(Instant::now().saturating_duration_since(started))
                    })
                    .unwrap_or(Duration::from_millis(500));
                let (next, _) = match DEFERRED.1.wait_timeout(state, wait) {
                    Ok(result) => result,
                    Err(poisoned) => poisoned.into_inner(),
                };
                state = next;
            }
        };
        for (library_id, file_id) in batch {
            enqueue_ready(&library_id, file_id, None);
        }
    }
}

/// Coalesce and defer embedding requests produced by scanning/backfill.
/// Immediate user-triggered work should keep using [`enqueue`].
pub fn enqueue_deferred(app: &AppHandle, library_id: &str, file_ids: Vec<i64>) {
    if file_ids.is_empty() {
        return;
    }
    start_workers(app);
    DEFERRED_STARTED.call_once(|| {
        if let Err(error) = std::thread::Builder::new()
            .name("lap-embed-deferred".to_string())
            .spawn(deferred_flusher)
        {
            record_failure(format!("could not start embedding deferred flusher: {error}"));
        }
    });
    {
        let mut state = match DEFERRED.0.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.push(library_id, &file_ids);
    }
    DEFERRED.1.notify_one();
}

fn worker(app: AppHandle, index: usize) {
    let mut pacer = crate::t_background_pacer::BackgroundPacer::new(std::time::Duration::ZERO);
    loop {
        let (library_id, file_id, thumb) = {
            let mut queue = match QUEUE.0.lock() {
                Ok(queue) => queue,
                Err(poisoned) => poisoned.into_inner(),
            };
            match queue.pop_front() {
                Some(job) => (job.library_id, job.file_id, job.thumb),
                None => {
                    drop(queue);
                    // In-memory queue is dry: pull rows that still miss an
                    // embedding straight from the catalog so jobs dropped by
                    // a full queue (and the historical backlog) drain in the
                    // background instead of waiting for the next album scan.
                    if enqueue_db_pending() > 0 {
                        continue;
                    }
                    let queue = match QUEUE.0.lock() {
                        Ok(queue) => queue,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if queue.is_empty() {
                        let _ = QUEUE.1.wait_timeout(queue, WORKER_IDLE_WAIT);
                    }
                    continue;
                }
            }
        };
        PENDING.fetch_sub(1, Ordering::Relaxed);

        // Independent embedding budget: extra workers keep their job at the
        // front of the queue and park on the pacing signal instead of competing
        // with thumbnail decoding or foreground queries.
        if index >= embedding_budget() {
            if let Ok(mut queue) = QUEUE.0.lock() {
                queue.push_front(EmbedJob { library_id: library_id.clone(), file_id, thumb: thumb.clone() });
            }
            PENDING.fetch_add(1, Ordering::Relaxed);
            crate::t_background_pacer::wait_for_pacing_signal(
                std::time::Duration::from_millis(200),
            );
            continue;
        }

        // The library may have been switched or removed while the job waited.
        if crate::t_config::current_library_id().as_deref() != Ok(library_id.as_str()) {
            FAILED.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        // Background pacing: pause under the WAL hard cap (the job goes back to
        // the front of the queue, nothing is dropped) and back off while the
        // user is actively querying.
        if crate::t_sqlite::background_writes_paused() {
            let resumed = crate::t_background_pacer::wait_while_background_paused(
                std::time::Duration::from_millis(250),
            );
            if !resumed || crate::t_sqlite::background_writes_paused() {
                if let Ok(mut queue) = QUEUE.0.lock() {
                    queue.push_front(EmbedJob { library_id: library_id.clone(), file_id, thumb: thumb.clone() });
                }
                PENDING.fetch_add(1, Ordering::Relaxed);
                // Park on the pacing signal; wakes as soon as the pause clears.
                crate::t_background_pacer::wait_for_pacing_signal(
                    std::time::Duration::from_millis(150),
                );
                continue;
            }
        }
        if crate::t_query_timing::foreground_query_active() {
            // Stateful pacer: spaces background embeddings while the user is
            // browsing and parks on the pacing signal when idle wakes it.
            pacer.wait_before(crate::t_background_pacer::BackgroundWork::Embedding);
            if crate::t_sqlite::background_writes_paused() {
                if let Ok(mut queue) = QUEUE.0.lock() {
                    queue.push_front(EmbedJob { library_id: library_id.clone(), file_id, thumb: thumb.clone() });
                }
                PENDING.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        }
        if let Err(error) = crate::t_startup::ensure_ai(&app, None) {
            record_failure(format!("AI runtime unavailable: {error}"));
            FAILED.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let state = app.state::<AiState>();
        // A panic inside one embedding must not kill the worker thread
        // (panic = "unwind": the queue would stall forever); the file keeps
        // `embeds IS NULL` and the idle catalog sweep retries it after the
        // cooldown instead of relying on the next album scan.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            AFile::generate_embedding_with_thumb(&app, &state, file_id, thumb.clone())
        }));
        match outcome {
            Ok(Ok(_)) => {
                let done = DONE.fetch_add(1, Ordering::Relaxed) + 1;
                // Report every 50 photos so the UI can show a progress line
                // without an event per thumbnail.
                if done.is_multiple_of(50) {
                    let _ = app.emit("embedding_progress", status());
                }
            }
            Ok(Err(error)) => {
                record_failure(format!("embedding failed for file {file_id}: {error}"));
                FAILED.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                record_failure(format!("embedding panicked for file {file_id}"));
                FAILED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_starts_consistent() {
        let status = status();
        assert_eq!(status.pending as u64, PENDING.load(Ordering::Relaxed) as u64);
        assert!(status.queued_total >= status.done + status.failed);
    }

    #[test]
    fn deferred_queue_dedupes_and_flushes_on_batch_or_delay() {
        let mut queue = DeferredQueue::default();
        queue.push("lib-a", &[1, 2, 2, 0, -1, 3]);
        queue.push("lib-a", &[2, 4]);
        queue.push("lib-b", &[2]);
        assert_eq!(queue.pending.len(), 5, "duplicates and invalid ids are dropped");
        let now = Instant::now();
        assert!(!queue.should_flush(now));
        assert!(queue.should_flush(now + DEFERRED_DELAY));

        let mut large = DeferredQueue::default();
        let ids: Vec<i64> = (1..=DEFERRED_MAX_BATCH as i64).collect();
        large.push("lib", &ids);
        assert!(large.should_flush(Instant::now()));

        let batch = queue.take_batch();
        assert_eq!(batch.len(), 5);
        assert!(queue.pending.is_empty());
        assert!(!queue.should_flush(Instant::now() + DEFERRED_DELAY));
    }
}
