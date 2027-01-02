//! Cross-request batching for the CLIP vision encoder.
//!
//! Image-search indexing drives one `generate_embedding` call per file, and each
//! call used to take the engine mutex, preprocess one image and run the vision
//! tower for a batch of one. That serialises every request on a single lock and
//! pays the per-run overhead N times.
//!
//! This module implements leader/follower coalescing: the first caller that finds
//! the queue empty becomes the *leader* and drains up to `batch_size()` pending
//! images into a single forward pass; the others simply park until their own
//! result is published. No extra thread, no polling, and the public shape of the
//! command stays one-embedding-per-call.
//!
//! Correctness notes:
//! * queue mutation and leader hand-off happen under the same mutex, so a job
//!   pushed while the leader is exiting is always picked up by somebody;
//! * results are published before the follower is notified, and `take()` makes
//!   the hand-off single-shot;
//! * the leader never holds the engine lock while waiting for company.

use crate::t_ai::AiState;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use tauri::{AppHandle, Manager};

/// Upper bound on images per forward pass on the CPU path: keeps the peak
/// activation memory of the quantised CLIP tower modest (~40MB) while amortising
/// the run overhead. On the CUDA/DirectML path the device has ample headroom and
/// a wide batch is what keeps the GPU busy instead of paying launch overhead per
/// image.
const DEFAULT_CPU_BATCH: usize = 8;
const DEFAULT_GPU_BATCH: usize = 32;
/// How long the leader waits for company before running a short batch anyway.
/// A slightly wider window on GPU lets concurrent embedding workers fill a
/// full forward pass.
const CPU_WINDOW: std::time::Duration = std::time::Duration::from_millis(3);
const GPU_WINDOW: std::time::Duration = std::time::Duration::from_millis(6);

pub fn gpu_enabled() -> bool {
    crate::t_ai::ai_uses_gpu()
}

pub fn batch_size() -> usize {
    let default = if gpu_enabled() {
        DEFAULT_GPU_BATCH
    } else {
        DEFAULT_CPU_BATCH
    };
    std::env::var("LAP_AI_BATCH")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(default, |n| n.clamp(1, 64))
}

fn company_window() -> std::time::Duration {
    if gpu_enabled() { GPU_WINDOW } else { CPU_WINDOW }
}

struct Slot {
    result: Mutex<Option<Result<Vec<f32>, String>>>,
    ready: Condvar,
}

