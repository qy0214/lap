//! Background thumbnail queue shared by album scans, folder syncs and face prewarm.
//!
//! Active work is bounded, but overflow is never discarded: jobs that do not
//! fit in the in-memory queue are persisted to `thumb_backfill_queue` and
//! loaded back in batches by idle workers. Jobs are de-duplicated by
//! `(library_id, file_id)`.
//!
//! Round3: interactive thumbnail requests have their own worker and wake
//! channel so background scans cannot queue ahead of what the user is looking
//! at; busy work is re-scheduled with a delay and parked on a condition
//! variable instead of sleeping inside the worker.

use crate::t_raw_display::{RawDisplayOptions, RawPreviewMode};
use crate::t_sqlite::{AFile, AThumb, Album, ThumbBackfill, ThumbBackfillRow};
use std::collections::{HashSet, VecDeque};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

const MAX_QUEUE: usize = 4096;
const REFILL_BATCH: usize = 2048;
const EVENT_BATCH_SIZE: usize = 32;
const EVENT_BATCH_INTERVAL: Duration = Duration::from_millis(50);
/// Delay before a folder-sync job that hit the library write guard is retried.
const FOLDER_SYNC_BUSY_RETRY: Duration = Duration::from_millis(120);
/// Delay before a paused background thumbnail job is considered again.
const PAUSED_RETRY_DELAY: Duration = Duration::from_millis(500);
/// Maximum simultaneous heavy background decodes (PNG/WebP/HEIC/video/RAW)
/// while the foreground is active or memory is tight. Heavy jobs are scheduled
/// out of order so light JPEG jobs never head-of-line block behind them.
const HEAVY_ACTIVE_CAP: usize = 2;
/// With no foreground queries and ample memory, widen the heavy decode budget
/// so the idle machine actually uses its cores to drain the backfill queue.
const HEAVY_IDLE_CAP: usize = 6;

fn heavy_cap() -> usize {
    if low_memory() {
        1
    } else if crate::t_query_timing::foreground_query_active() {
        HEAVY_ACTIVE_CAP
    } else {
        HEAVY_IDLE_CAP
    }
}

fn is_heavy_thumbnail_job(job: &ThumbnailJob) -> bool {
    if matches!(job.file_type, 2 | 3) {
        return true;
    }
    crate::t_utils::get_file_extension(&job.file_path).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "gif" | "webp" | "heic" | "heif" | "hif" | "avif" | "tif" | "tiff"
                | "psd" | "exr" | "hdr" | "rgbe" | "tga" | "dds" | "jxl"
        )
    })
}

pub(crate) static WAL_PAUSED_DEFERRALS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Queue ordering. Lower discriminant runs first; jobs with equal priority are
/// served FIFO within their bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ThumbPriority {
    Interactive = 0,
    FolderSync = 1,
    /// Kept for backwards-compatible cap tests; persisted scan thumbnails are
    /// now refilled into the FolderSync bucket.
    #[allow(dead_code)]
    ScanRefresh = 2,
    FacePrewarm = 3,
}

const PRIORITY_BUCKETS: usize = 4;

/// Per-job-kind concurrency caps (Immich-style): heavy generation kinds never
/// occupy every worker, so thumbnail bursts cannot starve foreground queries.
/// Interactive work runs on its own dedicated worker and is uncapped.
/// Dynamic per-job-kind concurrency caps (OPT-G4): interactive requests halve
/// the background budget so scrolling never queues behind a large scan, and
/// low available memory collapses background decoding to a single job.
fn bucket_cap(priority: ThumbPriority, interactive_active: bool) -> usize {
    let idle_base = match priority {
        ThumbPriority::Interactive => return usize::MAX,
        ThumbPriority::FolderSync => 16,
        ThumbPriority::ScanRefresh => 8,
        ThumbPriority::FacePrewarm => 2,
    };
    if interactive_active || low_memory() {
        // Exact pre-existing foreground / low-memory caps: interactive
        // browsing and memory protection behave identically to before.
        // (Original base 8/4/2 halved => 4/2/1.)
        match priority {
            ThumbPriority::Interactive => usize::MAX,
            ThumbPriority::FolderSync => 4,
            ThumbPriority::ScanRefresh => 2,
            ThumbPriority::FacePrewarm => 1,
        }
    } else {
        idle_base
    }
}

fn low_memory() -> bool {
    std::env::var("LAP_THUMB_MEMORY_PRESSURE")
        .map(|value| matches!(value.as_str(), "1" | "true" | "on"))
        .unwrap_or_else(|_| crate::t_face::available_memory_mb().is_some_and(|mb| mb < 2048))
}

pub(crate) fn queue_depth() -> usize {
    lock_queue().len()
}

pub(crate) fn retry_count() -> u64 {
    lock_queue().retries
}

pub(crate) fn worker_count() -> usize {
    WORKER_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn heavy_in_flight() -> usize {
    lock_queue().heavy_in_flight
}

static WORKER_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl ThumbPriority {
    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone)]
