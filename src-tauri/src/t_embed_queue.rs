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
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, Once};
use tauri::{AppHandle, Emitter, Manager};

/// How many workers drain the queue. CLIP is CPU-bound and its results are
/// written by the engine's own lock, so more workers would only contend.
const WORKERS: usize = 2;

/// Queue depth cap. Overflow drops the job: the row keeps `has_embedding`
/// unset, so the next album scan re-enqueues it.
const MAX_QUEUE: usize = 4096;

/// Shared job queue plus the condition variable workers wait on.
type JobQueue = (Mutex<VecDeque<(String, i64)>>, Condvar);

static QUEUE: LazyLock<JobQueue> =
    LazyLock::new(|| (Mutex::new(VecDeque::new()), Condvar::new()));
static STARTED: Once = Once::new();
static QUEUED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// First failure this process hit. Without it a missing AI runtime only shows
/// up as a large "failed" counter with no explanation.
static FIRST_FAILURE: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

fn record_failure(reason: String) {
    if let Ok(mut slot) = FIRST_FAILURE.lock()
        && slot.is_none()
    {
        eprintln!("[embed-queue] {reason}");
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

/// Queue one file for background embedding. Safe to call from any thread.
pub fn enqueue(app: &AppHandle, library_id: &str, file_id: i64) {
    STARTED.call_once(|| {
        for index in 0..WORKERS {
            let app = app.clone();
            if let Err(error) = std::thread::Builder::new()
                .name(format!("lap-embed-{index}"))
                .spawn(move || worker(app))
            {
                record_failure(format!("could not start embedding worker {index}: {error}"));
            }
        }
    });
    if let Ok(mut queue) = QUEUE.0.lock() {
        if queue.len() >= MAX_QUEUE {
            // Dropped jobs are safe: `has_embedding` stays unset, so the
            // next album scan re-enqueues the file through
            // should_process_synced_file.
            eprintln!("[embed-queue] full, dropping file {file_id}");
            return;
        }
        queue.push_back((library_id.to_string(), file_id));
        QUEUED.fetch_add(1, Ordering::Relaxed);
        PENDING.fetch_add(1, Ordering::Relaxed);
    }
    QUEUE.1.notify_one();
}

fn worker(app: AppHandle) {
    loop {
        let (library_id, file_id) = {
            let mut queue = match QUEUE.0.lock() {
                Ok(queue) => queue,
                Err(poisoned) => poisoned.into_inner(),
            };
            loop {
                if let Some(job) = queue.pop_front() {
                    break job;
                }
                // Idle: park until more work arrives (the process lives until exit).
                queue = match QUEUE.1.wait(queue) {
                    Ok(queue) => queue,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
        };
        PENDING.fetch_sub(1, Ordering::Relaxed);

        // The library may have been switched or removed while the job waited.
        if crate::t_config::current_library_id().as_deref() != Ok(library_id.as_str()) {
            FAILED.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if let Err(error) = crate::t_startup::ensure_ai(&app, None) {
            record_failure(format!("AI runtime unavailable: {error}"));
            FAILED.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let state = app.state::<AiState>();
        // A panic inside one embedding must not kill the worker thread
        // (panic = "unwind": the queue would stall forever); the file keeps
        // has_embedding unset and is re-enqueued by the next album scan.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            AFile::generate_embedding(&app, &state, file_id)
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
}
