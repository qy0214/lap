//! Bounded parallel metadata parsing for new scan files.
//!
//! Directory walking, database writes and deletion reconciliation stay on the
//! scan thread; expensive per-file metadata reads run on a small worker pool.
//! Cancellation is checked before every job and after parsing so uncommitted
//! results never reach the catalog writer.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use super::*;

#[allow(dead_code)]
pub(crate) struct ScanPipeline {
    pub workers: usize,
    pub batch_size: usize,
}

impl ScanPipeline {
    pub(crate) fn new(interactive: bool) -> Self {
        Self {
            workers: parse_worker_count(interactive),
            batch_size: 256,
        }
    }
}

/// Worker count for metadata parsing. Manual/interactive refreshes may use up
/// to 4 workers; background mtime sync stays at 1-2 to leave CPU and disk for
/// browsing and thumbnail generation.
pub(crate) fn parse_worker_count(interactive: bool) -> usize {
    let cores = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get);
    if interactive {
        // Manual imports should use the machine's cores instead of stopping at
        // 4 workers on 12th-gen+ hybrid CPUs (6P+8E / 20 threads).
        cores.clamp(1, 8)
    } else {
        cores.clamp(1, 2)
    }
}

#[derive(Debug)]
pub(crate) struct PipelineOutput<T> {
    #[allow(dead_code)]
    pub index: usize,
    pub job: T,
    pub result: Result<AFile, String>,
}

/// Parse `jobs` concurrently with at most `workers` threads. Results keep the
/// original input index; a failed job does not affect other jobs. Once `cancel`
/// becomes true no new job starts and results finishing after cancellation are
/// dropped (already returned results are for earlier jobs only).
pub(crate) fn run_parse_pipeline<T, F>(
    jobs: Vec<T>,
    workers: usize,
    parse: F,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Vec<PipelineOutput<T>>
where
    T: Clone + Send + Sync,
    F: Fn(&T) -> Result<AFile, String> + Sync,
{
    let len = jobs.len();
    if len == 0 {
        return Vec::new();
    }
    let worker_count = workers.max(1).min(len);
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<AFile, String>>>> =
        Mutex::new((0..len).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| loop {
                if cancel() {
                    break;
                }
                let index = next.fetch_add(1, Ordering::SeqCst);
                if index >= len {
                    break;
                }
                if cancel() {
                    break;
                }
                let result = parse(&jobs[index]);
                if cancel() {
                    // A job that finished after cancellation must not be
                    // written into the catalog.
                    break;
                }
                if let Ok(mut slots) = results.lock() {
                    slots[index] = Some(result);
                }
            });
        }
    });
    let slots = results.into_inner().unwrap_or_else(|e| e.into_inner());
    slots
        .into_iter()
        .enumerate()
        .filter_map(|(index, result)| {
            result.map(|result| PipelineOutput {
                index,
                job: jobs[index].clone(),
                result,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::t_utils;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    fn fake_file(folder_id: i64, path: &str) -> AFile {
        AFile {
            folder_id,
            name: t_utils::get_file_name(path),
            file_path: Some(path.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn worker_count_is_bounded_for_interactive_and_background() {
        assert!((1..=8).contains(&parse_worker_count(true)));
        assert!((1..=2).contains(&parse_worker_count(false)));
        let pipeline = ScanPipeline::new(false);
        assert!((1..=2).contains(&pipeline.workers));
        assert!(pipeline.batch_size > 0);
    }

    #[test]
    fn pipeline_bounds_concurrency_and_keeps_indexed_results() {
        let active = AtomicUsize::new(0);
        let max_active = AtomicUsize::new(0);
        let jobs: Vec<usize> = (0..12).collect();
        let jobs_for_parse = jobs.clone();
        let outputs = run_parse_pipeline(
            jobs,
            3,
            |&index| {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                max_active.fetch_max(current, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(5));
                active.fetch_sub(1, Ordering::SeqCst);
                if index == 4 {
                    Err("bad file".to_string())
                } else {
                    Ok(fake_file(1, &format!("C:/photos/{}.jpg", jobs_for_parse[index])))
                }
            },
            &|| false,
        );
        assert!(max_active.load(Ordering::SeqCst) <= 3);
        assert_eq!(outputs.len(), 12);
        assert!(outputs.windows(2).all(|pair| pair[0].index < pair[1].index));
        assert!(outputs[4].result.is_err());
        assert!(outputs[0].result.is_ok());
    }

    #[test]
    fn cancellation_stops_new_jobs_and_drops_late_results() {
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started = Arc::new(AtomicUsize::new(0));
        let jobs: Vec<usize> = (0..20).collect();
        let cancel_flag = cancelled.clone();
        let started_count = started.clone();
        let outputs = run_parse_pipeline(
            jobs,
            2,
            |&index| {
                let seen = started_count.fetch_add(1, Ordering::SeqCst) + 1;
                if seen == 4 {
                    cancel_flag.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
                Ok(fake_file(1, &format!("C:/photos/{index}.jpg")))
            },
            &move || cancelled.load(Ordering::SeqCst),
        );
        assert!(started.load(Ordering::SeqCst) <= 6, "too many jobs started after cancel");
        assert!(outputs.len() < 20);
    }
}