pub(crate) enum ThumbnailJobKind {
    /// Legacy metadata-refresh job kept for tests and backwards-compatible
    /// bucket-cap coverage; production scans now enqueue `ScanThumbnail`.
    #[allow(dead_code)]
    ScanRefresh {
        thumbnail_size: u32,
        options: RawDisplayOptions,
    },
    FolderSync {
        orientation: i32,
    },
    /// Thumbnail-only job for files freshly imported by the unified scan.
    /// It deliberately skips `refresh_metadata` — the scan already parsed the
    /// file — so thumbnail generation is not gated on a second metadata read.
    ///
    /// Reference (idea only): Picaluma,
    /// https://github.com/mokyiichek/picaluma (commit 562133dda76c3881d6ea59728b683cbf7c8d3f08),
    /// src-tauri/src/thumbs.rs background warmer keeps warm-up work separate
    /// from file listing/indexing. Independently implemented for LAP's queue.
    /// Picaluma is dual licensed MIT / Apache-2.0; no code copied.
    ScanThumbnail {
        thumbnail_size: u32,
        options: RawDisplayOptions,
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
    pub priority: ThumbPriority,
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
            ThumbnailJobKind::ScanThumbnail { thumbnail_size, options } => {
                (3, *thumbnail_size, *options, 1)
            }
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
    jobs: [VecDeque<ThumbnailJob>; PRIORITY_BUCKETS],
    /// Jobs waiting for a retry time (busy lock / WAL pause). The dedupe key
    /// stays in `scheduled` so no duplicate is enqueued while waiting.
    delayed: Vec<(Instant, ThumbnailJob)>,
    /// Jobs currently executing, per priority bucket. A bucket at its cap is
    /// skipped by `pop_next_for` until its guard drops.
    in_flight: [usize; PRIORITY_BUCKETS],
    interactive_in_flight: usize,
    heavy_in_flight: usize,
    scheduled: HashSet<(String, i64)>,
    dropped: u64,
    retries: u64,
}

impl QueueState {
    fn new() -> Self {
        Self {
            jobs: std::array::from_fn(|_| VecDeque::new()),
            delayed: Vec::new(),
            in_flight: [0; PRIORITY_BUCKETS],
            interactive_in_flight: 0,
            heavy_in_flight: 0,
            scheduled: HashSet::new(),
            dropped: 0,
            retries: 0,
        }
    }

    fn len(&self) -> usize {
        self.jobs.iter().map(VecDeque::len).sum::<usize>() + self.delayed.len()
    }

    fn has_delayed(&self) -> bool {
        !self.delayed.is_empty()
    }

    fn push(&mut self, job: ThumbnailJob) {
        self.jobs[job.priority.index()].push_back(job);
    }

    fn push_front(&mut self, job: ThumbnailJob) {
        self.jobs[job.priority.index()].push_front(job);
    }

    #[cfg(test)]
    fn pop_next(&mut self) -> Option<ThumbnailJob> {
        for bucket in &mut self.jobs {
            if let Some(job) = bucket.pop_front() {
                return Some(job);
            }
        }
        None
    }

    /// Pop the next job this worker role is allowed to run. The interactive
    /// worker only serves the interactive bucket; background workers never
    /// hold an interactive slot.
    fn pop_next_for(&mut self, interactive_only: bool) -> Option<ThumbnailJob> {
        if interactive_only {
            if let Some(job) = self.jobs[ThumbPriority::Interactive.index()].pop_front() {
                self.in_flight[ThumbPriority::Interactive.index()] += 1;
                self.interactive_in_flight += 1;
                if is_heavy_thumbnail_job(&job) {
                    self.heavy_in_flight += 1;
                }
                return Some(job);
            }
            return None;
        }
        let cap_interactive_active = self.interactive_in_flight > 0;
        let heavy_limit = heavy_cap();
        for bucket in &mut self.jobs[1..] {
            if bucket.is_empty()
                || self.in_flight[bucket[0].priority.index()]
                    >= bucket_cap(bucket[0].priority, cap_interactive_active)
            {
                continue;
            }
            // Skip heavy jobs at their concurrency cap instead of letting them
            // head-of-line block lighter JPEG jobs in the same bucket.
            let eligible = bucket.iter().position(|job| {
                self.in_flight[job.priority.index()]
                    < bucket_cap(job.priority, cap_interactive_active)
                    && (!is_heavy_thumbnail_job(job) || self.heavy_in_flight < heavy_limit)
            });
            if let Some(index) = eligible {
                if let Some(job) = bucket.remove(index) {
                    self.in_flight[job.priority.index()] += 1;
                    if is_heavy_thumbnail_job(&job) {
                        self.heavy_in_flight += 1;
                    }
                    return Some(job);
                }
            }
        }
        None
    }

    /// Move retry-due jobs back to the front of their priority bucket. Returns
    /// whether any background job became runnable so other workers can be woken.
    fn promote_ready_delayed(&mut self, now: Instant) -> bool {
        if self.delayed.is_empty() {
            return false;
        }
        let mut promoted_background = false;
        let mut keep = Vec::with_capacity(self.delayed.len());
        let delayed = std::mem::take(&mut self.delayed);
        for (ready_at, job) in delayed {
            if ready_at <= now {
                if job.priority != ThumbPriority::Interactive {
                    promoted_background = true;
                }
                self.jobs[job.priority.index()].push_front(job);
            } else {
                keep.push((ready_at, job));
            }
        }
        self.delayed = keep;
        promoted_background
    }

    fn next_delayed_wait(&self, now: Instant, default: Duration) -> Duration {
        self.delayed
            .iter()
            .map(|(ready_at, _)| ready_at.saturating_duration_since(now))
            .min()
            .map_or(default, |wait| wait.min(default))
    }
}

struct QueueSignal {
    background: Condvar,
    interactive: Condvar,
}

type JobQueue = (Mutex<QueueState>, QueueSignal);

static QUEUE: LazyLock<JobQueue> = LazyLock::new(|| {
    (
        Mutex::new(QueueState::new()),
        QueueSignal {
            background: Condvar::new(),
            interactive: Condvar::new(),
        },
    )
});
static STARTED: Once = Once::new();
static REFILL_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
/// Wall clock of the last job that reached a terminal outcome. The watchdog
/// compares this against pending job counts to surface a wedged drain.
static LAST_THUMB_COMPLETION_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
/// Cooldown after a backfill read fails, so idle workers do not spin on
/// `SQLITE_BUSY` and flood the catalog with retry transactions.
static REFILL_RETRY_AT: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));
const REFILL_FAILURE_COOLDOWN: Duration = Duration::from_millis(400);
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
        // Bound the failure set: a long-running session with many deleted or
        // corrupt files must not grow this cache without limit.
        if set.len() > 8192 {
            set.clear();
            set.insert(file_id);
        }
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

fn notify_for_priority(priority: ThumbPriority) {
    if priority == ThumbPriority::Interactive {
        QUEUE.1.interactive.notify_one();
    } else {
        QUEUE.1.background.notify_one();
    }
}

fn notify_all_workers() {
    QUEUE.1.background.notify_all();
    QUEUE.1.interactive.notify_all();
}

