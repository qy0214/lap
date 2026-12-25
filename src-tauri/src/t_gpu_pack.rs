//! Optional CUDA accelerator pack (M3).
//!
//! The installer and the portable build ship **nothing CUDA-related**: the pack
//! is downloaded on demand, from NVIDIA's official redistribution endpoints, and
//! verified against the SHA-256 that NVIDIA publishes in its own redist
//! manifest. That keeps the app small and avoids mirroring NVIDIA binaries
//! ourselves.
//!
//! Layout after install:
//! `<app data>/ep/cuda/{cuda,cudnn}/...` and `manifest.json` describing what was
//! installed (version, files, sha256) so the UI can show and remove it.

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// NVIDIA CUDA redist manifest, in preference order. `.com` is global, `.cn` is
/// NVIDIA's own China endpoint — the same publisher, so both are official.
const CUDA_REDIST_MANIFESTS: [&str; 2] = [
    "https://developer.download.nvidia.com/compute/cuda/redist/redistrib_12.4.1.json",
    "https://developer.download.nvidia.cn/compute/cuda/redist/redistrib_12.4.1.json",
];
const CUDA_REDIST_BASES: [&str; 2] = [
    "https://developer.download.nvidia.com/compute/cuda/redist/",
    "https://developer.download.nvidia.cn/compute/cuda/redist/",
];

const CUDNN_REDIST_MANIFESTS: [&str; 2] = [
    "https://developer.download.nvidia.com/compute/cudnn/redist/redistrib_9.5.1.json",
    "https://developer.download.nvidia.cn/compute/cudnn/redist/redistrib_9.5.1.json",
];
const CUDNN_REDIST_BASES: [&str; 2] = [
    "https://developer.download.nvidia.com/compute/cudnn/redist/",
    "https://developer.download.nvidia.cn/compute/cudnn/redist/",
];

/// ONNX Runtime GPU wheel on PyPI (published by Microsoft). The wheel is a zip
/// with the CUDA/DirectML onnxruntime DLLs plus `onnxruntime_providers_cuda.dll`,
/// which is what the CUDA execution provider needs at runtime.
///
/// Pinned to the ONNX Runtime minor version that `ort` wraps (1.22 for
/// ort 2.0.0-rc.10); a mismatch is rejected by onnxruntime at load time.
const ORT_GPU_PYPI_JSON: &str =
    "https://pypi.org/pypi/onnxruntime-gpu/1.22.0/json";
const ORT_GPU_MIRROR_JSON: &str =
    "https://pypi.tuna.tsinghua.edu.cn/pypi/onnxruntime-gpu/json";

/// Resolve the Windows x64 ONNX Runtime GPU wheel (url + sha256) from PyPI.
fn ort_gpu_wheel() -> Option<PackComponent> {
    for endpoint in [ORT_GPU_PYPI_JSON, ORT_GPU_MIRROR_JSON] {
        let Ok(body) = http_get(endpoint) else { continue };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) else {
            continue;
        };
        let files = json.get("urls").and_then(|v| v.as_array())?;
        let wheel = files.iter().find(|file| {
            let name = file
                .get("filename")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            name.contains("win_amd64") && name.ends_with(".whl")
        })?;
        let url = wheel.get("url")?.as_str()?.to_string();
        // PyPI exposes the hash as "sha256:<hex>".
        let digest = wheel
            .get("digests")
            .and_then(|d| d.get("sha256"))
            .and_then(|v| v.as_str())?
            .to_string();
        return Some(PackComponent {
            name: "onnxruntime-gpu".to_string(),
            version: "1.22.0".to_string(),
            url,
            sha256: digest,
            size: wheel.get("size").and_then(serde_json::Value::as_u64).unwrap_or(0),
        });
    }
    None
}

/// One downloadable archive from an official NVIDIA manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackComponent {
    pub name: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// Everything the pack needs, resolved from NVIDIA's manifests.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackPlan {
    pub cuda_version: String,
    pub cudnn_version: String,
    pub components: Vec<PackComponent>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPack {
    pub cuda_version: String,
    pub cudnn_version: String,
    pub path: String,
    pub total_bytes: u64,
    pub installed_at: u64,
}

