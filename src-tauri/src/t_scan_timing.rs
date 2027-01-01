//! Phase timing for the library-import pipeline.
//!
//! Appends one aggregate line per phase milestone to
//! `%LOCALAPPDATA%\com.julyx10.lap\scan-timing.log` so a real import run can
//! be attributed afterwards: how long the catalog walk took, how long each
//! thumbnail actually took to build, and how much time tasks spent waiting
//! for the concurrency semaphore or losing the busy-lock race.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Instant;

pub struct TaskStats {
    /// Thumbnail tasks that produced a thumbnail (or confirmed it exists).
    pub done: AtomicU64,
    /// `LibraryWork::Busy` outcomes: the task lost the album/library lock
    /// race and had to retry.
    pub busy: AtomicU64,
    /// Total microseconds tasks spent waiting for `SYNC_TASK_PERMITS`.
    pub permit_wait_us: AtomicU64,
    /// Total microseconds spent inside `get_or_create_thumb` (excluding the
    /// album-lock decision block and the semaphore wait).
    pub thumb_us: AtomicU64,
    /// Total microseconds spent inside the album-lock decision block.
    pub lock_us: AtomicU64,
    /// Monotonic lower bound of the thumbnail phase (first start -> last done).
    pub wall_start: AtomicU64,
    pub wall_end: AtomicU64,
    /// Sliding window (last REPORT_EVERY tasks) so progressive degradation is
    /// visible immediately instead of being smeared over the whole app session.
    pub window_start: AtomicU64,
    pub window_thumb_us: AtomicU64,
    pub window_lock_us: AtomicU64,
    pub window_wait_us: AtomicU64,
    /// Sub-phase breakdown of `thumb_us` for the real decode/store/queue path.
    pub decode_us: AtomicU64,
    pub avg_color_us: AtomicU64,
    pub shard_put_us: AtomicU64,
    pub upsert_queue_us: AtomicU64,
}

pub static TASK_STATS: LazyLock<TaskStats> = LazyLock::new(|| TaskStats {
    done: AtomicU64::new(0),
    busy: AtomicU64::new(0),
    permit_wait_us: AtomicU64::new(0),
    thumb_us: AtomicU64::new(0),
    lock_us: AtomicU64::new(0),
    wall_start: AtomicU64::new(0),
    wall_end: AtomicU64::new(0),
    window_start: AtomicU64::new(0),
    window_thumb_us: AtomicU64::new(0),
    window_lock_us: AtomicU64::new(0),
    window_wait_us: AtomicU64::new(0),
    decode_us: AtomicU64::new(0),
    avg_color_us: AtomicU64::new(0),
    shard_put_us: AtomicU64::new(0),
    upsert_queue_us: AtomicU64::new(0),
});

const REPORT_EVERY: u64 = 500;

#[cfg(not(test))]
fn log_path() -> PathBuf {
    std::env::var("LOCALAPPDATA").map_or_else(|_| PathBuf::from("lap-scan-timing.log"), |base| {
            PathBuf::from(base)
                .join("com.julyx10.lap")
                .join("scan-timing.log")
        })
}

#[cfg(test)]
fn log_path() -> PathBuf {
    crate::t_config::test_runtime_root().join("scan-timing.log")
}

fn append_line(text: &str) {
    let stamp = chrono::Local::now().format("%m-%d %H:%M:%S%.3f");
    let line = format!("[{stamp}] {text}");
    eprintln!("{line}");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
    {
        let _ = writeln!(file, "{line}");
    }
}

pub fn now_us() -> u64 {
    use std::time::SystemTime;
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

/// Record one finished thumbnail task and report throughput every
/// `REPORT_EVERY` completions. `permit_wait` is the instant before the
/// semaphore acquire; lock/thumb micros were already added by the worker
/// closure via `add_lock_us` / `add_thumb_us`.
pub fn record_task_done(permit_wait: Instant) {
    let stats = &*TASK_STATS;
    let wait_us = permit_wait.elapsed().as_micros() as u64;
    stats.permit_wait_us.fetch_add(wait_us, Ordering::Relaxed);
    stats.window_wait_us.fetch_add(wait_us, Ordering::Relaxed);
    let now = now_us();
    stats
        .wall_start
        .compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed)
        .ok();
    stats
        .window_start
        .compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed)
        .ok();
    let done = stats.done.fetch_add(1, Ordering::Relaxed) + 1;
    stats.wall_end.store(now, Ordering::Relaxed);
    if done.is_multiple_of(REPORT_EVERY) {
        report_thumbs();
        stats.window_start.store(0, Ordering::Relaxed);
        stats.window_thumb_us.store(0, Ordering::Relaxed);
        stats.window_lock_us.store(0, Ordering::Relaxed);
        stats.window_wait_us.store(0, Ordering::Relaxed);
    }
}

