//! Progress event coalescer (OPT-G1).
//!
//! On Windows/WebView2 every `emit` with a distinct payload injects a script
//! that stays in the JS heap until GC; a 100k-file scan with uncapped progress
//! emits can pin hundreds of megabytes and produce long tasks on the UI thread.
//! This module collapses per-file progress to at most one event per 100ms (or
//! a >= 2% progress step), while guaranteeing that terminal events, phase
//! changes and error states are always delivered.
//!
//! `LAP_PROGRESS_THROTTLE_MS=0` disables coalescing entirely. The coalescer
//! holds no scan state: rolling it back only touches emit call sites.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tauri::{AppHandle, Emitter};

const DEFAULT_THROTTLE_MS: u64 = 100;
/// A step of 2% or more is immediately visible to the user, so deliver it.
const MIN_PROGRESS_STEP_PCT: f64 = 2.0;

static THROTTLE_MS: LazyLock<u64> = LazyLock::new(|| {
    std::env::var("LAP_PROGRESS_THROTTLE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_THROTTLE_MS)
});

#[derive(Clone, Debug)]
struct Entry {
    last_emit: Instant,
    last_digest: u64,
    last_phase: String,
    last_progress_pct: Option<f64>,
}

#[derive(Default)]
struct CoalescerState {
    entries: HashMap<String, Entry>,
    emits: u64,
    suppressed: u64,
}

static STATE: LazyLock<Mutex<CoalescerState>> =
    LazyLock::new(|| Mutex::new(CoalescerState::default()));

pub fn emit_count() -> u64 {
    STATE.lock().map_or(0, |state| state.emits)
}

pub fn suppressed_count() -> u64 {
    STATE.lock().map_or(0, |state| state.suppressed)
}

#[cfg(test)]
pub fn reset_stats() {
    if let Ok(mut state) = STATE.lock() {
        state.emits = 0;
        state.suppressed = 0;
        state.entries.clear();
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn progress_pct(payload: &Value) -> Option<f64> {
    let current = payload.get("current")?.as_f64()?;
    let total = payload.get("total")?.as_f64()?;
    if total <= 0.0 {
        return None;
    }
    Some((current / total) * 100.0)
}

fn phase_of(payload: &Value) -> String {
    payload
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Pure emission policy; separated for deterministic regression tests.
pub(crate) fn should_emit(
    elapsed: Duration,
    last_digest: u64,
    digest: u64,
    phase_changed: bool,
    progress_delta_pct: f64,
    terminal: bool,
    throttle_ms: u64,
    hidden: bool,
) -> bool {
    if throttle_ms == 0 {
        return true;
    }
    // Terminal states and phase transitions must never be dropped: losing one
    // leaves the UI stuck in "scanning" forever.
    if terminal || phase_changed {
        return true;
    }
    // Hidden windows do not need intermediate progress at all.
    if hidden {
        return false;
    }
    if digest == last_digest {
        return false;
    }
    elapsed.as_millis() >= u128::from(throttle_ms)
        || progress_delta_pct >= MIN_PROGRESS_STEP_PCT
}

/// Emit a coalesced progress event. Returns true when the event was sent.
pub fn emit(app: &AppHandle, event: &str, scope: &str, payload: Value, terminal: bool) -> bool {
    let throttle_ms = *THROTTLE_MS;
    let hidden = !crate::t_window_gate::any_window_visible();
    let key = format!("{event}\u{1}{scope}");
    let digest = fnv1a64(payload.to_string().as_bytes());
    let phase = phase_of(&payload);

    let decision = {
        let mut state = match STATE.lock() {
            Ok(state) => state,
            Err(_) => {
                let _ = app.emit(event, payload);
                return true;
            }
        };
        let entry = state.entries.get(&key);
        let elapsed = entry.map_or(Duration::from_secs(3600), |entry| entry.last_emit.elapsed());
        let last_digest = entry.map_or(0, |entry| entry.last_digest);
        let phase_changed = entry.is_some_and(|entry| entry.last_phase != phase);
        let current_pct = progress_pct(&payload);
        let progress_delta_pct = match (entry.and_then(|entry| entry.last_progress_pct), current_pct) {
            (Some(previous_pct), Some(current_pct)) => (current_pct - previous_pct).max(0.0),
            _ => MIN_PROGRESS_STEP_PCT,
        };
        let send = should_emit(
            elapsed,
            last_digest,
            digest,
            phase_changed,
            progress_delta_pct,
            terminal,
            throttle_ms,
            hidden,
        );
        if send {
            state.emits += 1;
            state.entries.insert(
                key,
                Entry {
                    last_emit: Instant::now(),
                    last_digest: digest,
                    last_phase: phase,
                    last_progress_pct: current_pct,
                },
            );
        } else {
            state.suppressed += 1;
        }
        send
    };

    if decision {
        let _ = app.emit(event, payload);
    }
    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(current: u64, total: u64, running: bool) -> Value {
        serde_json::json!({
            "libraryId": "lib", "albumId": 1, "path": "D:/photos",
            "current": current, "total": total, "running": running,
        })
    }

    #[test]
    fn coalesces_burst_but_always_delivers_terminal() {
        reset_stats();
        let throttle = 100;
        let mut emitted = 0;
        let mut suppressed = 0;
        let mut last_digest = 0;
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        for current in 1..=1000 {
            let terminal = current == 1000;
            let value = payload(current, 1000, !terminal);
            let digest = fnv1a64(value.to_string().as_bytes());
            if should_emit(
                last_emit.elapsed(),
                last_digest,
                digest,
                false,
                0.0,
                terminal,
                throttle,
                false,
            ) {
                emitted += 1;
                last_digest = digest;
                last_emit = Instant::now();
            } else {
                suppressed += 1;
            }
        }
        assert!(emitted <= 2, "emitted={emitted}");
        assert!(suppressed >= 998, "suppressed={suppressed}");
    }

    #[test]
    fn terminal_and_phase_changes_bypass_throttle() {
        assert!(should_emit(
            Duration::ZERO,
            1,
            2,
            false,
            0.0,
            true,
            100,
            true
        ));
        assert!(should_emit(
            Duration::ZERO,
            1,
            2,
            true,
            0.0,
            false,
            100,
            false
        ));
    }

    #[test]
    fn hidden_window_suppresses_non_terminal_and_zero_flag_disables_gate() {
        assert!(!should_emit(
            Duration::from_secs(10),
            1,
            2,
            false,
            60.0,
            false,
            100,
            true
        ));
        assert!(should_emit(
            Duration::ZERO,
            1,
            2,
            false,
            0.0,
            false,
            0,
            true
        ));
    }
}