fn push_job(state: &mut QueueState, job: ThumbnailJob, max_queue: usize) -> EnqueueResult {
    let key = job.key();
    if state.scheduled.contains(&key) {
        return EnqueueResult::Duplicate;
    }
    if state.len() >= max_queue {
        state.dropped += 1;
        if state.dropped == 1 || state.dropped.is_multiple_of(1000) {
            crate::t_log::lap_warn!(
                "[thumb-queue] full, moving overflow to backfill queue ({})",
                state.dropped
            );
        }
        return EnqueueResult::Full(job);
    }
    state.scheduled.insert(key);
    state.push(job);
    EnqueueResult::Queued
}

/// Insert at the front of the job's own priority bucket (used for face
/// prewarm chunks, which bypass the capacity cap but keep their priority).
fn push_priority(state: &mut QueueState, job: ThumbnailJob) -> bool {
    let key = job.key();
    if state.scheduled.contains(&key) {
        return false;
    }
    state.scheduled.insert(key);
    state.push_front(job);
    true
}

fn reinsert_delayed(job: ThumbnailJob, delay: Duration) {
    let priority = job.priority;
    {
        let mut state = lock_queue();
        // The caller dropped its ScheduledGuard, so re-register the dedupe key.
        state.scheduled.insert(job.key());
        state.retries += 1;
        state.delayed.push((Instant::now() + delay, job));
    }
    notify_for_priority(priority);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerRole {
    Interactive,
    Background,
}

/// Ensure the thumbnail workers and the durable backfill drain are running.
///
/// Called from startup as well as from `enqueue`: on a restart with no new
/// scan/enqueue activity, the persisted `thumb_backfill_queue` must still be
/// drained without waiting for the first interactive thumbnail request.
pub(crate) fn start_workers(app: &AppHandle) {
    STARTED.call_once(|| {
        // Anchor the watchdog clock at startup so a quiet initial period is
        // not mistaken for "no completions since the Unix epoch".
        LAST_THUMB_COMPLETION_MS.store(now_ms_u64(), std::sync::atomic::Ordering::Relaxed);
        let cores = std::thread::available_parallelism()
            .map_or(4, std::num::NonZero::get);
        let mut workers = std::env::var("LAP_THUMB_WORKERS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or_else(|| (cores.saturating_mul(9) / 10).clamp(2, 20))
            .clamp(2, 20);
        // With <2GB available memory, collapse to 1 interactive + 1 background
        // worker so several large decodes cannot overlap into an OOM.
        if low_memory() {
            workers = workers.min(2);
        }
        // One dedicated interactive worker keeps already-requested thumbnails
        // from waiting behind a long background folder-sync / scan backlog.
        let mut started = 0usize;
        {
            let app = app.clone();
            if std::thread::Builder::new()
                .name("lap-thumb-interactive".to_string())
                .spawn(move || worker(app, WorkerRole::Interactive))
                .is_ok()
            {
                started += 1;
            } else {
                crate::t_log::lap_warn!("[thumb-queue] could not start interactive worker");
            }
        }
        let background_workers = workers.saturating_sub(1).max(1);
        for index in 0..background_workers {
            let app = app.clone();
            if std::thread::Builder::new()
                .name(format!("lap-thumb-{index}"))
                .spawn(move || worker(app, WorkerRole::Background))
                .is_ok()
            {
                started += 1;
            } else {
                crate::t_log::lap_warn!("[thumb-queue] could not start worker {index}");
            }
        }
        WORKER_COUNT.store(started, std::sync::atomic::Ordering::Release);
        spawn_watchdog();
        // Wake background workers immediately so they call refill_backlog()
        // and pick up any persisted rows even before the first enqueue().
        notify_all_workers();
    });
}

pub(crate) fn enqueue(app: &AppHandle, job: ThumbnailJob) -> EnqueueResult {
    start_workers(app);
    let priority = job.priority;
    let result = {
        let mut state = lock_queue();
        push_job(&mut state, job, MAX_QUEUE)
    };
    if matches!(result, EnqueueResult::Queued) {
        notify_for_priority(priority);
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
        notify_all_workers();
    }
    accepted
}

pub(crate) fn persist_backlog(jobs: &[ThumbnailJob]) -> Result<(), String> {
    let rows: Vec<ThumbBackfillRow> = jobs.iter().map(ThumbnailJob::to_backfill_row).collect();
    ThumbBackfill::insert_batch(&rows)?;
    notify_all_workers();
    Ok(())
}

fn refill_backlog() -> bool {
    // Poison recovery: a panic inside an earlier refill must not silently
    // disable the drain forever (that exact failure mode froze the whole
    // background pipeline with zero warnings on 2027-01-02).
    let retry_at = match REFILL_RETRY_AT.lock() {
        Ok(retry_at) => *retry_at,
        Err(poisoned) => {
            crate::t_log::lap_warn!("[thumb-queue] refill cooldown mutex recovered from poison");
            let mut value = poisoned.into_inner();
            let snapshot = *value;
            *value = None;
            snapshot
        }
    };
    if retry_at.is_some_and(|until| Instant::now() < until) {
        return false;
    }
    let _guard = match REFILL_LOCK.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
            // The panicked holder dropped its guard during unwinding, so the
            // lock is free; recover instead of failing refills forever.
            crate::t_log::lap_warn!("[thumb-queue] refill lock recovered from poison");
            poisoned.into_inner()
        }
        Err(std::sync::TryLockError::WouldBlock) => {
            return false;
        }
    };
    let Ok(library_id) = crate::t_config::current_library_id() else {
        return false;
    };
    let capacity = MAX_QUEUE.saturating_sub(lock_queue().len());
    if capacity == 0 {
        return false;
    }
    // Peek first and delete only after the jobs are queued: if anything
    // panics in between, the rows stay in the durable queue and re-queue on
    // the next tick instead of vanishing.
    let rows = match ThumbBackfill::peek_batch(&library_id, capacity.min(REFILL_BATCH)) {
        Ok(rows) => rows,
        Err(error) => {
            if let Ok(mut retry_at) = REFILL_RETRY_AT.lock() {
                *retry_at = Some(Instant::now() + REFILL_FAILURE_COOLDOWN);
            }
            crate::t_log::lap_warn!("[thumb-queue] failed to read backfill queue: {error}");
            return false;
        }
    };
    if rows.is_empty() {
        return false;
    }
    // One lightweight batch lookup instead of one full-row query per file.
    let file_ids: Vec<i64> = rows.iter().map(|row| row.file_id).collect();
    let infos: std::collections::HashMap<i64, crate::t_sqlite::ThumbFileInfo> =
        match AFile::get_thumb_file_info_batch(&file_ids) {
        Ok(infos) => infos,
        Err(error) => {
            // Nothing was deleted: the rows stay queued for the next tick.
            if let Ok(mut retry_at) = REFILL_RETRY_AT.lock() {
                *retry_at = Some(Instant::now() + REFILL_FAILURE_COOLDOWN);
            }
            crate::t_log::lap_warn!("[thumb-queue] failed to load backfill file info: {error}");
            return false;
        }
    };
    let mut added = 0usize;
    let mut handled: Vec<i64> = Vec::with_capacity(rows.len());
    for row in &rows {
        let Some(info) = infos.get(&row.file_id) else {
            // The catalog row is gone (deleted/moved library): drop the
            // backfill entry so it cannot loop forever.
            handled.push(row.file_id);
            continue;
        };
        let orientation = if row.orientation != 0 {
            row.orientation
        } else {
            i32::try_from(info.e_orientation).unwrap_or(1)
        };
        let (kind, priority) = match row.kind {
            // Persisted scan thumbnails (legacy kind 0 and new kind 3) already
            // had their metadata parsed by the scan; regenerate the thumbnail
            // only instead of paying for a second metadata refresh per file.
            0 | 3 => (
                ThumbnailJobKind::ScanThumbnail {
                    thumbnail_size: row.thumbnail_size,
                    options: options_from_row(row),
                },
                ThumbPriority::FolderSync,
            ),
            // Persisted scan thumbnails are served through the FolderSync
            // bucket regardless of the stored kind value (see refill mapping).
            1 => (
                ThumbnailJobKind::FolderSync { orientation },
                ThumbPriority::FolderSync,
            ),
            _ => (
                ThumbnailJobKind::FacePrewarm {
                    thumbnail_size: row.thumbnail_size,
                },
                ThumbPriority::FacePrewarm,
            ),
        };
        let job = ThumbnailJob {
            library_id: row.library_id.clone(),
            album_id: row.album_id,
            file_id: row.file_id,
            file_path: info.file_path.clone(),
            file_type: info.file_type,
            invalidate: row.invalidate,
            priority,
            kind,
        };
        let mut state = lock_queue();
        if state.scheduled.contains(&job.key()) {
            // The in-memory instance owns the work; the durable row would
            // only re-queue a duplicate once that job completes.
            handled.push(row.file_id);
            continue;
        }
        state.scheduled.insert(job.key());
        state.push(job);
        handled.push(row.file_id);
        added += 1;
    }
    if let Err(error) = ThumbBackfill::delete_batch(&library_id, &handled) {
        crate::t_log::lap_warn!("[thumb-queue] failed to clear handled backfill rows: {error}");
    }
    if added > 0 {
        QUEUE.1.background.notify_all();
        true
    } else {
        false
    }
}

