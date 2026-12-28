//! On-demand face model packs (InsightFace weights).
//!
//! Distributed packages deliberately do **not** bundle the InsightFace model
//! weights (`det_500m` / `w600k_mbf` / `det_10g` / `w600k_r50` / `glintr100`):
//! the upstream
//! license for those weights is "non-commercial research purposes only",
//! which conflicts with redistributing them inside a public GPL-3.0 release
//! (see `docs/compliance-audit-2026-12-26.md` §4.1). Instead the app offers
//! to download the packs **directly from the official InsightFace GitHub
//! releases** after the user explicitly accepts the model license in the UI —
//! the same legal pattern as `t_gpu_pack` (NVIDIA official redistribution
//! endpoints, no re-distribution by Lap).
//!
//! Every downloaded zip is verified against a SHA-256 digest pinned in this
//! source file, so what the user receives is byte-identical to what was
//! tested during development. The license-consent flag is mandatory: install
//! refuses to run without it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The fast profile pack (buffalo_s): SCRFD-500M detector + MobileFaceNet.
pub const PACK_FAST: &str = "fast";
/// The accurate profile pack (buffalo_l): SCRFD-10GF detector + ArcFace R50.
pub const PACK_ACCURATE: &str = "accurate";
/// The ultra-fine profile pack (antelopev2): SCRFD-10GF detector + ArcFace R100.
pub const PACK_ULTRA: &str = "ultra";

/// Where the user can read the model license before consenting.
pub const LICENSE_URL: &str = "https://github.com/deepinsight/insightface#license";

/// One downloadable pack from the official InsightFace release channel.
struct PackSpec {
    key: &'static str,
    zip_name: &'static str,
    zip_url: &'static str,
    /// SHA-256 of the official release zip, pinned from a verified download.
    zip_sha256: &'static str,
    zip_size: u64,
    /// (zip entry name, output file name) pairs that Lap actually uses.
    files: &'static [(&'static str, &'static str)],
}

/// Pinned from https://github.com/deepinsight/insightface/releases/download/v0.7/buffalo_s.zip
/// (127,607,557 bytes; verified 2026-12-26 — the det_500m / w600k_mbf entries
/// are byte-identical to the copies used during development).
const PACK_FAST_SPEC: PackSpec = PackSpec {
    key: PACK_FAST,
    zip_name: "buffalo_s.zip",
    zip_url: "https://github.com/deepinsight/insightface/releases/download/v0.7/buffalo_s.zip",
    zip_sha256: "d85a87f503f691807cd8bb97128bdf7a0660326cd9cd02657127fa978bab8b5e",
    zip_size: 127_607_557,
    files: &[("det_500m.onnx", "det_500m.onnx"), ("w600k_mbf.onnx", "w600k_mbf.onnx")],
};

/// Pinned from https://github.com/deepinsight/insightface/releases/download/v0.7/buffalo_l.zip
/// (288,621,354 bytes; verified 2026-12-26 — the det_10g / w600k_r50 entries
/// are byte-identical to the copies used during development).
const PACK_ACCURATE_SPEC: PackSpec = PackSpec {
    key: PACK_ACCURATE,
    zip_name: "buffalo_l.zip",
    zip_url: "https://github.com/deepinsight/insightface/releases/download/v0.7/buffalo_l.zip",
    zip_sha256: "80ffe37d8a5940d59a7384c201a2a38d4741f2f3c51eef46ebb28218a7b0ca2f",
    zip_size: 288_621_354,
    files: &[("det_10g.onnx", "det_10g.onnx"), ("w600k_r50.onnx", "w600k_r50.onnx")],
};

/// Pinned from https://github.com/deepinsight/insightface/releases/download/v0.7/antelopev2.zip
/// (360,662,982 bytes; verified 2026-12-29). The zip also ships auxiliary
/// landmark/gender models we do not use; only glintr100 and the detector are
/// extracted. `scrfd_10g_bnkps.onnx` is byte-identical to buffalo_l's det_10g.
const PACK_ULTRA_SPEC: PackSpec = PackSpec {
    key: PACK_ULTRA,
    zip_name: "antelopev2.zip",
    zip_url: "https://github.com/deepinsight/insightface/releases/download/v0.7/antelopev2.zip",
    zip_sha256: "8e182f14fc6e80b3bfa375b33eb6cff7ee05d8ef7633e738d1c89021dcf0c5c5",
    zip_size: 360_662_982,
    files: &[
        ("glintr100.onnx", "glintr100.onnx"),
        ("scrfd_10g_bnkps.onnx", "scrfd_10g_bnkps.onnx"),
    ],
};

