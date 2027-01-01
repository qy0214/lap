//! Runtime performance diagnostics (OPT-G10).
//!
//! Lightweight, always-registered snapshot of the counters that govern the
//! perceived responsiveness of the app: coalesced progress events, thumbnail
//! queue depth, WAL checkpoints, foreground query activity and window
//! visibility. `LAP_PERF=0` disables collection (returns `enabled: false`)
//! without changing any command signature.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfSnapshot {
    enabled: bool,
    progress_emits: u64,
    progress_suppressed: u64,
    thumb_queue_depth: usize,
    thumb_retries: u64,
    thumb_workers: usize,
    thumb_heavy_in_flight: usize,
    embedding_budget: usize,
    wal_bytes: u64,
    wal_paused_deferrals: u64,
    background_writes_paused: bool,
    checkpoint_busy_events: u64,
    catalog_revision: u64,
    foreground_query_active: bool,
    visible_windows: usize,
    visibility_gate_enabled: bool,
    startup_stages: Vec<String>,
}

#[tauri::command]
pub fn get_perf_snapshot() -> PerfSnapshot {
    let enabled = !std::env::var("LAP_PERF")
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "0" | "false" | "off"))
        .unwrap_or(false);
    PerfSnapshot {
        enabled,
        progress_emits: crate::t_progress_coalescer::emit_count(),
        progress_suppressed: crate::t_progress_coalescer::suppressed_count(),
        thumb_queue_depth: crate::t_thumb_queue::queue_depth(),
        thumb_retries: crate::t_thumb_queue::retry_count(),
        thumb_workers: crate::t_thumb_queue::worker_count(),
        thumb_heavy_in_flight: crate::t_thumb_queue::heavy_in_flight(),
        embedding_budget: crate::t_embed_queue::embedding_budget(),
        wal_bytes: crate::t_sqlite::wal_size_bytes(),
        wal_paused_deferrals: crate::t_thumb_queue::WAL_PAUSED_DEFERRALS
            .load(std::sync::atomic::Ordering::Relaxed),
        background_writes_paused: crate::t_sqlite::background_writes_paused(),
        checkpoint_busy_events: crate::t_sqlite::checkpoint_busy_events(),
        catalog_revision: crate::t_sqlite::catalog_revision(),
        foreground_query_active: crate::t_query_timing::foreground_query_active(),
        visible_windows: crate::t_window_gate::visible_window_count(),
        visibility_gate_enabled: crate::t_window_gate::enabled(),
        startup_stages: crate::t_startup::stage_timings(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_is_serializable_with_stable_camel_case_keys() {
        let snapshot = get_perf_snapshot();
        let value = serde_json::to_value(&snapshot).unwrap();
        for key in [
            "enabled",
            "progressEmits",
            "progressSuppressed",
            "thumbQueueDepth",
            "walBytes",
            "visibilityGateEnabled",
        ] {
            assert!(value.get(key).is_some(), "missing {key}");
        }
    }
}
