//! Minimal file logger for paths that "should never fail".
//!
//! The app had no logging facility at all: cache updates and thumbnail evictions
//! discarded their `Result` with `let _ =`, so a failure was invisible. This
//! module writes one timestamped line to `<LOCALAPPDATA>/com.julyx10.lap/lap.log`
//! (same directory the scan timing log uses) and mirrors it to stderr for
//! `tauri dev`. It is deliberately small: no log crate, no filtering, one file
//! rotated once at 2 MiB.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FILE_NAME: &str = "lap.log";
const MAX_BYTES: u64 = 2 * 1024 * 1024;

static WRITE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(not(test))]
fn log_path() -> PathBuf {
    std::env::var("LOCALAPPDATA").map_or_else(|_| PathBuf::from(FILE_NAME), |base| PathBuf::from(base).join("com.julyx10.lap").join(FILE_NAME))
}

#[cfg(test)]
fn log_path() -> PathBuf {
    crate::t_config::test_runtime_root().join(FILE_NAME)
}

fn rotate_if_needed(path: &Path) {
    let too_large = std::fs::metadata(path)
        .is_ok_and(|meta| meta.len() > MAX_BYTES);
    if too_large {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
}

pub(crate) fn write_line(level: &str, message: std::fmt::Arguments<'_>) {
    let stamp = chrono::Local::now().format("%m-%d %H:%M:%S%.3f");
    let line = format!("[{stamp}] {level} {message}");
    eprintln!("{line}");
    let Ok(_guard) = WRITE_LOCK.lock() else {
        return;
    };
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    rotate_if_needed(&path);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(file, "{line}");
    }
}

macro_rules! lap_info {
    ($($arg:tt)*) => {
        $crate::t_log::write_line("INFO", format_args!($($arg)*))
    };
}

macro_rules! lap_warn {
    ($($arg:tt)*) => {
        $crate::t_log::write_line("WARN", format_args!($($arg)*))
    };
}

pub(crate) use lap_info;
pub(crate) use lap_warn;

#[cfg(test)]
mod tests {
    use super::{MAX_BYTES, rotate_if_needed};

    #[test]
    fn an_oversized_log_is_moved_aside_and_a_small_one_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("lap-log-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lap.log");

        std::fs::write(&path, b"small").unwrap();
        rotate_if_needed(&path);
        assert!(path.exists());
        assert!(!dir.join("lap.log.1").exists());

        // Sparse file: reaches the size threshold without allocating 2 MiB.
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        rotate_if_needed(&path);
        assert!(!path.exists());
        assert!(dir.join("lap.log.1").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