/// Take the next job for the worker's role, waiting at most `timeout` for one
/// to arrive. Returns `None` when the timeout elapses so workers can flush
/// pending thumbnail_ready events even without new jobs.
fn next_job_timeout(role: WorkerRole, timeout: Duration) -> Option<ThumbnailJob> {
    let interactive_only = role == WorkerRole::Interactive;
    loop {
        {
            let mut state = lock_queue();
            let promoted = state.promote_ready_delayed(Instant::now());
            if let Some(job) = state.pop_next_for(interactive_only) {
                return Some(job);
            }
            if promoted {
                drop(state);
                QUEUE.1.background.notify_all();
            }
        }
        if !interactive_only && refill_backlog() {
            continue;
        }
        let mut state = lock_queue();
        state.promote_ready_delayed(Instant::now());
        if let Some(job) = state.pop_next_for(interactive_only) {
            return Some(job);
        }
        let wait_timeout = if interactive_only {
            timeout
        } else {
            state.next_delayed_wait(Instant::now(), timeout)
        };
        let (mut state, wait) = if interactive_only {
            match QUEUE.1.interactive.wait_timeout(state, wait_timeout) {
                Ok(result) => result,
                Err(poisoned) => poisoned.into_inner(),
            }
        } else {
            match QUEUE.1.background.wait_timeout(state, wait_timeout) {
                Ok(result) => result,
                Err(poisoned) => poisoned.into_inner(),
            }
        };
        state.promote_ready_delayed(Instant::now());
        if let Some(job) = state.pop_next_for(interactive_only) {
            return Some(job);
        }
        if wait.timed_out() {
            // A delayed retry may be due now; keep looping until it is served.
            if !interactive_only && state.has_delayed() {
                continue;
            }
            return None;
        }
    }
}

struct ScheduledGuard {
    key: (String, i64),
    priority: ThumbPriority,
    heavy: bool,
}

impl Drop for ScheduledGuard {
    fn drop(&mut self) {
        let mut state = lock_queue();
        state.scheduled.remove(&self.key);
        let index = self.priority.index();
        state.in_flight[index] = state.in_flight[index].saturating_sub(1);
        if self.heavy {
            state.heavy_in_flight = state.heavy_in_flight.saturating_sub(1);
        }
        if self.priority == ThumbPriority::Interactive {
            state.interactive_in_flight = state.interactive_in_flight.saturating_sub(1);
        }
        // A worker slot in this bucket just freed up; wake a waiter of the
        // same role instead of waking every worker on every completion.
        notify_for_priority(self.priority);
    }
}

struct JobCompletion {
    library_id: String,
    album_id: i64,
    file_id: i64,
    invalidate: bool,
    file_type: i64,
    priority: ThumbPriority,
    /// Freshly generated thumbnail bytes for Interactive completions, so the
    /// follow-up embedding skips a shard-store read (decode-once).
    thumb_bytes: Option<std::sync::Arc<Vec<u8>>>,
}

