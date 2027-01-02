//! Background XMP sidecar import queue.
//!
//! The catalog write path used to run `import_scanned_xmp` inline for every
//! new file (~5 ms per photo measured by the catalog sub-phase probe). The
//! work is pure metadata catch-up — it merges sidecar/embedded text into the
//! row — so it belongs off the hot loop, exactly like the CLIP embeddings
//! ([`crate::t_embed_queue`]).
//!
//! The scan enqueues the pending sidecar work right after INSERT; workers
//! drain it with the same failure semantics the inline path had: failures are
//! recorded through `mark_metadata_import_failed` / `remember_refresh_failure`
//! so the next scan or viewport pass retries them.
//!
//! Deferred rows are also durable in the catalog: `afiles.metadata_pending = 1`
//! survives queue overflow and restarts. When the in-memory queue is idle the
//! workers sweep pending rows straight from the DB, so a backlog dropped by a
//! full queue drains in the background instead of forcing every later folder
//! scan to re-parse those files inline.

use crate::t_sqlite::AFile;
#[cfg(not(test))]
use std::collections::{HashMap, VecDeque};
#[cfg(not(test))]
use std::sync::{Condvar, LazyLock, Mutex, Once};
#[cfg(not(test))]
use std::time::{Duration, Instant};

/// XMP import is a cheap file parse plus a small write; two workers keep up
/// with the catalog walk without contending for the writer connection.
#[cfg(not(test))]
const WORKERS: usize = 2;

/// Queue depth cap. Overflow drops the in-memory job, but the row keeps
/// `metadata_pending = 1` and is picked up again by the DB pending sweep.
#[cfg(not(test))]
const MAX_QUEUE: usize = 8192;

/// Rows fetched per DB pending sweep.
#[cfg(not(test))]
const PENDING_SWEEP_BATCH: i64 = 64;

/// A pending row whose import keeps failing is retried at most this often.
#[cfg(not(test))]
const PENDING_RETRY_AFTER: Duration = Duration::from_secs(600);

/// Idle wake-up interval for workers so the DB pending sweep keeps making
/// progress after the in-memory queue drains.
#[cfg(not(test))]
const WORKER_IDLE_WAIT: Duration = Duration::from_millis(1_500);

pub(crate) type EmbeddedText = Option<[Option<String>; 10]>;

struct XmpJob {
    library_id: String,
    file_id: i64,
    file_path: String,
    software: Option<Option<String>>,
    embedded_text: EmbeddedText,
}

#[cfg(not(test))]
static QUEUE: LazyLock<(Mutex<VecDeque<XmpJob>>, Condvar)> =
    LazyLock::new(|| (Mutex::new(VecDeque::new()), Condvar::new()));
#[cfg(not(test))]
static STARTED: Once = Once::new();

/// State of the DB-backed pending sweep (see `enqueue_db_pending`).
#[cfg(not(test))]
#[derive(Default)]
struct PendingSweep {
    /// Last file id handed to the queue; wraps to 0 after a short page.
    cursor: i64,
    /// Rows already enqueued recently, so a permanently failing import is not
    /// re-queued in a hot loop. The row itself keeps `metadata_pending = 1`.
    attempts: HashMap<i64, Instant>,
}

#[cfg(not(test))]
static PENDING_SWEEP: LazyLock<Mutex<PendingSweep>> =
    LazyLock::new(|| Mutex::new(PendingSweep::default()));

