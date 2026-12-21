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

use crate::t_sqlite::AFile;
#[cfg(not(test))]
use std::collections::VecDeque;
#[cfg(not(test))]
use std::sync::{Condvar, LazyLock, Mutex, Once};

/// XMP import is a cheap file parse plus a small write; two workers keep up
/// with the catalog walk without contending for the writer connection.
#[cfg(not(test))]
const WORKERS: usize = 2;

/// Queue depth cap. Overflow drops the job: the row keeps
/// `metadata_pending = 1`, so the next folder scan re-runs the import
/// through `CloudScanAction::ReadPending` instead of the data vanishing.
#[cfg(not(test))]
const MAX_QUEUE: usize = 8192;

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
        process_job(job);
    }
}