/// Group completed thumbnail jobs into one `thumbnail_ready` payload per
/// (library, album, invalidate) and de-duplicate file ids inside each group.
fn group_thumbnail_events(completions: &[JobCompletion]) -> Vec<(String, i64, bool, Vec<i64>)> {
    let mut groups: Vec<(String, i64, bool, Vec<i64>)> = Vec::new();
    for completion in completions {
        if completion.album_id <= 0 {
            continue;
        }
        if let Some(group) = groups.iter_mut().find(|(library, album, invalidate, _)| {
            *library == completion.library_id
                && *album == completion.album_id
                && *invalidate == completion.invalidate
        }) {
            if !group.3.contains(&completion.file_id) {
                group.3.push(completion.file_id);
            }
        } else {
            groups.push((
                completion.library_id.clone(),
                completion.album_id,
                completion.invalidate,
                vec![completion.file_id],
            ));
        }
    }
    groups
}

fn group_embedding_requests(completions: &[JobCompletion]) -> Vec<(String, bool, Vec<i64>)> {
    let mut groups: Vec<(String, bool, Vec<i64>)> = Vec::new();
    for completion in completions {
        if !matches!(completion.file_type, 1 | 3) {
            continue;
        }
        let immediate = completion.priority == ThumbPriority::Interactive;
        if let Some(group) = groups.iter_mut().find(|(library, immediate_flag, _)| {
            *library == completion.library_id && *immediate_flag == immediate
        }) {
            if !group.2.contains(&completion.file_id) {
                group.2.push(completion.file_id);
            }
        } else {
            groups.push((completion.library_id.clone(), immediate, vec![completion.file_id]));
        }
    }
    groups
}

#[derive(Default)]
struct PendingThumbEvents {
    completions: Vec<JobCompletion>,
    started: Option<Instant>,
}

impl PendingThumbEvents {
    fn push(&mut self, completion: JobCompletion) {
        if self.started.is_none() {
            self.started = Some(Instant::now());
        }
        self.completions.push(completion);
    }

    fn should_flush(&self) -> bool {
        self.completions.len() >= EVENT_BATCH_SIZE
            || self
                .started
                .is_some_and(|started| started.elapsed() >= EVENT_BATCH_INTERVAL)
    }

    fn next_wait(&self) -> Duration {
        if self.completions.is_empty() {
            Duration::from_millis(500)
        } else {
            let elapsed = self.started.map_or(Duration::ZERO, |started| started.elapsed());
            EVENT_BATCH_INTERVAL
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1))
        }
    }

    fn flush_if_due(&mut self, app: &AppHandle) {
        if self.should_flush() {
            self.flush(app);
        }
    }

    fn flush(&mut self, app: &AppHandle) {
        if self.completions.is_empty() {
            return;
        }
        let completions = std::mem::take(&mut self.completions);
        self.started = None;
        for (library_id, album_id, invalidate, file_ids) in group_thumbnail_events(&completions) {
            let _ = app.emit("thumbnail_ready", serde_json::json!({
                "library_id": library_id,
                "album_id": album_id,
                "file_ids": file_ids,
                "invalidate": invalidate,
            }));
        }
        for (library_id, immediate, file_ids) in group_embedding_requests(&completions) {
            if immediate {
                for file_id in file_ids {
                    crate::t_embed_queue::enqueue_with_thumb(
                        app,
                        &library_id,
                        file_id,
                        completions
                            .iter()
                            .find(|completion| {
                                completion.library_id == library_id
                                    && completion.file_id == file_id
                            })
                            .and_then(|completion| completion.thumb_bytes.clone()),
                    );
                }
            } else {
                crate::t_embed_queue::enqueue_deferred(app, &library_id, file_ids);
            }
        }
    }
}

fn worker(app: AppHandle, role: WorkerRole) {
    let mut pending = PendingThumbEvents::default();
    let mut pacer = crate::t_background_pacer::BackgroundPacer::new(Duration::ZERO);
    loop {
        let flush_pending_upserts = role == WorkerRole::Background
            && crate::t_sqlite::pending_thumb_upsert_count() > 0;
        let wait = if flush_pending_upserts {
            pending.next_wait().min(Duration::from_millis(
                crate::t_sqlite::THUMB_UPSERT_FLUSH_INTERVAL_MS,
            ))
        } else {
            pending.next_wait()
        };
        let Some(job) = next_job_timeout(role, wait) else {
            // Idle tick: background workers flush batched thumbnail metadata;
            // the interactive worker only flushes its own event batch.
            if flush_pending_upserts {
                if let Err(error) = crate::t_sqlite::flush_pending_thumb_upserts() {
                    crate::t_log::lap_warn!("[thumb-queue] thumb upsert flush failed: {error}");
                }
            }
            pending.flush_if_due(&app);
            continue;
        };
        // A panic anywhere in the per-job path (event emit, queue mechanics,
        // completion handling) must never kill the worker thread: dead
        // workers silently stall the whole background pipeline. The catch
        // also updates the completion clock so the watchdog can see liveness.
        let iter = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_taken_job(job, &mut pending, &mut pacer, &app)
        }));
        match iter {
            Ok(completed) => {
                if completed {
                    LAST_THUMB_COMPLETION_MS.store(now_ms_u64(), std::sync::atomic::Ordering::Relaxed);
                }
            }
            Err(_) => {
                crate::t_log::lap_warn!("[thumb-queue] worker iteration panicked; continuing");
            }
        }
    }
}

