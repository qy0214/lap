//! Bounded background thumbnail queue shared by full album scans and folder syncs.
//!
//! Full scans no longer wait for every thumbnail before reporting completion:
//! the catalog walk marks the album complete, while preview generation drains
//! here. Jobs are de-duplicated by `(library_id, file_id)` so the startup folder
//! sync and a foreground scan cannot build the same preview twice at once.

use crate::t_raw_display::RawDisplayOptions;
use crate::t_sqlite::{AFile, AThumb, Album};
use std::collections::{HashSet, VecDeque};
use std::sync::{Condvar, LazyLock, Mutex, Once};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

const MAX_QUEUE: usize = 4096;

#[derive(Clone)]
pub(crate) enum ThumbnailJobKind {
    ScanRefresh {
        thumbnail_size: u32,
        options: RawDisplayOptions,
    },
    FolderSync {
        orientation: i32,
    },
}

#[derive(Clone)]
pub(crate) struct ThumbnailJob {
    pub library_id: String,
    pub album_id: i64,
    pub file_id: i64,
    pub file_path: String,
    pub file_type: i64,
    pub invalidate: bool,
    pub kind: ThumbnailJobKind,
}

impl ThumbnailJob {
    fn key(&self) -> (String, i64) {
        (self.library_id.clone(), self.file_id)
    }
}

struct QueueState {
    jobs: VecDeque<ThumbnailJob>,
    scheduled: HashSet<(String, i64)>,
    dropped: u64,
}

type JobQueue = (Mutex<QueueState>, Condvar);

static QUEUE: LazyLock<JobQueue> = LazyLock::new(|| {
    (
        Mutex::new(QueueState {
            jobs: VecDeque::new(),
            scheduled: HashSet::new(),
            dropped: 0,
        }),
        Condvar::new(),
    )
});
static STARTED: Once = Once::new();

fn push_job(state: &mut QueueState, job: ThumbnailJob, max_queue: usize) -> bool {
    let key = job.key();
    if state.scheduled.contains(&key) {
        return false;
    }
    if state.jobs.len() >= max_queue {
        state.dropped += 1;
        if state.dropped == 1 || state.dropped.is_multiple_of(1000) {
            eprintln!("[thumb-queue] full, dropped {} job(s)", state.dropped);
        }
        return false;
    }
    state.scheduled.insert(key);
    state.jobs.push_back(job);
    true
}

/// Queue one preview job. Returns `false` when it was de-duplicated or the
/// bounded queue was full; dropped files stay visible and regenerate on demand.
pub(crate) fn enqueue(app: &AppHandle, job: ThumbnailJob) -> bool {
    STARTED.call_once(|| {
        let cores = std::thread::available_parallelism()
            .map_or(4, std::num::NonZero::get);
        let workers = (cores.saturating_mul(7) / 10).clamp(2, 16);
        for index in 0..workers {
            let app = app.clone();
            if let Err(error) = std::thread::Builder::new()
                .name(format!("lap-thumb-{index}"))
                .spawn(move || worker(app))
            {
                eprintln!("[thumb-queue] could not start worker {index}: {error}");
            }
        }
    });
    let accepted = match QUEUE.0.lock() {
        Ok(mut state) => push_job(&mut state, job, MAX_QUEUE),
        Err(poisoned) => push_job(&mut poisoned.into_inner(), job, MAX_QUEUE),
    };
    if accepted {
        QUEUE.1.notify_one();
    }
    accepted
}

struct ScheduledGuard {
    key: (String, i64),
}

impl Drop for ScheduledGuard {
    fn drop(&mut self) {
        let mut state = match QUEUE.0.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.scheduled.remove(&self.key);
    }
}

fn worker(app: AppHandle) {
    loop {
        let job = {
            let mut state = match QUEUE.0.lock() {
                Ok(state) => state,
                Err(poisoned) => poisoned.into_inner(),
            };
            loop {
                if let Some(job) = state.jobs.pop_front() {
                    break job;
                }
                state = match QUEUE.1.wait(state) {
                    Ok(state) => state,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
        };
        let _guard = ScheduledGuard { key: job.key() };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            process_job(&app, job);
        }));
        if outcome.is_err() {
            eprintln!("[thumb-queue] worker caught a panic; continuing");
        }
    }
}

fn process_job(app: &AppHandle, job: ThumbnailJob) {
    let generated = match job.kind {
        ThumbnailJobKind::ScanRefresh { thumbnail_size, options } => {
            process_scan_refresh(&job, thumbnail_size, options)
        }
        ThumbnailJobKind::FolderSync { orientation } => {
            process_folder_sync(&job, orientation)
        }
    };
    if !generated {
        return;
    }
    let _ = app.emit("thumbnail_ready", serde_json::json!({
        "library_id": job.library_id,
        "album_id": job.album_id,
        "file_ids": [job.file_id],
        "invalidate": job.invalidate,
    }));
    if matches!(job.file_type, 1 | 3) {
        crate::t_embed_queue::enqueue(app, &job.library_id, job.file_id);
    }
}