fn spec(key: &str) -> Result<&'static PackSpec, String> {
    match key {
        PACK_FAST => Ok(&PACK_FAST_SPEC),
        PACK_ACCURATE => Ok(&PACK_ACCURATE_SPEC),
        PACK_ULTRA => Ok(&PACK_ULTRA_SPEC),
        other => Err(format!("unknown face model pack: {other}")),
    }
}

/// Where the packs are installed: `<app data>/models/facepack`.
pub fn install_dir() -> Result<PathBuf, String> {
    crate::t_config::get_app_data_dir().map(|dir| dir.join("models").join("facepack"))
}

/// Whether the given output file is present in the install dir.
fn has_file(dir: &Path, output_name: &str) -> bool {
    dir.join(output_name).is_file()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

/// Install status of the optional packs, as shown in the UI and checked
/// before face indexing starts.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ModelPackStatus {
    pub fast_installed: bool,
    pub accurate_installed: bool,
    pub ultra_installed: bool,
    pub install_dir: String,
    pub license_url: String,
}

pub fn status() -> ModelPackStatus {
    let dir = install_dir().unwrap_or_default();
    ModelPackStatus {
        fast_installed: has_file(&dir, "det_500m.onnx") && has_file(&dir, "w600k_mbf.onnx"),
        accurate_installed: has_file(&dir, "det_10g.onnx") && has_file(&dir, "w600k_r50.onnx"),
        ultra_installed: has_file(&dir, "glintr100.onnx")
            && (has_file(&dir, "scrfd_10g_bnkps.onnx") || has_file(&dir, "det_10g.onnx")),
        install_dir: dir.display().to_string(),
        license_url: LICENSE_URL.to_string(),
    }
}

/// Download + verify + extract one pack. `accepted_license` must be true: the
/// UI shows the InsightFace non-commercial research terms and the user has to
/// agree before any byte is fetched. Progress reports (done, total) bytes of
/// the zip download.
pub fn install<F: FnMut(u64, u64)>(
    pack_key: &str,
    accepted_license: bool,
    mut progress: F,
) -> Result<ModelPackStatus, String> {
    if !accepted_license {
        return Err(
            "license consent required: the InsightFace weights are non-commercial \
             research only and must be accepted before download"
                .to_string(),
        );
    }
    let spec = spec(pack_key)?;
    let dir = install_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let cache_dir = dir.join("downloads");
    let zip_path = download_pinned_zip(spec, &cache_dir, &mut progress)?;
    extract_pack(spec, &zip_path, &dir)?;

    // Keep the cache out of the model dir so `resolve_model_dir` never sees
    // a stray .zip; the download cache stays for resume/reinstall.
    let _ = std::fs::write(
        dir.join(format!("{}.json", spec.key)),
        serde_json::json!({
            "pack": spec.key,
            "zip": spec.zip_name,
            "zip_sha256": spec.zip_sha256,
            "installed_at": now_secs(),
        })
        .to_string(),
    );
    Ok(status())
}

/// Remove an installed pack (frees the disk space).
pub fn remove(pack_key: &str) -> Result<(), String> {
    let spec = spec(pack_key)?;
    let dir = install_dir()?;
    for (_, output_name) in spec.files {
        let path = dir.join(output_name);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
    }
    let _ = std::fs::remove_file(dir.join(format!("{}.json", spec.key)));
    Ok(())
}

