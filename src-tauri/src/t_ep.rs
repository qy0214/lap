//! Execution-provider selection (M1).
//!
//! Inference provider choice is *not* decided by timings alone: a provider can
//! register and then silently run on CPU (DirectML does exactly that here), or
//! crash the process on session creation. So every provider is probed in a
//! **child process** (`Lap.exe ep-probe ...`) and the result is what the parent
//! trusts:
//!
//! * child exit code 0 and `ok: true` → provider really created a session,
//! * non-zero exit (including 0xC0000005 access violations) → unusable,
//! * timeout → unusable.
//!
//! The decision is cached in `<app data>/ep_decision.json` and surfaced in the
//! settings UI so the user sees what actually runs.

// The probe/decision helpers below are the scaffolding for the settings UI
// milestone; the running app still picks a provider through `t_face::probe_provider`.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

/// Inference execution provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EpKind {
    Cpu,
    DirectMl,
    /// NVIDIA CUDA (accelerator pack: CUDA 12.4 runtime + cuDNN 9).
    Cuda,
}

impl EpKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "cpu" => Some(Self::Cpu),
            "directml" | "dml" | "gpu" => Some(Self::DirectMl),
            "cuda" | "nvidia" => Some(Self::Cuda),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::DirectMl => "directml",
            Self::Cuda => "cuda",
        }
    }
}

/// One provider probe result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpProbe {
    pub ep: EpKind,
    pub device: Option<i32>,
    pub adapter: Option<String>,
    pub latency_ms: Option<f64>,
    pub ok: bool,
    pub reason: Option<String>,
}

/// Result of selecting a provider for this run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpDecision {
    /// What the user asked for (`auto`, `cpu`, `directml`, `cuda`).
    pub requested: String,
    /// What is actually used.
    pub effective: EpKind,
    pub device: Option<i32>,
    pub adapter: Option<String>,
    /// Every probe that was attempted, for the settings page / bug reports.
    pub probes: Vec<EpProbe>,
    /// Unix millis of the decision, so it is not recomputed on every run.
    pub decided_at: u64,
}

fn decision_path() -> Option<PathBuf> {
    crate::t_config::get_app_data_dir()
        .ok()
        .map(|dir| dir.join("ep_decision.json"))
}

pub fn load_cached_decision() -> Option<EpDecision> {
    let path = decision_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn store_decision(decision: &EpDecision) {
    let Some(path) = decision_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(decision) {
        let _ = std::fs::write(path, text);
    }
}

/// Run one provider probe in a child process.
///
/// The child is the same executable with the hidden `ep-probe` sub-command, so
/// a crashing provider (DirectML has done that here) cannot take the app down.
pub fn probe_in_child(ep: EpKind, device: Option<i32>, timeout: Duration) -> EpProbe {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap_or_default());
    command
        .arg("ep-probe")
        .arg("--ep")
        .arg(ep.as_str())
        .arg("--json");
    if let Some(device) = device {
        command.arg("--device").arg(device.to_string());
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped());

    let started = std::time::Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return EpProbe {
                ep,
                device,
                adapter: None,
                latency_ms: None,
                ok: false,
                reason: Some(format!("failed to spawn probe: {error}")),
            };
        }
    };

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                // The child prints one JSON line with the measured inference time;
                // process wall time includes startup and model loading and must
                // not be compared against CPU latency.
                let mut stdout = String::new();
                if let Some(mut pipe) = child.stdout.take() {
                    let _ = pipe.read_to_string(&mut stdout);
                }
                let parsed: Option<serde_json::Value> = stdout
                    .lines()
                    .rev()
                    .find_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok());
                let reported_ok = parsed
                    .as_ref()
                    .and_then(|value| value.get("ok"))
                    .and_then(serde_json::Value::as_bool);
                let ok = status.success() && reported_ok.unwrap_or(true);
                let latency_ms = parsed
                    .as_ref()
                    .and_then(|value| value.get("latency_ms"))
                    .and_then(serde_json::Value::as_f64)
                    .or(Some(elapsed));
                let reason = if ok {
                    None
                } else {
                    parsed
                        .as_ref()
                        .and_then(|value| value.get("reason"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            Some(match status.code() {
                                Some(code) => format!("probe exited with code {code:#x}"),
                                None => "probe terminated abnormally".to_string(),
                            })
                        })
                };
                return EpProbe {
                    ep,
                    device,
                    adapter: None,
                    latency_ms,
                    ok,
                    reason,
                };
            }
            Ok(None) => {
                if started.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return EpProbe {
                        ep,
                        device,
                        adapter: None,
                        latency_ms: None,
                        ok: false,
                        reason: Some("probe timed out".to_string()),
                    };
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                return EpProbe {
                    ep,
                    device,
                    adapter: None,
                    latency_ms: None,
                    ok: false,
                    reason: Some(format!("failed to poll probe: {error}")),
                };
            }
        }
    }
}

/// Provider attempt order for a requested setting (pure, unit-tested).
pub fn plan_for(requested: &str) -> Vec<EpKind> {
    match EpKind::parse(requested) {
        Some(EpKind::Cpu) => vec![EpKind::Cpu],
        Some(kind) => vec![kind, EpKind::Cpu],
        None => vec![EpKind::Cuda, EpKind::DirectMl, EpKind::Cpu],
    }
}