fn process_scan_refresh(
    job: &ThumbnailJob,
    thumbnail_size: u32,
    options: RawDisplayOptions,
) -> bool {
    let job = job.clone();
    let result = crate::t_cmds::with_current_library(&job.library_id, || {
        if crate::t_utils::album_removal_pending(job.album_id)
            || Album::get_album_by_id(job.album_id).is_err()
            || !AFile::is_album_visible(job.file_id)?
        {
            return Ok(None);
        }
        match AThumb::refresh_file_and_thumbnail(job.file_id, thumbnail_size, options, false) {
            Ok((refresh, None)) if !refresh.skipped => Ok(Some(true)),
            Ok((_, Some(error))) | Err(error) => {
                eprintln!("Failed to generate thumb for {}: {error}", job.file_path);
                Ok(Some(false))
            }
            Ok(_) => Ok(None),
        }
    });
    matches!(result, Ok(Some(true)))
}

enum FolderSyncDecision {
    Busy,
    Skip,
    Generated(bool),
}

fn process_folder_sync(job: &ThumbnailJob, orientation: i32) -> bool {
    let job = job.clone();
    loop {
        let wait_start = Instant::now();
        let decision = (|| -> Result<FolderSyncDecision, String> {
            let lock_start = Instant::now();
            {
                let album_sync_lock = crate::t_utils::album_sync_lock(job.album_id);
                let _album_sync_guard = album_sync_lock.lock().map_err(|e| e.to_string())?;
                let _library_guard = match crate::t_cmds::FILE_REFRESH_LIBRARY_LOCK.try_read() {
                    Ok(guard) => guard,
                    Err(std::sync::TryLockError::WouldBlock) => {
                        return Ok(FolderSyncDecision::Busy);
                    }
                    Err(error) => return Err(error.to_string()),
                };
                if crate::t_config::current_library_id().as_deref()
                    != Ok(job.library_id.as_str())
                    || crate::t_utils::album_removal_pending(job.album_id)
                    || Album::get_album_by_id(job.album_id).is_err()
                    || !AFile::is_album_visible(job.file_id)?
                {
                    return Ok(FolderSyncDecision::Skip);
                }
            }
            crate::t_scan_timing::add_lock_us(
                u64::try_from(lock_start.elapsed().as_micros()).unwrap_or(u64::MAX),
            );
            let thumb_start = Instant::now();
            let thumb_result = AThumb::get_or_create_thumb(
                job.file_id,
                &job.file_path,
                job.file_type,
                orientation,
                crate::t_utils::FOLDER_SYNC_THUMBNAIL_SIZE,
                RawDisplayOptions::rendered_bright(),
                false,
                None,
                None,
                false,
            );
            crate::t_scan_timing::add_thumb_us(
                u64::try_from(thumb_start.elapsed().as_micros()).unwrap_or(u64::MAX),
            );
            match thumb_result {
                Ok(Some(_)) => Ok(FolderSyncDecision::Generated(true)),
                Ok(None) => Ok(FolderSyncDecision::Generated(false)),
                Err(error) => {
                    eprintln!("Failed to generate synced thumb for {}: {error}", job.file_path);
                    Ok(FolderSyncDecision::Generated(false))
                }
            }
        })();
        match decision {
            Ok(FolderSyncDecision::Busy) => {
                crate::t_scan_timing::record_busy();
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(FolderSyncDecision::Generated(true)) => {
                if crate::t_utils::album_removal_pending(job.album_id) {
                    return false;
                }
                crate::t_scan_timing::record_task_done(wait_start);
                return true;
            }
            Ok(FolderSyncDecision::Skip) | Ok(FolderSyncDecision::Generated(false)) => {
                return false;
            }
            Err(error) => {
                eprintln!("Failed to sync thumb for {}: {error}", job.file_path);
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(file_id: i64) -> ThumbnailJob {
        ThumbnailJob {
            library_id: "default".to_string(),
            album_id: 1,
            file_id,
            file_path: format!("C:/photos/{file_id}.jpg"),
            file_type: 1,
            invalidate: false,
            kind: ThumbnailJobKind::FolderSync { orientation: 1 },
        }
    }

    fn state() -> QueueState {
        QueueState {
            jobs: VecDeque::new(),
            scheduled: HashSet::new(),
            dropped: 0,
        }
    }

    #[test]
    fn queue_deduplicates_by_library_and_file_id() {
        let mut state = state();
        assert!(push_job(&mut state, job(7), 2));
        assert!(!push_job(&mut state, job(7), 2));
        assert_eq!(state.jobs.len(), 1);
        assert_eq!(state.scheduled.len(), 1);
    }

    #[test]
    fn queue_caps_pending_jobs_without_breaking_dedup() {
        let mut state = state();
        assert!(push_job(&mut state, job(1), 2));
        assert!(push_job(&mut state, job(2), 2));
        assert!(!push_job(&mut state, job(3), 2));
        assert_eq!(state.dropped, 1);
        assert_eq!(state.jobs.len(), 2);
        assert!(!push_job(&mut state, job(1), 2));
    }
}