fn pack_dir() -> Option<PathBuf> {
    crate::t_config::get_app_data_dir()
        .ok()
        .map(|dir| dir.join("ep").join("cuda"))
}

/// Shared HTTP agent for manifests and component downloads.
///
/// Explicit connect/read timeouts are required here: without them a server that
/// accepts the TCP connection but stalls mid-body (seen with PyPI's CDN here)
/// leaves the download stuck forever at 0%. With these timeouts the transfer is
/// interrupted and `download_component` resumes from the `.part` file.
fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(20))
        .timeout_write(std::time::Duration::from_secs(20))
        .user_agent(concat!("Lap/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn http_get(url: &str) -> Result<Vec<u8>, String> {
    let response = http_agent()
        .get(url)
        .call()
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    let mut body = Vec::new();
    response
        .into_reader()
        .read_to_end(&mut body)
        .map_err(|e| format!("read {url} failed: {e}"))?;
    Ok(body)
}

/// Read a component entry out of an NVIDIA redist manifest.
fn component_from(
    manifest: &serde_json::Value,
    key: &str,
    platform: &str,
    extra: Option<&str>,
) -> Option<PackComponent> {
    let entry = manifest.get(key)?;
    let version = entry.get("version")?.as_str()?.to_string();
    let platform_node = entry.get(platform)?;
    let target = match extra {
        Some(inner) => platform_node.get(inner)?,
        None => platform_node,
    };
    Some(PackComponent {
        name: key.to_string(),
        version,
        url: target.get("relative_path")?.as_str()?.to_string(),
        sha256: target.get("sha256")?.as_str()?.to_string(),
        size: target.get("size")?.as_str()?.parse().ok()?,
    })
}

/// Resolve the pack from NVIDIA's official manifests (first reachable host wins).
pub fn plan() -> Result<PackPlan, String> {
    let mut cuda_manifest = None;
    for url in CUDA_REDIST_MANIFESTS {
        if let Ok(body) = http_get(url) {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) {
                cuda_manifest = Some((url.to_string(), value));
                break;
            }
        }
    }
    let (cuda_source, cuda_manifest) =
        cuda_manifest.ok_or_else(|| "no reachable CUDA redist manifest".to_string())?;

    let mut cudnn_manifest = None;
    for url in CUDNN_REDIST_MANIFESTS {
        if let Ok(body) = http_get(url) {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) {
                cudnn_manifest = Some((url.to_string(), value));
                break;
            }
        }
    }
    let (cudnn_source, cudnn_manifest) =
        cudnn_manifest.ok_or_else(|| "no reachable cuDNN redist manifest".to_string())?;

    let cuda_base = if cuda_source.contains(".cn/") {
        CUDA_REDIST_BASES[1]
    } else {
        CUDA_REDIST_BASES[0]
    };
    let cudnn_base = if cudnn_source.contains(".cn/") {
        CUDNN_REDIST_BASES[1]
    } else {
        CUDNN_REDIST_BASES[0]
    };

    // Runtime + cuBLAS (contains cublasLt) + cuFFT + cuDNN 9 for CUDA 12.
    // cuFFT is loaded dynamically by onnxruntime_providers_cuda.dll; without it
    // the provider fails to load (the session then has no CUDA EP).
    let mut components = Vec::new();
    for (manifest, key, extra, base) in [
        (&cuda_manifest, "cuda_cudart", None, cuda_base),
        (&cuda_manifest, "libcublas", None, cuda_base),
        (&cuda_manifest, "libcufft", None, cuda_base),
        (&cudnn_manifest, "cudnn", Some("cuda12"), cudnn_base),
    ] {
        let component = component_from(manifest, key, "windows-x86_64", extra)
            .ok_or_else(|| format!("{key} missing windows-x86_64 entry"))?;
        components.push(PackComponent {
            url: format!("{base}{}", component.url),
            ..component
        });
    }

    // ONNX Runtime GPU build: the CUDA provider library lives here.
    if let Some(ort_wheel) = ort_gpu_wheel() {
        components.push(ort_wheel);
    }

    let total_bytes = components.iter().map(|c| c.size).sum();
    let cuda_version = cuda_manifest
        .get("release_label")
        .and_then(|v| v.as_str())
        .unwrap_or("12.4")
        .to_string();
    let cudnn_version = cudnn_manifest
        .get("release_label")
        .and_then(|v| v.as_str())
        .unwrap_or("9.5")
        .to_string();

    Ok(PackPlan {
        cuda_version,
        cudnn_version,
        components,
        total_bytes,
    })
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// How many bytes to skip when resuming: a partial file is reused only when it
/// is smaller than the expected size, otherwise the download restarts.
fn resume_offset(partial_len: u64, expected: u64) -> u64 {
    if expected > 0 && partial_len >= expected {
        0
    } else {
        partial_len
    }
}