/// A GPU provider only counts as usable when it is *faster* than the CPU path.
///
/// Session creation and a successful run are not proof of GPU execution:
/// DirectML on this host registers, runs, and reports the same latency as the
/// CPU because the work happens on the CPU. Requiring a real margin removes that
/// false positive.
pub(crate) fn is_worthwhile(gpu_ms: Option<f64>, cpu_ms: Option<f64>) -> bool {
    match (gpu_ms, cpu_ms) {
        (Some(gpu), Some(cpu)) if cpu > 0.0 => gpu <= cpu * 0.8,
        _ => false,
    }
}

/// Decide which provider to use for this machine.
///
/// `requested` comes from the settings (`auto` / `cpu` / `directml` / `cuda`).
/// A forced choice is still probed: if it cannot create a session we fall back
/// to CPU and record why, instead of crashing during indexing.
pub fn decide(requested: &str) -> EpDecision {
    let requested_norm = requested.trim().to_ascii_lowercase();
    let decided_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);

    let _forced = EpKind::parse(&requested_norm);
    let plan = plan_for(&requested_norm);

    // CPU baseline first: a GPU provider must beat it, not merely register.
    let cpu_probe = probe_in_child(EpKind::Cpu, None, Duration::from_secs(60));
    let cpu_ms = cpu_probe.latency_ms;

    let mut probes = vec![cpu_probe];
    let mut chosen = EpKind::Cpu;
    let mut device = None;
    for kind in plan.iter().copied() {
        if kind == EpKind::Cpu {
            break;
        }
        // GPU probes: device 0 first, then 1 (adapter order is not stable).
        // A device is accepted only when it really beats the CPU baseline.
        let mut accepted = None;
        for candidate in [Some(0), Some(1)] {
            let mut probe = probe_in_child(kind, candidate, Duration::from_secs(45));
            if probe.ok && !is_worthwhile(probe.latency_ms, cpu_ms) {
                probe.ok = false;
                probe.reason = Some(match (probe.latency_ms, cpu_ms) {
                    (Some(gpu), Some(cpu)) => format!(
                        "no speedup over CPU ({gpu:.1} ms vs {cpu:.1} ms)"
                    ),
                    _ => "no measurable speedup over CPU".to_string(),
                });
            }
            let ok = probe.ok;
            probes.push(probe);
            if ok {
                accepted = candidate;
                break;
            }
        }
        if accepted.is_some() {
            chosen = kind;
            device = accepted;
            break;
        }
    }

    EpDecision {
        requested: requested_norm,
        effective: chosen,
        device,
        adapter: None,
        probes,
        decided_at,
    }
}

#[cfg(test)]
mod tests {
    use super::{EpKind, plan_for};

    #[test]
    fn auto_tries_cuda_then_directml_then_cpu() {
        assert_eq!(
            plan_for("auto"),
            vec![EpKind::Cuda, EpKind::DirectMl, EpKind::Cpu]
        );
        // Anything unknown means "auto".
        assert_eq!(
            plan_for("nonsense"),
            vec![EpKind::Cuda, EpKind::DirectMl, EpKind::Cpu]
        );
    }

    #[test]
    fn forced_provider_still_falls_back_to_cpu() {
        assert_eq!(plan_for("cuda"), vec![EpKind::Cuda, EpKind::Cpu]);
        assert_eq!(plan_for("directml"), vec![EpKind::DirectMl, EpKind::Cpu]);
        // CPU only.
        assert_eq!(plan_for("cpu"), vec![EpKind::Cpu]);
    }

    #[test]
    fn provider_names_parse_both_ways() {
        for (text, kind) in [
            ("cpu", EpKind::Cpu),
            ("directml", EpKind::DirectMl),
            ("dml", EpKind::DirectMl),
            ("gpu", EpKind::DirectMl),
            ("cuda", EpKind::Cuda),
            ("nvidia", EpKind::Cuda),
        ] {
            assert_eq!(EpKind::parse(text), Some(kind), "parse {text}");
        }
        assert_eq!(EpKind::Cuda.as_str(), "cuda");
        assert_eq!(EpKind::parse("metal"), None);
    }
}
#[cfg(test)]
mod speedup_tests {
    use super::is_worthwhile;

    #[test]
    fn gpu_must_beat_cpu_by_a_margin() {
        // 20% faster is enough.
        assert!(is_worthwhile(Some(80.0), Some(100.0)));
        // Same speed as CPU (the DirectML false positive) is rejected.
        assert!(!is_worthwhile(Some(100.0), Some(100.0)));
        assert!(!is_worthwhile(Some(119.0), Some(100.0)));
        // Marginal wins are rejected too.
        assert!(!is_worthwhile(Some(95.0), Some(100.0)));
        // Missing measurements never qualify.
        assert!(!is_worthwhile(None, Some(100.0)));
        assert!(!is_worthwhile(Some(10.0), None));
        assert!(!is_worthwhile(Some(10.0), Some(0.0)));
    }
}