/// Pull up to `PENDING_SWEEP_BATCH` rows with `metadata_pending = 1` from the
/// catalog and hand them to the in-memory queue. Returns how many were queued.
#[cfg(not(test))]
fn enqueue_db_pending() -> usize {
    let Ok(library_id) = crate::t_config::current_library_id() else {
        return 0;
    };
    let mut sweep = match PENDING_SWEEP.lock() {
        Ok(sweep) => sweep,
        Err(poisoned) => poisoned.into_inner(),
    };
    let cursor = sweep.cursor;
    let fetched: Result<Vec<(i64, String, String)>, String> =
        crate::t_cmds::with_current_library(&library_id, || {
            let conn = crate::t_sqlite::open_conn()?;
            let mut stmt = conn
                .prepare(
                    "SELECT a.id, f.path, a.name
                     FROM afiles a JOIN afolders f ON f.id = a.folder_id
                     WHERE a.metadata_pending = 1 AND a.cloud_only = 0 AND a.id > ?1
                     ORDER BY a.id
                     LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params![cursor, PENDING_SWEEP_BATCH], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            Ok(rows)
        });
    let rows = match fetched {
        Ok(rows) => rows,
        Err(error) => {
            crate::t_log::lap_warn!("[xmp-queue] failed to sweep pending rows: {error}");
            return 0;
        }
    };
    let fetched_len = rows.len();
    let now = Instant::now();
    sweep
        .attempts
        .retain(|_, attempted| now.duration_since(*attempted) < PENDING_RETRY_AFTER);
    let mut queued = 0usize;
    let mut next_cursor = cursor;
    for (file_id, folder, name) in rows {
        next_cursor = file_id;
        if sweep.attempts.contains_key(&file_id) {
            continue;
        }
        let job = XmpJob {
            library_id: library_id.clone(),
            file_id,
            file_path: crate::t_utils::get_file_path(&folder, &name),
            software: None,
            embedded_text: None,
        };
        let accepted = match QUEUE.0.lock() {
            Ok(mut queue) if queue.len() < MAX_QUEUE => {
                queue.push_back(job);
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

/// Queue one freshly inserted file for background XMP import. Safe to call
/// from any thread.
pub fn enqueue(
    library_id: &str,
    file_id: i64,
    file_path: String,
    software: Option<Option<String>>,
    embedded_text: EmbeddedText,
) {
    let job = XmpJob {
        library_id: library_id.to_string(),
        file_id,
        file_path,
        software,
        embedded_text,
    };
    #[cfg(test)]
    {
        process_job(job);
    }
    #[cfg(not(test))]
    {
        STARTED.call_once(|| {
            for index in 0..WORKERS {
                if let Err(error) = std::thread::Builder::new()
                    .name(format!("lap-xmp-{index}"))
                    .spawn(worker)
                {
                    // Without a worker every job is dropped once the queue fills, so
                    // a failed start must not go unnoticed.
                    eprintln!("[xmp-queue] failed to start worker {index}: {error}");
                }
            }
        });
        if let Ok(mut queue) = QUEUE.0.lock() {
            if queue.len() >= MAX_QUEUE {
                // Dropped jobs are safe: the row stays metadata_pending=1, which
                // makes the next folder scan re-import the metadata inline.
                eprintln!("[xmp-queue] full, dropping job for file {file_id}");
                return;
            }
            queue.push_back(job);
        }
        QUEUE.1.notify_one();
    }
}

fn process_job(job: XmpJob) {
    let library_id = job.library_id.clone();

    // The library may have been switched or removed while the job waited.
    if crate::t_config::current_library_id().as_deref() != Ok(library_id.as_str()) {
        return;
    }
    // Same failure semantics as the inline path: import_scanned_xmp
    // records the retry marker (mark_metadata_import_failed /
    // remember_refresh_failure) and keeps the file valid for the next
    // scan/viewport pass. A panic inside the job must not kill the
    // worker (panic = "unwind": the thread would die and the queue
    // stall forever), so the job runs inside catch_unwind; the row
    // keeps metadata_pending=1 either way for the next scan.
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        AFile::import_scanned_xmp(
            job.file_id,
            &job.file_path,
            crate::metadata::xmp::XmpImportMode::InitialScan,
            job.software.as_ref().map(|inner| inner.as_deref()),
            job.embedded_text.as_ref(),
        )
    }));
    if let Ok(Ok(_)) = outcome {
        // A failed import keeps metadata_pending=1 for retry; only clear it
        // when the import actually succeeded.
        if !crate::t_sqlite::has_recent_xmp_import_failure(job.file_id, &job.file_path) {
            AFile::clear_metadata_pending(job.file_id);
        }
    }
}

#[cfg(not(test))]
fn worker() {
    loop {
        let job = {
            let mut queue = match QUEUE.0.lock() {
                Ok(queue) => queue,
                Err(poisoned) => poisoned.into_inner(),
            };
            queue.pop_front()
        };
        if let Some(job) = job {
            process_job(job);
            continue;
        }
        // In-memory queue is empty: pull deferred rows from the catalog so a
        // backlog dropped by a full queue still gets imported in the background.
        if enqueue_db_pending() > 0 {
            continue;
        }
        // Park until new work arrives or the next sweep tick.
        let queue = match QUEUE.0.lock() {
            Ok(queue) => queue,
            Err(poisoned) => poisoned.into_inner(),
        };
        if queue.is_empty() {
            let _ = QUEUE.1.wait_timeout(queue, WORKER_IDLE_WAIT);
        }
    }
}