/// Download one archive with HTTP Range resume, then verify its SHA-256.
///
/// Interrupted downloads keep a `<name>.part` file next to the cache; the next
/// attempt continues from its length instead of starting over (the pack is over
/// 1 GB). A server that ignores `Range` (HTTP 200) restarts cleanly.
pub fn download_component<F: FnMut(u64, u64)>(
    component: &PackComponent,
    cache_dir: &Path,
    mut progress: F,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let file_name = component
        .url
        .rsplit('/')
        .next()
        .ok_or_else(|| "bad component url".to_string())?;
    let target = cache_dir.join(file_name);
    let partial = cache_dir.join(format!("{file_name}.part"));

    if target.exists() {
        if let Ok(hash) = sha256_file(&target) {
            if hash.eq_ignore_ascii_case(&component.sha256) {
                progress(component.size, component.size);
                return Ok(target);
            }
        }
        let _ = std::fs::remove_file(&target);
    }

    const MAX_ATTEMPTS: usize = 4;
    let agent = http_agent();
    for attempt in 1..=MAX_ATTEMPTS {
        let partial_len = std::fs::metadata(&partial).map_or(0, |m| m.len());
        let offset = resume_offset(partial_len, component.size);
        if offset == 0 && partial_len > 0 {
            let _ = std::fs::remove_file(&partial);
        }

        let mut request = agent.get(&component.url);
        if offset > 0 {
            request = request.set("Range", &format!("bytes={offset}-"));
        }
        let response = match request.call() {
            Ok(response) => response,
            Err(error) => {
                if attempt == MAX_ATTEMPTS {
                    return Err(format!("GET {} failed after {attempt} attempts: {error}", component.url));
                }
                std::thread::sleep(std::time::Duration::from_millis(500 * attempt as u64));
                continue;
            }
        };

        let resuming = response.status() == 206;
        let start_at = if resuming { offset } else { 0 };
        let mut file = if resuming {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&partial)
                .map_err(|e| e.to_string())?
        } else {
            std::fs::File::create(&partial).map_err(|e| e.to_string())?
        };

        let mut reader = response.into_reader();
        let mut buffer = vec![0u8; 1 << 20];
        let mut written = start_at;
        let mut failed = None;
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if let Err(error) = file.write_all(&buffer[..read]) {
                        failed = Some(error.to_string());
                        break;
                    }
                    written += read as u64;
                    progress(written.min(component.size.max(written)), component.size.max(written));
                }
                Err(error) => {
                    failed = Some(error.to_string());
                    break;
                }
            }
        }
        drop(file);

        if let Some(error) = failed {
            if attempt == MAX_ATTEMPTS {
                return Err(format!("download {} interrupted: {error}", component.name));
            }
            std::thread::sleep(std::time::Duration::from_millis(500 * attempt as u64));
            continue;
        }

        let partial_len = std::fs::metadata(&partial).map_or(0, |m| m.len());
        if component.size > 0 && partial_len < component.size {
            if attempt == MAX_ATTEMPTS {
                return Err(format!(
                    "{} incomplete: {partial_len}/{} bytes",
                    component.name, component.size
                ));
            }
            continue;
        }

        let hash = sha256_file(&partial)?;
        if !hash.eq_ignore_ascii_case(&component.sha256) {
            let _ = std::fs::remove_file(&partial);
            return Err(format!(
                "checksum mismatch for {}: expected {}, got {}",
                component.name, component.sha256, hash
            ));
        }
        std::fs::rename(&partial, &target).map_err(|e| e.to_string())?;
        progress(component.size, component.size);
        return Ok(target);
    }
    Err(format!("could not download {}", component.name))
}
/// One DLL larger than this is not a runtime the pack should ever contain.
const MAX_DLL_BYTES: u64 = 512 * 1024 * 1024;
/// Upper bound for everything extracted from one install, so a hostile or
/// corrupt archive cannot fill the disk before the checksum is ever consulted.
const MAX_EXTRACT_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Last path component of an archive entry that is safe to join onto `dest`.
///
/// Zip entries may use either separator, and a name like `..\..\x.dll` must not
/// be able to walk out of the destination, so only the final component is used
/// and parent/empty components are rejected outright.
fn dll_file_name(entry_name: &str) -> Option<&str> {
    let name = entry_name.rsplit(['/', '\\']).next()?;
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return None;
    }
    name.to_ascii_lowercase().ends_with(".dll").then_some(name)
}

