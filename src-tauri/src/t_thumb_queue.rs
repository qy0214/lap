//! Background thumbnail queue shared by album scans, folder syncs and face prewarm.
//!
//! Active work is bounded, but overflow is never discarded: jobs that do not
//! fit in the in-memory queue are persisted to `thumb_backfill_queue` and
//! loaded back in batches by idle workers. Jobs are de-duplicated by
//! `(library_id, file_id)`.

use crate::t_raw_display::{RawDisplayOptions, RawPreviewMode};
use crate::t_sqlite::{AFile, AThumb, Album, ThumbBackfill, ThumbBackfillRow};
use std::collections::{HashSet, VecDeque};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

const MAX_QUEUE: usize = 4096;
const REFILL_BATCH: usize = 1024;

#[derive(Clone)]
pub(crate) enum ThumbnailJobKind {
    ScanRefresh {
        thumbnail_size: u32,
        options: RawDisplayOptions,
    },
    FolderSync {
        orientation: i32,
    },
    /// Face indexing needs cached thumbnail pixels so workers do not decode
    /// full-size originals. This kind only fills the cache.
    FacePrewarm {
        thumbnail_size: u32,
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

pub(crate) enum EnqueueResult {
    Queued,
    Duplicate,
    /// The in-memory queue is full; the caller must persist the returned job.
    Full(ThumbnailJob),
}

impl ThumbnailJob {
    fn key(&self) -> (String, i64) {
        (self.library_id.clone(), self.file_id)
    }

    fn to_backfill_row(&self) -> ThumbBackfillRow {
        let (kind, thumbnail_size, options, orientation) = match &self.kind {
            ThumbnailJobKind::ScanRefresh { thumbnail_size, options } => {
                (0, *thumbnail_size, *options, 1)
            }
            ThumbnailJobKind::FolderSync { orientation } => (
                1,
                crate::t_utils::FOLDER_SYNC_THUMBNAIL_SIZE,
                RawDisplayOptions::rendered_bright(),
                *orientation,
            ),
            ThumbnailJobKind::FacePrewarm { thumbnail_size } => {
                (2, *thumbnail_size, RawDisplayOptions::default(), 1)
            }
        };
        ThumbBackfillRow {
            library_id: self.library_id.clone(),
            file_id: self.file_id,
            album_id: self.album_id,
            kind,
            thumbnail_size,
            raw_mode: match options.mode {
                RawPreviewMode::Embedded => 0,
                RawPreviewMode::Rendered => 1,
            },
            prefer_pair: options.prefer_pair,
            auto_bright: options.auto_bright,
            orientation,
            invalidate: self.invalidate,
        }
    }
}

fn options_from_row(row: &ThumbBackfillRow) -> RawDisplayOptions {
    RawDisplayOptions {
        mode: if row.raw_mode != 0 {
            RawPreviewMode::Rendered
        } else {
            RawPreviewMode::Embedded
        },
        prefer_pair: row.prefer_pair,
        auto_bright: row.auto_bright,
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
static REFILL_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static FAILED_PREWARM: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

pub(crate) fn prewarm_failed(file_id: i64) -> bool {
    match FAILED_PREWARM.lock() {
        Ok(failed) => failed.contains(&file_id),
        Err(poisoned) => poisoned.into_inner().contains(&file_id),
    }
}

fn set_prewarm_failed(file_id: i64, failed: bool) {
    let mut set = match FAILED_PREWARM.lock() {
        Ok(set) => set,
        Err(poisoned) => poisoned.into_inner(),
    };
    if failed {
        set.insert(file_id);
    } else {
        set.remove(&file_id);
    }
}

fn lock_queue() -> MutexGuard<'static, QueueState> {
    match QUEUE.0.lock() {
        Ok(state) => state,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn push_job(state: &mut QueueState, job: ThumbnailJob, max_queue: usize) -> EnqueueResult {
    let key = job.key();
    if state.scheduled.contains(&key) {
        return EnqueueResult::Duplicate;
    }
    if state.jobs.len() >= max_queue {
        state.dropped += 1;
        if state.dropped == 1 || state.dropped.is_multiple_of(1000) {
            eprintln!("[thumb-queue] full, moving overflow to backfill queue ({})", state.dropped);
        }
        return EnqueueResult::Full(job);
    }
    state.scheduled.insert(key);
    state.jobs.push_back(job);
    EnqueueResult::Queued
}

fn push_priority(state: &mut QueueState, job: ThumbnailJob) -> bool {
    let key = job.key();
    if state.scheduled.contains(&key) {
        return false;
    }
    state.scheduled.insert(key);
    // Face prewarm only queues one chunk at a time; letting it jump ahead keeps
    // GPU workers fed without waiting behind a large scan backlog.
    state.jobs.push_front(job);
    true
}

fn start_workers(app: &AppHandle) {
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
}

pub(crate) fn enqueue(app: &AppHandle, job: ThumbnailJob) -> EnqueueResult {
    start_workers(app);
    let result = {
        let mut state = lock_queue();
        push_job(&mut state, job, MAX_QUEUE)
    };
    if matches!(result, EnqueueResult::Queued) {
        QUEUE.1.notify_one();
    }
    result
}

/// High-priority enqueue used by face prewarm. It bypasses the capacity cap
/// for the small in-flight chunk and never persists overflow.
pub(crate) fn enqueue_priority(app: &AppHandle, job: ThumbnailJob) -> bool {
    start_workers(app);
    set_prewarm_failed(job.file_id, false);
    let accepted = {
        let mut state = lock_queue();
        push_priority(&mut state, job)
    };
    if accepted {
        QUEUE.1.notify_all();
    }
    accepted
}

pub(crate) fn persist_backlog(jobs: &[ThumbnailJob]) -> Result<(), String> {
    let rows: Vec<ThumbBackfillRow> = jobs.iter().map(ThumbnailJob::to_backfill_row).collect();
    ThumbBackfill::insert_batch(&rows)?;
    QUEUE.1.notify_all();
    Ok(())
}

fn refill_backlog() -> bool {
    let Ok(_guard) = REFILL_LOCK.try_lock() else {
        return false;
    };
    let Ok(library_id) = crate::t_config::current_library_id() else {
        return false;
    };
    let capacity = MAX_QUEUE.saturating_sub(lock_queue().jobs.len());
    if capacity == 0 {
        return false;
    }
    let rows = match ThumbBackfill::take_batch(&library_id, capacity.min(REFILL_BATCH)) {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("[thumb-queue] failed to read backfill queue: {error}");
            return false;
        }
    };
    if rows.is_empty() {
        return false;
    }
    let mut added = 0usize;
    for row in rows {
        let file = match AFile::get_file_info(row.file_id) {
            Ok(Some(file)) => file,
            _ => continue,
        };
        let file_path = file.file_path.clone().unwrap_or_default();
        let file_type = file.file_type.unwrap_or(0);
        let orientation = if row.orientation != 0 {
            row.orientation
        } else {
            file.e_orientation.unwrap_or(1) as i32
        };
        let kind = match row.kind {
            0 => ThumbnailJobKind::ScanRefresh {
                thumbnail_size: row.thumbnail_size,
                options: options_from_row(&row),
            },
            1 => ThumbnailJobKind::FolderSync { orientation },
            _ => ThumbnailJobKind::FacePrewarm {
                thumbnail_size: row.thumbnail_size,
            },
        };
        let job = ThumbnailJob {
            library_id: row.library_id,
            album_id: row.album_id,
            file_id: row.file_id,
            file_path,
            file_type,
            invalidate: row.invalidate,
            kind,
        };
        let mut state = lock_queue();
        if state.scheduled.contains(&job.key()) {
            continue;
        }
        state.scheduled.insert(job.key());
        state.jobs.push_back(job);
        added += 1;
    }
    if added > 0 {
        QUEUE.1.notify_all();
        true
    } else {
        false
    }
}

fn next_job() -> ThumbnailJob {
    loop {
        {
            let mut state = lock_queue();
            if let Some(job) = state.jobs.pop_front() {
                return job;
            }
        }
        if refill_backlog() {
            continue;
        }
        let mut state = lock_queue();
        if let Some(job) = state.jobs.pop_front() {
            return job;
        }
        let (mut state, _) = match QUEUE.1.wait_timeout(state, Duration::from_millis(500)) {
            Ok(result) => result,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(job) = state.jobs.pop_front() {
            return job;
        }
    }
}

struct ScheduledGuard {
    key: (String, i64),
}

impl Drop for ScheduledGuard {
    fn drop(&mut self) {
        lock_queue().scheduled.remove(&self.key);
    }
}

fn worker(app: AppHandle) {
    loop {
        let job = next_job();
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
    if matches!(job.kind, ThumbnailJobKind::FacePrewarm { .. }) {
        let generated = process_face_prewarm(&job);
        set_prewarm_failed(job.file_id, !generated);
        return;
    }
    let generated = match &job.kind {
        ThumbnailJobKind::ScanRefresh { thumbnail_size, options } => {
            process_scan_refresh(&job, *thumbnail_size, *options)
        }
        ThumbnailJobKind::FolderSync { orientation } => {
            process_folder_sync(&job, *orientation)
        }
        ThumbnailJobKind::FacePrewarm { .. } => unreachable!(),
    };
    if !generated {
        return;
    }
    if job.album_id > 0 {
        let _ = app.emit("thumbnail_ready", serde_json::json!({
            "library_id": job.library_id,
            "album_id": job.album_id,
            "file_ids": [job.file_id],
            "invalidate": job.invalidate,
        }));
    }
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
        if job.album_id > 0
            && (crate::t_utils::album_removal_pending(job.album_id)
                || Album::get_album_by_id(job.album_id).is_err()
                || !AFile::is_album_visible(job.file_id)?)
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

fn process_face_prewarm(job: &ThumbnailJob) -> bool {
    let job = job.clone();
    let thumbnail_size = match &job.kind {
        ThumbnailJobKind::FacePrewarm { thumbnail_size } => *thumbnail_size,
        _ => 512,
    };
    let result = crate::t_cmds::with_current_library(&job.library_id, || {
        let Some(file) = AFile::get_file_info(job.file_id)? else {
            return Ok(false);
        };
        let Some(path) = file.file_path.clone() else {
            return Ok(false);
        };
        let file_type = file.file_type.unwrap_or(0);
        if !matches!(file_type, 1 | 3) {
            return Ok(false);
        }
        let orientation = file.e_orientation.unwrap_or(1) as i32;
        match AThumb::get_or_create_thumb(
            job.file_id,
            &path,
            file_type,
            orientation,
            thumbnail_size,
            RawDisplayOptions::default(),
            false,
            None,
            None,
            false,
        ) {
            Ok(Some(thumb)) => Ok(thumb.thumb_data.is_some()),
            Ok(None) => Ok(false),
            Err(error) => {
                eprintln!("Failed to prewarm thumb for {path}: {error}");
                Ok(false)
            }
        }
    });
    let generated = matches!(result, Ok(true));
    if !generated {
        eprintln!("Failed to prewarm thumb for {}", job.file_path);
    }
    generated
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
                    || (job.album_id > 0
                        && (crate::t_utils::album_removal_pending(job.album_id)
                            || Album::get_album_by_id(job.album_id).is_err()
                            || !AFile::is_album_visible(job.file_id)?))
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
                if job.album_id > 0 && crate::t_utils::album_removal_pending(job.album_id) {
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
        assert!(matches!(push_job(&mut state, job(7), 2), EnqueueResult::Queued));
        assert!(matches!(push_job(&mut state, job(7), 2), EnqueueResult::Duplicate));
        assert_eq!(state.jobs.len(), 1);
        assert_eq!(state.scheduled.len(), 1);
    }

    #[test]
    fn queue_returns_overflow_job_for_persistence() {
        let mut state = state();
        assert!(matches!(push_job(&mut state, job(1), 2), EnqueueResult::Queued));
        assert!(matches!(push_job(&mut state, job(2), 2), EnqueueResult::Queued));
        match push_job(&mut state, job(3), 2) {
            EnqueueResult::Full(job) => assert_eq!(job.file_id, 3),
            _ => panic!("expected Full"),
        }
        assert_eq!(state.dropped, 1);
        assert_eq!(state.jobs.len(), 2);
        assert!(matches!(push_job(&mut state, job(1), 2), EnqueueResult::Duplicate));
    }

    #[test]
    fn priority_jobs_jump_ahead_without_duplicating() {
        let mut state = state();
        assert!(matches!(push_job(&mut state, job(1), 2), EnqueueResult::Queued));
        assert!(matches!(push_job(&mut state, job(2), 2), EnqueueResult::Queued));
        assert!(push_priority(&mut state, job(3)));
        assert!(!push_priority(&mut state, job(3)));
        assert_eq!(state.jobs.front().map(|job| job.file_id), Some(3));
        assert_eq!(state.jobs.len(), 3);
    }

    #[test]
    fn backlog_row_round_trips_scan_options() {
        let mut job = job(9);
        job.kind = ThumbnailJobKind::ScanRefresh {
            thumbnail_size: 256,
            options: RawDisplayOptions {
                mode: RawPreviewMode::Rendered,
                prefer_pair: true,
                auto_bright: true,
            },
        };
        let row = job.to_backfill_row();
        assert_eq!(row.kind, 0);
        assert_eq!(row.thumbnail_size, 256);
        assert_eq!(row.raw_mode, 1);
        assert!(row.prefer_pair);
        assert!(row.auto_bright);
        let options = options_from_row(&row);
        assert_eq!(options.mode, RawPreviewMode::Rendered);
        assert!(options.prefer_pair);
        assert!(options.auto_bright);
    }
}
