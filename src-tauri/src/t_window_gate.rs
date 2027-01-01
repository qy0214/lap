//! Window visibility gate (OPT-G5).
//!
//! Emits for hidden/minimized windows are pure CPU and IPC waste: JSON is
//! serialized and pushed into a WebView2 that is not painting anything. This
//! module keeps a lightweight view of which window labels are visible so the
//! progress coalescer can suppress non-terminal events while the app is in the
//! background. Terminal events are always delivered so UI state never sticks
//! at "running".
//!
//! `LAP_VISIBILITY_GATE=0` restores unconditional delivery.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use tauri::{AppHandle, Manager, Window, WindowEvent, WebviewWindow};

static ENABLED: LazyLock<bool> = LazyLock::new(|| {
    std::env::var("LAP_VISIBILITY_GATE").map_or(true, |value| {
        !matches!(value.to_ascii_lowercase().as_str(), "0" | "false" | "off")
    })
});
static VISIBLE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static OBSERVED: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    *ENABLED
}

fn visible_and_unminimized(visible: bool, minimized: bool) -> bool {
    visible && !minimized
}

fn window_is_visible(window: &Window) -> bool {
    visible_and_unminimized(window.is_visible().unwrap_or(true), window.is_minimized().unwrap_or(false))
}

fn webview_is_visible(window: &WebviewWindow) -> bool {
    visible_and_unminimized(window.is_visible().unwrap_or(true), window.is_minimized().unwrap_or(false))
}

pub fn set_visible(label: &str, visible: bool) {
    OBSERVED.store(true, Ordering::Release);
    if let Ok(mut windows) = VISIBLE.lock() {
        if visible {
            windows.insert(label.to_string());
        } else {
            windows.remove(label);
        }
    }
}

pub fn remove_window(label: &str) {
    OBSERVED.store(true, Ordering::Release);
    if let Ok(mut windows) = VISIBLE.lock() {
        windows.remove(label);
    }
}

/// True when any window is visible, or when no visibility event has been
/// observed yet (startup must not suppress its own progress).
pub fn any_window_visible() -> bool {
    if !*ENABLED || !OBSERVED.load(Ordering::Acquire) {
        return true;
    }
    VISIBLE.lock().map_or(true, |windows| !windows.is_empty())
}

pub fn visible_window_count() -> usize {
    VISIBLE.lock().map_or(0, |windows| windows.len())
}

pub fn sync_from_app(app: &AppHandle) {
    if !*ENABLED {
        return;
    }
    for (label, window) in app.webview_windows() {
        set_visible(&label, webview_is_visible(&window));
    }
}

pub fn handle_window_event(window: &Window, event: &WindowEvent) {
    if !*ENABLED {
        return;
    }
    match event {
        WindowEvent::Resized(_) | WindowEvent::Moved(_) => {
            set_visible(window.label(), window_is_visible(window));
        }
        WindowEvent::Focused(focused) => {
            if *focused {
                set_visible(window.label(), true);
            } else {
                set_visible(window.label(), window_is_visible(window));
            }
        }
        WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed => {
            remove_window(window.label());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_windows_gate_progress_and_terminal_is_unconditional() {
        // Before any visibility observation the gate must not suppress startup.
        if !OBSERVED.load(Ordering::Acquire) {
            assert!(any_window_visible());
        }
        set_visible("main", false);
        assert!(!any_window_visible());
        set_visible("settings", true);
        assert!(any_window_visible());
        set_visible("settings", false);
        assert!(!any_window_visible());
        remove_window("settings");
        assert!(!any_window_visible());
        // Terminal emission is decided by the coalescer, not by this gate.
        assert!(crate::t_progress_coalescer::should_emit(
            std::time::Duration::ZERO,
            1,
            2,
            false,
            0.0,
            true,
            100,
            !any_window_visible(),
        ));
        // Restore the default so other tests are not affected.
        set_visible("main", true);
        assert!(any_window_visible());
    }
}