/// Extract every `.dll` from a zip archive into `dest` (flat), skipping folders
/// we do not need (headers, static libs, samples).
fn extract_dlls(archive: &Path, dest: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut extracted = 0usize;
    let mut total = 0u64;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|e| e.to_string())?.to_string();
        let Some(file_name) = dll_file_name(&name) else {
            continue;
        };
        let file_name = file_name.to_string();
        if entry.size() > MAX_DLL_BYTES {
            return Err(format!("archive entry '{name}' is too large to install"));
        }
        if total.saturating_add(entry.size()) > MAX_EXTRACT_BYTES {
            return Err("archive expands to more than the installer allows".to_string());
        }
        let out_path = dest.join(file_name);
        let mut out = std::fs::File::create(&out_path).map_err(|e| e.to_string())?;
        // The header size can lie; stop one byte past the limit to notice.
        let written = std::io::copy(&mut (&mut entry).take(MAX_DLL_BYTES + 1), &mut out)
            .map_err(|e| e.to_string())?;
        if written > MAX_DLL_BYTES {
            let _ = std::fs::remove_file(&out_path);
            return Err(format!("archive entry '{name}' is too large to install"));
        }
        total += written;
        extracted += 1;
    }
    Ok(extracted)
}

/// Replace `dest` with `staging` as a unit. On Windows a directory cannot be
/// renamed over an existing one, so the previous copy is moved aside first and
/// restored if publishing the new one fails.
fn replace_dir(staging: &Path, dest: &Path) -> Result<(), String> {
    let previous = dest.with_extension("old");
    if previous.exists() {
        std::fs::remove_dir_all(&previous).map_err(|e| e.to_string())?;
    }
    if dest.exists() {
        std::fs::rename(dest, &previous).map_err(|e| {
            format!(
                "Could not move the previous runtime aside ({}). Close any running inference and retry: {}",
                previous.display(),
                e
            )
        })?;
    }
    match std::fs::rename(staging, dest) {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&previous);
            Ok(())
        }
        Err(error) => {
            // Put the working copy back instead of leaving the pack unusable.
            let _ = std::fs::rename(&previous, dest);
            let _ = std::fs::remove_dir_all(staging);
            Err(format!("Could not install the accelerated runtime: {error}"))
        }
    }
}

/// Install (or repair) the pack. Downloads into the pack cache, verifies, then
/// extracts the DLLs the CUDA execution provider needs.
pub fn install<F: FnMut(&str, u64, u64)>(mut progress: F) -> Result<InstalledPack, String> {
    let plan = plan()?;
    let Some(root) = pack_dir() else {
        return Err("app data directory unavailable".to_string());
    };
    let cache = root.join("cache");
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;

    let mut archives = Vec::new();
    for component in &plan.components {
        progress(component.name.as_str(), 0, component.size);
        let path = download_component(component, &cache, |done, total| {
            progress(component.name.as_str(), done, total);
        })?;
        archives.push((component.name.clone(), path));
    }

    let bin_dir = root.join("bin");
    // Extract beside the live directory and swap it in as a unit: a failed
    // upgrade must not leave a half-old, half-new DLL set behind.
    let staging = root.join("bin.new");
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let mut dll_count = 0usize;
    for (_name, archive) in &archives {
        match extract_dlls(archive, &staging) {
            Ok(count) => dll_count += count,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(error);
            }
        }
    }
    if dll_count == 0 {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("no DLLs found in the downloaded archives".to_string());
    }
    replace_dir(&staging, &bin_dir)?;

    let installed = InstalledPack {
        cuda_version: plan.cuda_version,
        cudnn_version: plan.cudnn_version,
        path: bin_dir.display().to_string(),
        total_bytes: plan.total_bytes,
        installed_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    if let Ok(text) = serde_json::to_string_pretty(&installed) {
        let _ = std::fs::write(root.join("manifest.json"), text);
    }
    // Archives are no longer needed once extracted.
    let _ = std::fs::remove_dir_all(&cache);
    Ok(installed)
}