/// Process one taken job. Returns `true` when the job reached a terminal
/// outcome (`Done`); `false` for deferred/busy retries that will come back.
fn run_taken_job(
    job: ThumbnailJob,
    pending: &mut PendingThumbEvents,
    pacer: &mut crate::t_background_pacer::BackgroundPacer,
    app: &AppHandle,
) -> bool {
    // Background thumbnails yield to foreground queries and to the WAL
    // hard pause; Interactive requests are never paced.
    if job.priority != ThumbPriority::Interactive {
        let mut defer = false;
        if crate::t_sqlite::background_writes_paused() {
            WAL_PAUSED_DEFERRALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // Park on the pacing signal while holding the job instead of
            // re-inserting it into the queue on every worker tick.
            let resumed = crate::t_background_pacer::wait_while_background_paused(
                Duration::from_millis(500),
            );
            if !resumed || crate::t_sqlite::background_writes_paused() {
                defer = true;
            }
        }
        if !defer && should_wait_for_foreground() {
            // Stateful pacing wait parks on the pacing signal rather than
            // sleeping blindly; it returns early when the UI goes idle.
            pacer.wait_before(crate::t_background_pacer::BackgroundWork::ThumbBackground);
            if crate::t_sqlite::background_writes_paused() {
                defer = true;
            }
        }
        if defer {
            reinsert_delayed(job, PAUSED_RETRY_DELAY);
            return false;
        }
    }
    let job_priority = job.priority;
    let job_heavy = is_heavy_thumbnail_job(&job);
    let retry_job = job.clone();
    let guard = ScheduledGuard { key: job.key(), priority: job_priority, heavy: job_heavy };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        process_job(job)
    }));
    match outcome {
        Ok(JobOutcome::Done(Some(completion))) => {
            drop(guard);
            pending.push(completion);
            pending.flush_if_due(app);
            true
        }
        Ok(JobOutcome::Done(None)) => {
            drop(guard);
            true
        }
        Ok(JobOutcome::Busy) => {
            // Requeue for a later retry instead of sleeping in the worker.
            drop(guard);
            reinsert_delayed(retry_job, FOLDER_SYNC_BUSY_RETRY);
            false
        }
        Err(_) => {
            drop(guard);
            crate::t_log::lap_warn!("[thumb-queue] worker caught a panic; continuing");
            true
        }
    }
}

fn now_ms_u64() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Background watchdog: if jobs are pending but nothing has completed for 5
/// minutes, say so loudly. The 2027-01-02 stall ran silently for hours
/// because every failure path was silent by construction, and a 15-minute
/// window left restart stalls invisible for too long.
fn spawn_watchdog() {
    let _ = std::thread::Builder::new()
        .name("lap-thumb-watchdog".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_secs(60));
            let last = LAST_THUMB_COMPLETION_MS.load(std::sync::atomic::Ordering::Relaxed);
            if last == 0 {
                continue;
            }
            let now = now_ms_u64();
            if now.saturating_sub(last) < 300_000 {
                continue;
            }
            let state = lock_queue();
            let queued: usize = state.jobs.iter().map(|bucket| bucket.len()).sum();
            let snapshot = (queued, state.delayed.len(), state.scheduled.len(), state.in_flight);
            drop(state);
            if snapshot.0 == 0 && snapshot.1 == 0 && snapshot.2 == 0 {
                continue;
            }
            crate::t_log::lap_warn!(
                "[thumb-queue] watchdog: no completions for {}s while jobs are pending (queued={} delayed={} scheduled={} in_flight={:?}) — the background drain may be wedged",
                (now - last) / 1000,
                snapshot.0,
                snapshot.1,
                snapshot.2,
                snapshot.3
            );
        });
}

fn should_wait_for_foreground() -> bool {
    crate::t_query_timing::foreground_query_active()
}

enum JobOutcome {
    Done(Option<JobCompletion>),
    Busy,
}

fn process_job(job: ThumbnailJob) -> JobOutcome {
    if matches!(job.kind, ThumbnailJobKind::FacePrewarm { .. }) {
        let generated = process_face_prewarm(&job);
        set_prewarm_failed(job.file_id, !generated);
        return JobOutcome::Done(None);
    }
    let (generated, generated_bytes) = match &job.kind {
        ThumbnailJobKind::ScanRefresh { thumbnail_size, options } => {
            (process_scan_refresh(&job, *thumbnail_size, *options), None)
        }
        ThumbnailJobKind::FolderSync { orientation } => {
            match process_folder_sync(&job, *orientation) {
                FolderSyncDecision::Busy => return JobOutcome::Busy,
                FolderSyncDecision::Generated { generated, bytes } => (generated, bytes),
                FolderSyncDecision::Skip => (false, None),
            }
        }
        ThumbnailJobKind::ScanThumbnail { thumbnail_size, options } => {
            match process_thumbnail_job(&job, 1, *thumbnail_size, *options) {
                FolderSyncDecision::Busy => return JobOutcome::Busy,
                FolderSyncDecision::Generated { generated, bytes } => (generated, bytes),
                FolderSyncDecision::Skip => (false, None),
            }
        }
        ThumbnailJobKind::FacePrewarm { .. } => unreachable!(),
    };
    if !generated {
        return JobOutcome::Done(None);
    }
    // Decode-once across derivative jobs: interactive completions hand the
    // fresh thumbnail bytes to the embedding queue; background scans keep the
    // deferred, coalesced path to avoid competing for memory. FolderSync
    // already has the bytes in hand; other paths re-read under the job's
    // library context so a concurrent library switch cannot read the wrong db.
    let thumb_bytes = if job.priority == ThumbPriority::Interactive
        && matches!(job.file_type, 1 | 3)
    {
        generated_bytes.or_else(|| {
            crate::t_cmds::with_current_library(&job.library_id, || {
                Ok(AThumb::fetch(job.file_id)
                    .ok()
                    .flatten()
                    .and_then(|thumb| thumb.thumb_data))
            })
            .ok()
            .flatten()
            .map(std::sync::Arc::new)
        })
    } else {
        None
    };
    JobOutcome::Done(Some(JobCompletion {
        library_id: job.library_id,
        album_id: job.album_id,
        file_id: job.file_id,
        invalidate: job.invalidate,
        file_type: job.file_type,
        priority: job.priority,
        thumb_bytes,
    }))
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
                crate::t_log::lap_warn!("Failed to generate thumb for {}: {error}", job.file_path);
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
                crate::t_log::lap_warn!("Failed to prewarm thumb for {path}: {error}");
                Ok(false)
            }
        }
    });
    let generated = matches!(result, Ok(true));
    if !generated {
        crate::t_log::lap_warn!("Failed to prewarm thumb for {}", job.file_path);
    }
    generated
}