pub fn add_lock_us(us: u64) {
    TASK_STATS.lock_us.fetch_add(us, Ordering::Relaxed);
    TASK_STATS.window_lock_us.fetch_add(us, Ordering::Relaxed);
}

pub fn add_thumb_us(us: u64) {
    TASK_STATS.thumb_us.fetch_add(us, Ordering::Relaxed);
    TASK_STATS.window_thumb_us.fetch_add(us, Ordering::Relaxed);
}

#[derive(Clone, Copy)]
pub enum ThumbPhase {
    Decode,
    AvgColor,
    ShardPut,
    UpsertQueue,
}

pub fn add_thumb_phase_us(phase: ThumbPhase, us: u64) {
    let target = match phase {
        ThumbPhase::Decode => &TASK_STATS.decode_us,
        ThumbPhase::AvgColor => &TASK_STATS.avg_color_us,
        ThumbPhase::ShardPut => &TASK_STATS.shard_put_us,
        ThumbPhase::UpsertQueue => &TASK_STATS.upsert_queue_us,
    };
    target.fetch_add(us, Ordering::Relaxed);
}

pub fn record_busy() {
    TASK_STATS.busy.fetch_add(1, Ordering::Relaxed);
}

fn report_thumbs() {
    let stats = &*TASK_STATS;
    let done = stats.done.load(Ordering::Relaxed);
    if done == 0 {
        return;
    }
    let start = stats.wall_start.load(Ordering::Relaxed);
    let end = stats.wall_end.load(Ordering::Relaxed);
    let wall_ms = if start > 0 && end > start { (end - start) / 1000 } else { 0 };
    let rate = if wall_ms > 0 {
        done.checked_mul(1000).map_or(0, |scaled| scaled / wall_ms)
    } else {
        0
    };
    let avg_thumb_ms = stats.thumb_us.load(Ordering::Relaxed) / done.max(1) / 1000;
    let avg_lock_ms = stats.lock_us.load(Ordering::Relaxed) / done.max(1) / 1000;
    let avg_wait_ms = stats.permit_wait_us.load(Ordering::Relaxed) / done.max(1) / 1000;
    let win_start = stats.window_start.load(Ordering::Relaxed);
    let win_ms = if win_start > 0 && end > win_start {
        (end - win_start) / 1000
    } else {
        0
    };
    let window_rate = if win_ms > 0 {
        REPORT_EVERY.checked_mul(1000).map_or(0, |scaled| scaled / win_ms)
    } else {
        0
    };
    let window_thumb_ms = stats.window_thumb_us.load(Ordering::Relaxed) / REPORT_EVERY / 1000;
    let phase = |us: u64| us / done.max(1) / 1000;
    let busy = stats.busy.load(Ordering::Relaxed);
    append_line(&format!(
        "[thumbs] done={done} wall={wall_ms}ms rate={rate}/s avg_thumb={avg_thumb_ms}ms avg_lock={avg_lock_ms}ms avg_permit_wait={avg_wait_ms}ms busy={busy} win_rate={window_rate}/s win_thumb={window_thumb_ms}ms decode={}ms avg_color={}ms shard_put={}ms upsert_queue={}ms",
        phase(stats.decode_us.load(Ordering::Relaxed)),
        phase(stats.avg_color_us.load(Ordering::Relaxed)),
        phase(stats.shard_put_us.load(Ordering::Relaxed)),
        phase(stats.upsert_queue_us.load(Ordering::Relaxed)),
    ));
}

pub struct CatalogStats {
    pub fetch_us: AtomicU64,
    pub fs_meta_us: AtomicU64,
    pub construct_insert_us: AtomicU64,
    pub xmp_us: AtomicU64,
    pub readback_us: AtomicU64,
    pub count: AtomicU64,
}

pub static CATALOG_STATS: LazyLock<CatalogStats> = LazyLock::new(|| CatalogStats {
    fetch_us: AtomicU64::new(0),
    fs_meta_us: AtomicU64::new(0),
    construct_insert_us: AtomicU64::new(0),
    xmp_us: AtomicU64::new(0),
    readback_us: AtomicU64::new(0),
    count: AtomicU64::new(0),
});