/// DLLs the CUDA execution provider needs at runtime. A pack that predates
/// cuFFT inclusion (or a partially extracted one) is treated as not installed so
/// the UI offers the download again instead of silently falling back to CPU.
const REQUIRED_PACK_DLLS: [&str; 9] = [
    "onnxruntime.dll",
    "onnxruntime_providers_cuda.dll",
    "cudart64_12.dll",
    "cublas64_12.dll",
    "cublasLt64_12.dll",
    "cufft64_11.dll",
    "cudnn64_9.dll",
    "cudnn_ops64_9.dll",
    "cudnn_cnn64_9.dll",
];

fn pack_bin_ready(dir: &Path) -> bool {
    dir.is_dir() && REQUIRED_PACK_DLLS.iter().all(|name| dir.join(name).is_file())
}

/// Directory holding the installed pack DLLs (CUDA, cuDNN, ONNX Runtime GPU).
///
/// `LAP_PACK_BIN` overrides the location. Without it a debug build or a test
/// run looks into the debug profile, which never has the pack installed, and
/// the accelerator is invisible to the developer. The release profile stays
/// the default.
pub fn bin_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("LAP_PACK_BIN") {
        let dir = PathBuf::from(explicit);
        if pack_bin_ready(&dir) {
            return Some(dir);
        }
    }
    let dir = pack_dir()?.join("bin");
    pack_bin_ready(&dir).then_some(dir)
}

/// Make the pack DLLs discoverable by the loader before any inference session is
/// created.
///
/// ONNX Runtime resolves the CUDA provider and its CUDA/cuDNN dependencies
/// through the normal Windows search path, so the pack directory has to be added
/// first. Returns the directory that was registered, if any.
#[cfg(windows)]
pub fn prepare_dll_search_path() -> Option<PathBuf> {
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::SetDllDirectoryW;

    let dir = bin_dir()?;
    use std::os::windows::ffi::OsStrExt;
    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call.
    let ok = unsafe { SetDllDirectoryW(PCWSTR(wide.as_ptr())) };
    ok.is_ok().then_some(dir)
}

#[cfg(not(windows))]
pub fn prepare_dll_search_path() -> Option<PathBuf> {
    None
}

/// Order in which ONNX Runtime libraries should be tried.
///
/// The GPU build from the pack is preferred (it is the only one that can host
/// the CUDA provider); the CPU library shipped with the app is the fallback, so
/// a machine without the pack keeps working. Returned as
/// `(is_gpu, path)` pairs, most preferred first.
pub fn ort_library_candidates(bundled: Option<&Path>) -> Vec<(bool, PathBuf)> {
    let mut candidates = Vec::new();
    if let Some(dir) = bin_dir() {
        let gpu = dir.join("onnxruntime.dll");
        if gpu.is_file() {
            candidates.push((true, gpu));
        }
    }
    if let Some(path) = bundled {
        if path.is_file() {
            candidates.push((false, path.to_path_buf()));
        }
    }
    candidates
}

pub fn status() -> Option<InstalledPack> {
    let root = pack_dir()?;
    let text = std::fs::read_to_string(root.join("manifest.json")).ok()?;
    let pack: InstalledPack = serde_json::from_str(&text).ok()?;
    pack_bin_ready(&root.join("bin")).then_some(pack)
}