impl Slot {
    fn new() -> Self {
        Self {
            result: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    fn publish(&self, value: Result<Vec<f32>, String>) {
        if let Ok(mut guard) = self.result.lock() {
            *guard = Some(value);
        }
        self.ready.notify_all();
    }

    fn wait(&self) -> Result<Vec<f32>, String> {
        let mut guard = match self.result.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        loop {
            if let Some(value) = guard.take() {
                return value;
            }
            guard = match self.ready.wait(guard) {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
        }
    }
}

struct Job {
    bytes: Vec<u8>,
    slot: Arc<Slot>,
}

static QUEUE: LazyLock<(Mutex<Vec<Job>>, Condvar)> =
    LazyLock::new(|| (Mutex::new(Vec::new()), Condvar::new()));

fn queue() -> &'static Mutex<Vec<Job>> {
    &QUEUE.0
}

/// Wake a leader that is waiting for company.
fn wake() {
    QUEUE.1.notify_all();
}
static LEADER_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Encode one image, coalescing with concurrently queued images.
pub fn encode_image_from_bytes(app: &AppHandle, bytes: Vec<u8>) -> Result<Vec<f32>, String> {
    let slot = Arc::new(Slot::new());
    let became_leader = {
        let mut guard = match queue().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.push(Job {
            bytes,
            slot: Arc::clone(&slot),
        });
        // Claiming leadership under the queue lock is what makes the hand-off
        // safe: a pusher that arrives while the leader is exiting either sees
        // LEADER_ACTIVE = false here, or its job is already queued and the leader
        // will pick it up in its final drain.
        let claim = LEADER_ACTIVE
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok();
        drop(guard);
        wake();
        claim
    };
    if became_leader {
        drain_as_leader(app);
    }
    slot.wait()
}

fn take_batch(wait_for_company: bool) -> Vec<Job> {
    let limit = batch_size();
    let deadline = std::time::Instant::now() + company_window();
    let mut queue = match queue().lock() {
        Ok(queue) => queue,
        Err(poisoned) => poisoned.into_inner(),
    };
    if wait_for_company && queue.len() < limit {
        // Short, bounded wait: under a busy index this fills instantly, and for a
        // one-off request it costs 3ms instead of stalling the caller.
        while queue.len() < limit {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let (next, timeout) = match QUEUE.1.wait_timeout(queue, deadline - now) {
                Ok(pair) => pair,
                Err(poisoned) => poisoned.into_inner(),
            };
            queue = next;
            if timeout.timed_out() {
                break;
            }
        }
    }
    let take = queue.len().min(limit);
    queue.drain(0..take).collect()
}

fn drain_as_leader(app: &AppHandle) {
    let mut first = true;
    loop {
        let jobs = take_batch(first);
        first = false;
        if jobs.is_empty() {
            // Claiming/releasing under the queue lock is what makes the
            // hand-off safe: a pusher either sees LEADER_ACTIVE = false and
            // becomes the next leader, or its job is already in the queue we
            // are about to check again.
            let mut queue = match queue().lock() {
                Ok(queue) => queue,
                Err(poisoned) => poisoned.into_inner(),
            };
            if queue.is_empty() {
                LEADER_ACTIVE.store(false, std::sync::atomic::Ordering::Release);
                return;
            }
            let take = queue.len().min(batch_size());
            let remaining: Vec<Job> = queue.drain(0..take).collect();
            drop(queue);
            run_batch(app, remaining);
            continue;
        }
        run_batch(app, jobs);
    }
}

/// Encode a caller-supplied batch in one vision-model forward pass.
///
/// Used by the scene-clustering backfill, which already owns a full batch of
/// thumbnails: going through the leader/follower coalescer would add a 3–6ms
/// wait and a queue round-trip for every batch.
pub fn encode_images_from_bytes_batch(
    app: &AppHandle,
    items: &[Vec<u8>],
) -> Vec<Result<Vec<f32>, String>> {
    if items.is_empty() {
        return Vec::new();
    }
    let state = app.state::<AiState>();
    let mut engine = match state.0.lock() {
        Ok(engine) => engine,
        Err(poisoned) => poisoned.into_inner(),
    };
    engine.encode_images_from_bytes_batch(items)
}

fn run_batch(app: &AppHandle, jobs: Vec<Job>) {
    if jobs.is_empty() {
        return;
    }
    let payloads: Vec<Vec<u8>> = jobs.iter().map(|job| job.bytes.clone()).collect();
    let results = encode_images_from_bytes_batch(app, &payloads);
    for (job, result) in jobs.into_iter().zip(results) {
        job.slot.publish(result);
    }
}

/// Kept for tests and diagnostics: how many jobs are waiting right now.
#[allow(dead_code)]
pub fn pending() -> usize {
    match queue().lock() {
        Ok(queue) => queue.len(),
        Err(poisoned) => poisoned.into_inner().len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_size_is_clamped() {
        // SAFETY: single-threaded test that restores the variable immediately.
        unsafe { std::env::set_var("LAP_AI_BATCH", "999") };
        assert_eq!(batch_size(), 64);
        unsafe { std::env::set_var("LAP_AI_BATCH", "0") };
        assert_eq!(batch_size(), 1);
        unsafe { std::env::remove_var("LAP_AI_BATCH") };
        assert!((1..=64).contains(&batch_size()));
    }

    #[test]
    fn slot_publishes_a_single_value() {
        let slot = Slot::new();
        slot.publish(Ok(vec![0.5, 0.25]));
        assert_eq!(slot.wait().unwrap(), vec![0.5, 0.25]);
    }

    #[test]
    fn jobs_are_drained_in_order() {
        let jobs: Vec<Job> = (0..3)
            .map(|i| Job {
                bytes: vec![i as u8],
                slot: Arc::new(Slot::new()),
            })
            .collect();
        {
            let mut queue = queue().lock().unwrap();
            queue.clear();
            queue.extend(jobs);
        }
        let taken = take_batch(false);
        assert!(!taken.is_empty());
        assert_eq!(taken[0].bytes, vec![0u8]);
        queue().lock().unwrap().clear();
    }
}