enum FolderSyncDecision {
    Busy,
    Skip,
    Generated {
        generated: bool,
        bytes: Option<std::sync::Arc<Vec<u8>>>,
    },
}

/// Try to take the library read guard used by folder-sync thumbnail work.
/// Non-blocking by design: if a destructive library operation holds the write
/// guard, the worker returns Busy and retries instead of waiting or writing
/// against a catalog that is being switched/cleared.
pub(crate) fn try_folder_sync_read_guard(
) -> Result<Option<std::sync::RwLockReadGuard<'static, ()>>, String> {
    match crate::t_cmds::FILE_REFRESH_LIBRARY_LOCK.try_read() {
        Ok(guard) => Ok(Some(guard)),
        Err(std::sync::TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Single folder-sync attempt. A busy library lock reports `Busy` and lets the
/// worker re-schedule the job after [`FOLDER_SYNC_BUSY_RETRY`] instead of
/// sleeping inside this function.
fn process_folder_sync(job: &ThumbnailJob, orientation: i32) -> FolderSyncDecision {
    process_thumbnail_job(
        job,
        orientation,
        crate::t_utils::FOLDER_SYNC_THUMBNAIL_SIZE,
        RawDisplayOptions::rendered_bright(),
    )
}

fn process_thumbnail_job(
    job: &ThumbnailJob,
    orientation: i32,
    thumbnail_size: u32,
    options: RawDisplayOptions,
) -> FolderSyncDecision {
    let job = job.clone();
    let wait_start = Instant::now();
    let decision = (|| -> Result<FolderSyncDecision, String> {
        let lock_start = Instant::now();
        // Thumbnail generation only needs the library read guard. The
        // per-album sync lock is deliberately not taken here: a long
        // background folder scan must not stall thumbnail progress.
        let Some(_library_guard) = try_folder_sync_read_guard()? else {
            return Ok(FolderSyncDecision::Busy);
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
        crate::t_scan_timing::add_lock_us(
            u64::try_from(lock_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        let thumb_start = Instant::now();
        let thumb_result = AThumb::get_or_create_thumb(
            job.file_id,
            &job.file_path,
            job.file_type,
            orientation,
            thumbnail_size,
            options,
            false,
            None,
            None,
            false,
        );
        crate::t_scan_timing::add_thumb_us(
            u64::try_from(thumb_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        // Re-check visibility while still holding the library read guard so
        // an album removal waiting on the write guard cannot interleave.
        if job.album_id > 0 && crate::t_utils::album_removal_pending(job.album_id) {
            return Ok(FolderSyncDecision::Skip);
        }
        match thumb_result {
            Ok(Some(thumb)) => Ok(FolderSyncDecision::Generated {
                generated: true,
                bytes: thumb.thumb_data.map(std::sync::Arc::new),
            }),
            Ok(None) => Ok(FolderSyncDecision::Generated { generated: false, bytes: None }),
            Err(error) => {
                crate::t_log::lap_warn!(
                    "Failed to generate synced thumb for {}: {error}",
                    job.file_path
                );
                Ok(FolderSyncDecision::Generated { generated: false, bytes: None })
            }
        }
    })();
    match decision {
        Ok(FolderSyncDecision::Busy) => {
            crate::t_scan_timing::record_busy();
            FolderSyncDecision::Busy
        }
        Ok(FolderSyncDecision::Generated { generated: true, bytes }) => {
            if job.album_id > 0 && crate::t_utils::album_removal_pending(job.album_id) {
                return FolderSyncDecision::Generated { generated: false, bytes: None };
            }
            crate::t_scan_timing::record_task_done(wait_start);
            FolderSyncDecision::Generated { generated: true, bytes }
        }
        Ok(FolderSyncDecision::Skip) => FolderSyncDecision::Skip,
        Ok(FolderSyncDecision::Generated { generated: false, bytes }) => {
            FolderSyncDecision::Generated { generated: false, bytes }
        }
        Err(error) => {
            crate::t_log::lap_warn!("Failed to sync thumb for {}: {error}", job.file_path);
            FolderSyncDecision::Generated { generated: false, bytes: None }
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
            priority: ThumbPriority::FolderSync,
            kind: ThumbnailJobKind::FolderSync { orientation: 1 },
        }
    }

    fn state() -> QueueState {
        QueueState::new()
    }

    #[test]
    fn queue_deduplicates_by_library_and_file_id() {
        let mut state = state();
        assert!(matches!(push_job(&mut state, job(7), 2), EnqueueResult::Queued));
        assert!(matches!(push_job(&mut state, job(7), 2), EnqueueResult::Duplicate));
        assert_eq!(state.len(), 1);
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
        assert_eq!(state.len(), 2);
        assert!(matches!(push_job(&mut state, job(1), 2), EnqueueResult::Duplicate));
    }

    #[test]
    fn priority_jobs_jump_ahead_without_duplicating() {
        let mut state = state();
        assert!(matches!(push_job(&mut state, job(1), 2), EnqueueResult::Queued));
        assert!(matches!(push_job(&mut state, job(2), 2), EnqueueResult::Queued));
        assert!(push_priority(&mut state, job(3)));
        assert!(!push_priority(&mut state, job(3)));
        assert_eq!(state.pop_next().map(|job| job.file_id), Some(3));
        assert_eq!(state.len(), 2);
    }

    #[test]
    fn priority_buckets_serve_interactive_then_folder_then_scan_then_face_fifo() {
        let mut state = state();
        let prioritized = |file_id: i64, priority: ThumbPriority| {
            let mut item = job(file_id);
            item.priority = priority;
            item
        };
        for (file_id, priority) in [
            (1, ThumbPriority::ScanRefresh),
            (2, ThumbPriority::FacePrewarm),
            (3, ThumbPriority::FolderSync),
            (4, ThumbPriority::ScanRefresh),
            (5, ThumbPriority::Interactive),
            (6, ThumbPriority::FolderSync),
            (7, ThumbPriority::FacePrewarm),
            (8, ThumbPriority::Interactive),
        ] {
            assert!(matches!(
                push_job(&mut state, prioritized(file_id, priority), 64),
                EnqueueResult::Queued
            ));
        }
        let order: Vec<i64> = std::iter::from_fn(|| state.pop_next().map(|job| job.file_id))
            .collect();
        assert_eq!(order, vec![5, 8, 3, 6, 1, 4, 2, 7]);
    }

    #[test]
    fn saturated_buckets_are_skipped_until_their_guard_drops() {
        let mut state = state();
        for file_id in [1, 2, 3] {
            let mut scan_job = job(file_id);
            scan_job.priority = ThumbPriority::ScanRefresh;
            assert!(matches!(push_job(&mut state, scan_job, 16), EnqueueResult::Queued));
        }
        // Cap for ScanRefresh is 4, so three queued jobs all pop.
        for _ in 0..3 {
            assert!(state.pop_next_for(false).is_some());
        }
        assert!(state.pop_next_for(false).is_none());
        assert!(state.pop_next_for(true).is_none(), "interactive worker only sees its own bucket");
        // Dropping one guard frees a slot.
        {
            let guard = ScheduledGuard { key: ("lib".into(), 1), priority: ThumbPriority::ScanRefresh, heavy: false };
            drop(guard);
        }
        // Guard already dropped its in_flight entry; the pop below would now
        // need a queued job, and the queue is empty.
        assert!(state.pop_next_for(false).is_none());
    }

    #[test]
    fn completions_batch_into_grouped_deduped_events_and_embedding_requests() {
        let completions: Vec<JobCompletion> = (1..=40)
            .map(|file_id| JobCompletion {
                library_id: "lib".to_string(),
                album_id: 7,
                file_id,
                invalidate: false,
                file_type: 1,
                priority: ThumbPriority::FolderSync,
                thumb_bytes: None,
            })
            .chain(std::iter::once(JobCompletion {
                library_id: "lib".to_string(),
                album_id: 7,
                file_id: 99,
                invalidate: true,
                file_type: 2,
                priority: ThumbPriority::Interactive,
                thumb_bytes: None,
            }))
            .chain(std::iter::once(JobCompletion {
                library_id: "lib".to_string(),
                album_id: 0,
                file_id: 100,
                invalidate: false,
                file_type: 1,
                priority: ThumbPriority::Interactive,
                thumb_bytes: None,
            }))
            .collect();
        let groups = group_thumbnail_events(&completions);
        assert_eq!(groups.len(), 2, "grouped by album + invalidate");
        let (_, _, invalidate, file_ids) = groups.iter().find(|group| !group.2).unwrap();
        assert!(!invalidate);
        assert_eq!(file_ids.len(), 40);
        assert_eq!(file_ids[0], 1);
        assert_eq!(file_ids[39], 40);
        let (_, _, invalidate, single) = groups.iter().find(|group| group.2).unwrap();
        assert!(invalidate);
        assert_eq!(single, &vec![99]);

        let embed = group_embedding_requests(&completions);
        assert_eq!(embed.len(), 2);
        let (_, immediate_deferred, ids) = embed.iter().find(|group| !group.1).unwrap();
        assert!(!immediate_deferred);
        assert_eq!(ids.len(), 40);
        let (_, immediate, ids) = embed.iter().find(|group| group.1).unwrap();
        assert!(immediate);
        assert_eq!(ids, &vec![100]);
    }

    #[test]
    fn pending_events_flush_at_batch_size_or_interval() {
        let mut pending = PendingThumbEvents::default();
        assert!(!pending.should_flush());
        for file_id in 1..EVENT_BATCH_SIZE {
            pending.push(JobCompletion {
                library_id: "lib".to_string(),
                album_id: 1,
                file_id: file_id as i64,
                invalidate: false,
                file_type: 1,
                priority: ThumbPriority::ScanRefresh,
                thumb_bytes: None,
            });
        }
        assert!(!pending.should_flush());
        pending.push(JobCompletion {
            library_id: "lib".to_string(),
            album_id: 1,
            file_id: 999,
            invalidate: false,
            file_type: 1,
            priority: ThumbPriority::ScanRefresh,
            thumb_bytes: None,
        });
        assert!(pending.should_flush());
        let mut timed = PendingThumbEvents::default();
        timed.push(JobCompletion {
            library_id: "lib".to_string(),
            album_id: 1,
            file_id: 1,
            invalidate: false,
            file_type: 1,
            priority: ThumbPriority::ScanRefresh,
            thumb_bytes: None,
        });
        assert!(!timed.should_flush());
        timed.started = Some(Instant::now() - EVENT_BATCH_INTERVAL);
        assert!(timed.should_flush());
    }

    #[test]
    fn folder_sync_lock_check_is_isolated_from_album_lock_and_busy_on_writer() {
        // Holding the per-album sync lock (background folder scan) must not
        // block thumbnail folder-sync lock acquisition.
        let album_lock = crate::t_utils::album_sync_lock(4242);
        let _album_guard = album_lock.lock().unwrap();
        let guard = try_folder_sync_read_guard().unwrap();
        assert!(guard.is_some(), "album lock must not block folder-sync thumbnails");
        drop(guard);
        drop(_album_guard);

        // A destructive library operation taking the write guard makes the
        // worker return Busy instead of blocking or writing concurrently.
        let writer = std::thread::spawn(|| {
            let _guard = crate::t_cmds::FILE_REFRESH_LIBRARY_LOCK.write().unwrap();
            std::thread::sleep(Duration::from_millis(150));
        });
        // Wait until the writer actually holds the lock.
        let start = Instant::now();
        loop {
            if let Ok(None) = try_folder_sync_read_guard() {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "writer never acquired lock"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(try_folder_sync_read_guard(), Ok(None)));
        writer.join().unwrap();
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

    #[test]
    fn idle_foreground_widens_background_concurrency() {
        // When the user stops browsing, the persisted backfill drain should
        // use more concurrent decoders than during interactive navigation.
        assert!(
            bucket_cap(ThumbPriority::FolderSync, false)
                > bucket_cap(ThumbPriority::FolderSync, true)
        );
        assert!(bucket_cap(ThumbPriority::FolderSync, false) >= 8);
        assert!((1..=HEAVY_IDLE_CAP).contains(&heavy_cap()));
    }
}