pub fn remove() -> Result<(), String> {
    let Some(root) = pack_dir() else {
        return Ok(());
    };
    if root.exists() {
        std::fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{PackComponent, PackPlan};

    #[test]
    fn plan_serializes_with_checksums() {
        let plan = PackPlan {
            cuda_version: "12.4.1".into(),
            cudnn_version: "9.5.1".into(),
            components: vec![PackComponent {
                name: "cuda_cudart".into(),
                version: "12.4.127".into(),
                url: "https://example.invalid/cudart.zip".into(),
                sha256: "6a1c32e68ee1a95ca17334691ff9ad1ffe7f352c24a083d55e4c96b8063b2bcb".into(),
                size: 2_474_721,
            }],
            total_bytes: 2_474_721,
        };
        let text = serde_json::to_string(&plan).expect("serialize");
        assert!(text.contains("6a1c32e6"));
        let back: PackPlan = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back.components.len(), 1);
        assert_eq!(back.total_bytes, 2_474_721);
    }
}

#[cfg(test)]
mod live_tests {
    use super::plan;

    /// Hits NVIDIA's official manifests. Ignored by default (network):
    ///   cargo test --lib gpu_pack_plan_live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn gpu_pack_plan_live() {
        let plan = plan().expect("plan");
        println!(
            "cuda {} / cudnn {} / total {:.1} MB",
            plan.cuda_version,
            plan.cudnn_version,
            plan.total_bytes as f64 / 1024.0 / 1024.0
        );
        for component in &plan.components {
            println!(
                "  {} {} {:.1} MB sha256={}...",
                component.name,
                component.version,
                component.size as f64 / 1024.0 / 1024.0,
                &component.sha256[..16]
            );
        }
        assert!(plan.components.len() >= 3, "expected nvidia components");
        assert!(plan.total_bytes > 100 * 1024 * 1024);
    }
}
#[cfg(test)]
mod resume_tests {
    use super::resume_offset;

    #[test]
    fn partial_files_are_reused_only_when_incomplete() {
        // Fresh download.
        assert_eq!(resume_offset(0, 1000), 0);
        // Interrupted download: continue from where it stopped.
        assert_eq!(resume_offset(400, 1000), 400);
        // A "partial" as large as the target restarts instead of appending.
        assert_eq!(resume_offset(1000, 1000), 0);
        // Larger than expected (corrupt) also restarts.
        assert_eq!(resume_offset(1200, 1000), 0);
        // Unknown size: trust the file length.
        assert_eq!(resume_offset(400, 0), 400);
    }
}
#[cfg(test)]
mod extract_tests {
    use super::extract_dlls;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn add<W: Write + std::io::Seek>(zip: &mut zip::ZipWriter<W>, name: &str, bytes: &[u8]) {
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(name, options).expect("start entry");
        zip.write_all(bytes).expect("write entry");
    }

    #[test]
    fn only_dlls_are_extracted_and_subfolders_are_flattened() {
        let dir = std::env::temp_dir().join(format!("lap-gpu-pack-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let archive = dir.join("pack.zip");
        {
            let file = std::fs::File::create(&archive).expect("create archive");
            let mut zip = zip::ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zip.add_directory("bin/", options).expect("dir entry");
            add(&mut zip, "bin/onnxruntime.dll", b"runtime");
            add(&mut zip, "bin/onnxruntime_providers_cuda.DLL", b"provider");
            // Headers and import libraries must not land in the loader directory.
            add(&mut zip, "include/onnxruntime_c_api.h", b"header");
            add(&mut zip, "lib/onnxruntime.lib", b"static");
            zip.finish().expect("finish archive");
        }

        let dest = dir.join("bin");
        let extracted = extract_dlls(&archive, &dest).expect("extract");
        assert_eq!(extracted, 2);
        assert_eq!(std::fs::read(dest.join("onnxruntime.dll")).expect("runtime"), b"runtime");
        assert_eq!(
            std::fs::read(dest.join("onnxruntime_providers_cuda.DLL")).expect("provider"),
            b"provider"
        );
        assert!(!dest.join("onnxruntime_c_api.h").exists());
        assert!(!dest.join("onnxruntime.lib").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod ort_library_tests {
    use super::ort_library_candidates;

    #[test]
    fn missing_paths_are_ignored() {
        // No pack, no bundled library: nothing to load (caller must handle it).
        assert!(ort_library_candidates(None).is_empty());
        // A path that does not exist is never offered.
        let bogus = std::path::Path::new("Z:/definitely/not/here/onnxruntime.dll");
        assert!(ort_library_candidates(Some(bogus)).is_empty());
    }
}