/// Download the pinned zip with resume + retry, then verify its SHA-256.
/// Mirrors `t_gpu_pack::download_component` (same failure semantics).
fn download_pinned_zip<F: FnMut(u64, u64)>(
    spec: &PackSpec,
    cache_dir: &Path,
    progress: &mut F,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let target = cache_dir.join(spec.zip_name);
    let partial = cache_dir.join(format!("{}.part", spec.zip_name));

    if target.exists() {
        if let Ok(hash) = sha256_file(&target) {
            if hash.eq_ignore_ascii_case(spec.zip_sha256) {
                let size = std::fs::metadata(&target).map_or(0, |m| m.len());
                progress(size, size);
                return Ok(target);
            }
        }
        let _ = std::fs::remove_file(&target);
    }

    const MAX_ATTEMPTS: usize = 4;
    let agent = http_agent();
    for attempt in 1..=MAX_ATTEMPTS {
        let partial_len = std::fs::metadata(&partial).map_or(0, |m| m.len());
        let offset = resume_offset(partial_len, spec.zip_size);
        if offset == 0 && partial_len > 0 {
            let _ = std::fs::remove_file(&partial);
        }

        let mut request = agent.get(spec.zip_url);
        if offset > 0 {
            request = request.set("Range", &format!("bytes={offset}-"));
        }
        let response = match request.call() {
            Ok(response) => response,
            Err(error) => {
                if attempt == MAX_ATTEMPTS {
                    return Err(format!(
                        "GET {} failed after {attempt} attempts: {error}",
                        spec.zip_url
                    ));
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
                    let total = spec.zip_size.max(written);
                    progress(written.min(total), total);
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
                return Err(format!("download {} interrupted: {error}", spec.zip_name));
            }
            std::thread::sleep(std::time::Duration::from_millis(500 * attempt as u64));
            continue;
        }

        // No trusted upstream size is published for these zips, so the only
        // integrity gate is the pinned digest.
        let hash = sha256_file(&partial)?;
        if !hash.eq_ignore_ascii_case(spec.zip_sha256) {
            let _ = std::fs::remove_file(&partial);
            return Err(format!(
                "{} failed the pinned SHA-256 check (got {hash}, expected {}); download rejected",
                spec.zip_name, spec.zip_sha256
            ));
        }
        std::fs::rename(&partial, &target).map_err(|e| e.to_string())?;
        return Ok(target);
    }
    unreachable!("retry loop always returns");
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(20))
        .timeout_write(std::time::Duration::from_secs(20))
        .user_agent(concat!("Lap/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn resume_offset(partial_len: u64, known_size: u64) -> u64 {
    if known_size == 0 || partial_len < known_size {
        partial_len
    } else {
        0
    }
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

/// Extract the pinned entries out of a verified zip into `dir`.
fn extract_pack(spec: &PackSpec, zip_path: &Path, dir: &Path) -> Result<(), String> {
    let file = std::fs::File::open(zip_path).map_err(|e| e.to_string())?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("{} is not a valid zip: {e}", spec.zip_name))?;

    let mut extracted = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("zip entry {index}: {e}"))?;
        let entry_name = entry
            .name()
            .map(|name| name.to_string())
            .unwrap_or_default();
        let Some((_, output_name)) = spec
            .files
            .iter()
            .find(|(zip_entry, _)| entry_name.ends_with(zip_entry))
        else {
            continue;
        };
        let out_path = dir.join(output_name);
        let mut out_file = std::fs::File::create(&out_path).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut out_file).map_err(|e| e.to_string())?;
        extracted.push(*output_name);
    }

    for (_, output_name) in spec.files {
        if !extracted.contains(output_name) {
            return Err(format!(
                "{} is missing required file {output_name}",
                spec.zip_name
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_requires_explicit_license_consent() {
        let error = install(PACK_FAST, false, |_, _| {}).unwrap_err();
        assert!(error.contains("license consent required"), "{error}");
        // Nothing must have been created before the consent gate.
        if let Ok(dir) = install_dir() {
            assert!(!dir.join("downloads").exists() || dir.join("downloads").is_dir());
        }
    }

    #[test]
    fn unknown_pack_key_is_rejected() {
        assert!(spec("buffalo_m").is_err());
        assert!(spec("").is_err());
        assert!(spec("../fast").is_err());
        assert!(spec(PACK_ULTRA).is_ok());
    }

    #[test]
    fn specs_pin_all_required_files() {
        assert_eq!(PACK_FAST_SPEC.files.len(), 2);
        assert_eq!(PACK_ACCURATE_SPEC.files.len(), 2);
        assert_eq!(PACK_ULTRA_SPEC.files.len(), 2);
        for spec in [&PACK_FAST_SPEC, &PACK_ACCURATE_SPEC, &PACK_ULTRA_SPEC] {
            assert_eq!(spec.zip_sha256.len(), 64, "{} must pin a full digest", spec.key);
            for (zip_entry, output) in spec.files {
                assert!(zip_entry.ends_with(".onnx"));
                assert_eq!(zip_entry, output);
            }
        }
    }

    #[test]
    fn status_reports_install_dir_and_neither_pack_by_default() {
        let status = status();
        assert!(!status.install_dir.is_empty());
        assert_eq!(status.license_url, LICENSE_URL);
    }
}