/// Record the per-file sub-phase breakdown of one catalog write.
pub fn add_catalog_phase(phase: CatalogPhase, us: u64) {
    let stats = &*CATALOG_STATS;
    let target = match phase {
        CatalogPhase::Fetch => &stats.fetch_us,
        CatalogPhase::FsMeta => &stats.fs_meta_us,
        CatalogPhase::ConstructInsert => &stats.construct_insert_us,
        CatalogPhase::Xmp => &stats.xmp_us,
        CatalogPhase::Readback => &stats.readback_us,
    };
    target.fetch_add(us, Ordering::Relaxed);
}

pub fn add_catalog_count() {
    CATALOG_STATS.count.fetch_add(1, Ordering::Relaxed);
}

#[derive(Clone, Copy)]
pub enum CatalogPhase {
    Fetch,
    FsMeta,
    ConstructInsert,
    Xmp,
    Readback,
}

fn report_catalog_breakdown() {
    let stats = &*CATALOG_STATS;
    let count = stats.count.load(Ordering::Relaxed);
    if count == 0 {
        return;
    }
    let avg = |us: u64| us / count / 1000;
    append_line(&format!(
        "[catalog-legacy-write] files={count} avg_fetch={}ms avg_fs_meta={} avg_construct_insert={} avg_xmp={} avg_readback={}",
        avg(stats.fetch_us.load(Ordering::Relaxed)),
        avg(stats.fs_meta_us.load(Ordering::Relaxed)),
        avg(stats.construct_insert_us.load(Ordering::Relaxed)),
        avg(stats.xmp_us.load(Ordering::Relaxed)),
        avg(stats.readback_us.load(Ordering::Relaxed)),
    ));
}

pub struct UnifiedStats {
    pub snapshot_us: AtomicU64,
    pub parse_us: AtomicU64,
    pub commit_us: AtomicU64,
    pub files: AtomicU64,
}

pub static UNIFIED_STATS: LazyLock<UnifiedStats> = LazyLock::new(|| UnifiedStats {
    snapshot_us: AtomicU64::new(0),
    parse_us: AtomicU64::new(0),
    commit_us: AtomicU64::new(0),
    files: AtomicU64::new(0),
});

#[derive(Clone, Copy)]
pub enum UnifiedPhase {
    Snapshot,
    Parse,
    Commit,
}

pub fn add_unified_phase(phase: UnifiedPhase, us: u64) {
    let target = match phase {
        UnifiedPhase::Snapshot => &UNIFIED_STATS.snapshot_us,
        UnifiedPhase::Parse => &UNIFIED_STATS.parse_us,
        UnifiedPhase::Commit => &UNIFIED_STATS.commit_us,
    };
    target.fetch_add(us, Ordering::Relaxed);
}

pub fn add_unified_files(count: usize) {
    UNIFIED_STATS
        .files
        .fetch_add(count as u64, Ordering::Relaxed);
}

fn report_unified_breakdown() {
    let stats = &*UNIFIED_STATS;
    let files = stats.files.load(Ordering::Relaxed);
    if files == 0 {
        return;
    }
    let avg = |us: u64| us / files / 1000;
    append_line(&format!(
        "[catalog-unified] files={files} avg_snapshot={}ms avg_parse={}ms avg_commit={}ms",
        avg(stats.snapshot_us.load(Ordering::Relaxed)),
        avg(stats.parse_us.load(Ordering::Relaxed)),
        avg(stats.commit_us.load(Ordering::Relaxed)),
    ));
}

/// Aggregate line for the catalog walk (the synchronous scan loop).
pub fn report_catalog(
    folder: &str,
    files: u64,
    new: u64,
    updated: u64,
    renamed: u64,
    walk_ms: u64,
    catalog_ms: u64,
    tasks: u64,
) {
    let per_file_us = if files > 0 {
        catalog_ms.checked_mul(1000).map_or(0, |scaled| scaled / files)
    } else {
        0
    };
    append_line(&format!(
        "[scan] folder={folder} files={files} new={new} updated={updated} renamed={renamed} walk_total={walk_ms}ms catalog_ms={catalog_ms} catalog_per_file={per_file_us}us tasks_scheduled={tasks}"
    ));
    report_catalog_breakdown();
    report_unified_breakdown();
}

/// Flush a final thumbnail report (called when a scan knows its task count is
/// done being scheduled; the background tail may still be draining).
pub fn report_final(tasks_scheduled: u64) {
    let stats = &*TASK_STATS;
    let done = stats.done.load(Ordering::Relaxed);
    append_line(&format!(
        "[scan-final] tasks_scheduled={tasks_scheduled} thumbs_done_so_far={done} busy_total={}",
        stats.busy.load(Ordering::Relaxed)
    ));
}
