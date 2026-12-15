//! Runtime ONNX Runtime loading (`ort/load-dynamic`).
//!
//! The app no longer links ONNX Runtime at build time. Instead it ships the CPU
//! runtime (`resources/ort/onnxruntime.dll`) and loads it at startup, which is
//! what makes the optional accelerator pack possible: when the pack installed a
//! CUDA-capable `onnxruntime.dll`, that library is loaded instead and the very
//! same binary can then host the CUDA execution provider.
//!
//! Resolution order (first existing file wins):
//!   1. `LAP_ORT_DLL` — explicit override for debugging;
//!   2. accelerator pack (`%LOCALAPPDATA%\com.julyx10.lap\ep\cuda\bin`);
//!   3. bundled CPU runtime next to the executable / in the resource dir;
//!   4. `CARGO_MANIFEST_DIR/resources/ort` so `cargo run` works from source.
//!
//! Every session builder calls [`ensure`] first, so the library is loaded before
//! ORT is touched. The result is cached: a failure stays a failure.

use std::path::PathBuf;
use std::sync::OnceLock;

static INIT: OnceLock<Result<LoadedLibrary, String>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct LoadedLibrary {
    pub path: PathBuf,
    /// True when the loaded library came from the accelerator pack (the CUDA
    /// build) rather than the CPU runtime shipped with the app.
    pub from_pack: bool,
}

/// Candidate locations for the bundled CPU runtime, most specific first.
fn bundled_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("resources").join("ort").join("onnxruntime.dll"));
            out.push(dir.join("ort").join("onnxruntime.dll"));
            out.push(dir.join("onnxruntime.dll"));
        }
    }
    out.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("ort")
            .join("onnxruntime.dll"),
    );
    out
}

pub fn bundled_path() -> Option<PathBuf> {
    bundled_candidates().into_iter().find(|p| p.is_file())
}

/// Ordered `(from_pack, path)` list, most preferred first.
pub fn candidates() -> Vec<(bool, PathBuf)> {
    let mut out = Vec::new();
    if let Ok(override_path) = std::env::var("LAP_ORT_DLL") {
        let path = PathBuf::from(override_path);
        if path.is_file() {
            out.push((crate::t_gpu_pack::bin_dir().is_some(), path));
        }
    }
    let bundled = bundled_path();
    out.extend(crate::t_gpu_pack::ort_library_candidates(
        bundled.as_deref(),
    ));
    out
}

fn load() -> Result<LoadedLibrary, String> {
    // CUDA dependencies (cudart/cublas/cudnn) must be resolvable before the GPU
    // runtime is mapped in, otherwise the DLL load fails with error 126.
    crate::t_gpu_pack::prepare_dll_search_path();
    let candidates = candidates();
    if candidates.is_empty() {
        return Err(
            "onnxruntime.dll not found: reinstall the app or set LAP_ORT_DLL".to_string(),
        );
    }
    let mut last_error = String::new();
    for (from_pack, path) in candidates {
        // `init_from` builds the environment eagerly; `commit` reports whether
        // ORT accepted it, so a broken DLL surfaces here instead of aborting.
        match ort::init_from(path.display().to_string()).commit() {
            Ok(true) => {
                return Ok(LoadedLibrary { path, from_pack });
            }
            Ok(false) => last_error = format!("{}: environment rejected", path.display()),
            Err(e) => last_error = format!("{}: {e}", path.display()),
        }
    }
    Err(format!("failed to load ONNX Runtime ({last_error})"))
}

/// Load (once) the runtime and report which library was used.
pub fn ensure() -> Result<LoadedLibrary, String> {
    INIT.get_or_init(load).clone()
}

/// Human readable description of the active runtime, for the settings page.
#[allow(dead_code)]
pub fn active_description() -> String {
    match ensure() {
        Ok(lib) => {
            let kind = if lib.from_pack {
                "accelerator pack"
            } else {
                "bundled CPU"
            };
            format!("{} ({kind})", lib.path.display())
        }
        Err(e) => format!("unavailable: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_ordered_and_existing() {
        let list = candidates();
        assert!(!list.is_empty(), "expected at least the bundled runtime");
        for (_, path) in &list {
            assert!(path.is_file(), "candidate is not a file: {}", path.display());
        }
    }

    #[test]
    fn ensure_loads_a_library_once() {
        let first = ensure();
        assert!(first.is_ok(), "ensure failed: {first:?}");
        let second = ensure();
        assert!(second.is_ok());
        assert_eq!(
            first.unwrap().path,
            second.unwrap().path,
            "ensure must be idempotent"
        );
    }
}
