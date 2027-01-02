//! On-demand scene-enhancement model pack (SigLIP 2 base, Apache-2.0).
//!
//! The standard scene pipeline runs on the bundled CLIP ViT-B/32 (a CPU
//! fallback: cheap, small, and reliable at genre level). The enhanced tier
//! uses **SigLIP 2 base (patch16-224)** for both the photo embeddings and the
//! label text vectors: its zero-shot fine-grained attribute scores are much
//! stronger, and its tokenizer is multilingual (Chinese prompt templates work).
//!
//! The weights are **not** bundled with the app: they are downloaded on demand
//! from the public Hugging Face ONNX export of `google/siglip2-base-patch16-224`
//! (Apache-2.0) after the user accepts the license in the UI, verified against
//! SHA-256 digests pinned below, and stored under
//! `<app data>/models/scenepack/siglip2_base/`. The same legal pattern as the
//! face model packs (`t_model_pack`) and the GPU pack.

use crate::t_ep;
use crate::t_ort;
use ndarray::Array;
use ort::execution_providers::CUDAExecutionProvider;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tokenizers::Tokenizer;

/// Pack key; also the value stored in `file_embeddings.model`.
pub const PACK_KEY: &str = "siglip2_base";
/// Human-readable model name.
pub const DISPLAY_NAME: &str = "SigLIP 2 base";
/// Model license (the original weights are Apache-2.0).
pub const LICENSE: &str = "Apache-2.0";
/// Original model page (license + weights card).
pub const LICENSE_URL: &str = "https://huggingface.co/google/siglip2-base-patch16-224";
/// ONNX export this pack downloads from.
pub const EXPORT_URL: &str = "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX";
/// Embedding dimension of the SigLIP 2 base vision/text towers.
pub const EMBEDDING_DIM: usize = 768;
/// SigLIP 2 text tower sequence length (padded / truncated).
const TEXT_MAX_LEN: usize = 64;
/// Vision input side length.
const IMAGE_SIDE: usize = 224;

struct PackFileSpec {
    name: &'static str,
    url: &'static str,
    sha256: &'static str,
    size: u64,
}

/// Pinned from https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX
/// (verified 2026-12-29 by downloading and hashing each file).
const FILES: [PackFileSpec; 3] = [
    PackFileSpec {
        name: "vision_model.onnx",
        url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/main/onnx/vision_model.onnx",
        sha256: "c0573e3f4140c3a7c4e9cc5912bd6b26a033b46a6a8e8af26cbea262b163bcad",
        size: 371_807_752,
    },
    PackFileSpec {
        name: "text_model_int8.onnx",
        url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/main/onnx/text_model_int8.onnx",
        sha256: "3a0603d3a00c05a80a6ded4743c16aaac7b1e62cdcc7e362e7ce418659b96400",
        size: 283_438_275,
    },
    PackFileSpec {
        name: "tokenizer.json",
        url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/main/tokenizer.json",
        sha256: "cb9140fae3ac5122c972d37adf83e1248471a38147ad76f8215c8872c6fd8322",
        size: 34_363_039,
    },
];

/// `<app data>/models/scenepack/siglip2_base`.
pub fn install_dir() -> Result<PathBuf, String> {
    crate::t_config::get_app_data_dir()
        .map(|dir| dir.join("models").join("scenepack").join(PACK_KEY))
}

/// Whether every pack file is present.
pub fn is_installed() -> bool {
    install_dir()
        .map(|dir| FILES.iter().all(|file| dir.join(file.name).is_file()))
        .unwrap_or(false)
}

/// Whether a usable GPU accelerator is active (CUDA or DirectML faster than
/// the CPU probes — the same decision the face pipeline uses). The enhanced
/// tier is only offered when this is true.
pub fn gpu_available() -> bool {
    matches!(
        t_ep::cached_decision().map(|decision| decision.effective),
        Some(t_ep::EpKind::Cuda) | Some(t_ep::EpKind::DirectMl)
    )
}

/// GPU availability for the clustering path: when no valid cached accelerator
/// decision exists (never probed or expired), probe once so the `auto` tier
/// really switches to the downloaded enhanced model on a GPU machine.
pub fn gpu_available_for_clustering() -> bool {
    let decision = t_ep::cached_decision().unwrap_or_else(|| t_ep::ensure_decision(false));
    matches!(
        decision.effective,
        t_ep::EpKind::Cuda | t_ep::EpKind::DirectMl
    )
}

/// Install status for the settings page.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ScenePackStatus {
    pub installed: bool,
    pub model: String,
    pub display_name: String,
    pub license: String,
    pub license_url: String,
    pub export_url: String,
    pub install_dir: String,
    pub total_bytes: u64,
    pub gpu_available: bool,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

pub fn status() -> ScenePackStatus {
    let dir = install_dir().unwrap_or_default();
    ScenePackStatus {
        installed: is_installed(),
        model: PACK_KEY.to_string(),
        display_name: DISPLAY_NAME.to_string(),
        license: LICENSE.to_string(),
        license_url: LICENSE_URL.to_string(),
        export_url: EXPORT_URL.to_string(),
        install_dir: dir.display().to_string(),
        total_bytes: FILES.iter().map(|file| file.size).sum(),
        gpu_available: gpu_available(),
    }
}

/// Download + verify the three model files. `accepted_license` must be true:
/// the UI shows the model card / Apache-2.0 terms first and nothing is
/// fetched before consent. Progress reports (done, total) bytes overall.
pub fn install<F: FnMut(u64, u64)>(
    accepted_license: bool,
    mut progress: F,
) -> Result<ScenePackStatus, String> {
    if !accepted_license {
        return Err(
            "license consent required: the SigLIP 2 model weights are downloaded \
             from the public Hugging Face export and the license must be accepted first"
                .to_string(),
        );
    }
    let dir = install_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let agent = http_agent();
    let total: u64 = FILES.iter().map(|file| file.size).sum();
    let mut done_base: u64 = 0;
    for file in &FILES {
        let target = dir.join(file.name);
        if target.is_file() {
            if let Ok(hash) = sha256_file(&target) {
                if hash.eq_ignore_ascii_case(file.sha256) {
                    done_base += file.size;
                    progress(done_base.min(total), total);
                    continue;
                }
            }
            let _ = std::fs::remove_file(&target);
        }
        download_pinned(&agent, file, &dir, &mut done_base, total, &mut progress)?;
        done_base += file.size;
        progress(done_base.min(total), total);
    }
    let _ = std::fs::write(
        dir.join(format!("{PACK_KEY}.json")),
        serde_json::json!({
            "pack": PACK_KEY,
            "license": LICENSE,
            "installed_at": now_secs(),
        })
        .to_string(),
    );
    Ok(status())
}

/// Remove the installed pack (frees the disk space).
pub fn remove() -> Result<(), String> {
    let dir = install_dir()?;
    for file in &FILES {
        let path = dir.join(file.name);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        let _ = std::fs::remove_file(dir.join(format!("{}.part", file.name)));
    }
    let _ = std::fs::remove_file(dir.join(format!("{PACK_KEY}.json")));
    let _ = std::fs::remove_file(dir.join("tokenizer_rust.json"));
    Ok(())
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(30))
        .timeout_write(std::time::Duration::from_secs(30))
        .user_agent(concat!("Lap/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn sha256_file(path: &Path) -> Result<String, String> {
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

/// Download one pinned file with resume + retry, then verify its SHA-256.
fn download_pinned<F: FnMut(u64, u64)>(
    agent: &ureq::Agent,
    file: &PackFileSpec,
    dir: &Path,
    done_base: &mut u64,
    total: u64,
    progress: &mut F,
) -> Result<(), String> {
    let target = dir.join(file.name);
    let partial = dir.join(format!("{}.part", file.name));
    const MAX_ATTEMPTS: usize = 4;
    for attempt in 1..=MAX_ATTEMPTS {
        let partial_len = std::fs::metadata(&partial).map_or(0, |meta| meta.len());
        let offset = if partial_len < file.size { partial_len } else { 0 };
        if offset == 0 && partial_len > 0 {
            let _ = std::fs::remove_file(&partial);
        }
        let mut request = agent.get(file.url);
        if offset > 0 {
            request = request.set("Range", &format!("bytes={offset}-"));
        }
        let response = match request.call() {
            Ok(response) => response,
            Err(error) => {
                if attempt == MAX_ATTEMPTS {
                    return Err(format!("GET {} failed after {attempt} attempts: {error}", file.url));
                }
                std::thread::sleep(std::time::Duration::from_millis(500 * attempt as u64));
                continue;
            }
        };
        let resuming = response.status() == 206;
        let start_at = if resuming { offset } else { 0 };
        let mut output = if resuming {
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
                    if let Err(error) = output.write_all(&buffer[..read]) {
                        failed = Some(error.to_string());
                        break;
                    }
                    written += read as u64;
                    let done = (*done_base + written.min(file.size)).min(total);
                    progress(done, total);
                }
                Err(error) => {
                    failed = Some(error.to_string());
                    break;
                }
            }
        }
        drop(output);
        if let Some(error) = failed {
            if attempt == MAX_ATTEMPTS {
                return Err(format!("download {} interrupted: {error}", file.name));
            }
            std::thread::sleep(std::time::Duration::from_millis(500 * attempt as u64));
            continue;
        }
        let hash = sha256_file(&partial)?;
        if !hash.eq_ignore_ascii_case(file.sha256) {
            let _ = std::fs::remove_file(&partial);
            return Err(format!(
                "{} failed the pinned SHA-256 check (got {hash}, expected {}); download rejected",
                file.name, file.sha256
            ));
        }
        std::fs::rename(&partial, &target).map_err(|e| e.to_string())?;
        return Ok(());
    }
    unreachable!("retry loop always returns");
}

/// The SigLIP 2 export's `tokenizer.json` stores BPE merges as pairs of
/// strings (newer `tokenizers` format), while the `tokenizers` 0.20 crate we
/// build with expects the legacy `"left right"` string form. Rewrite the JSON
/// once into `tokenizer_rust.json` next to the original.
fn normalize_tokenizer_json(text: &str) -> Result<String, String> {
    let mut root: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("tokenizer.json: {e}"))?;
    let merges = root
        .pointer_mut("/model/merges")
        .ok_or_else(|| "tokenizer.json has no model.merges".to_string())?;
    if let Some(list) = merges.as_array_mut() {
        for item in list.iter_mut() {
            if let Some(pair) = item.as_array() {
                if pair.len() == 2 {
                    if let (Some(left), Some(right)) = (pair[0].as_str(), pair[1].as_str()) {
                        *item = serde_json::Value::String(format!("{left} {right}"));
                    }
                }
            }
        }
    }
    serde_json::to_string(&root).map_err(|e| e.to_string())
}

fn rust_tokenizer_path(dir: &Path) -> Result<PathBuf, String> {
    let converted = dir.join("tokenizer_rust.json");
    if converted.is_file() {
        return Ok(converted);
    }
    let source = dir.join("tokenizer.json");
    let text = std::fs::read_to_string(&source)
        .map_err(|e| format!("cannot read {}: {e}", source.display()))?;
    let normalized = normalize_tokenizer_json(&text)?;
    std::fs::write(&converted, normalized).map_err(|e| e.to_string())?;
    Ok(converted)
}

fn build_session(path: &Path, provider: Option<t_ep::EpKind>) -> Result<Session, String> {
    let builder = Session::builder()
        .map_err(|e| e.to_string())?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| e.to_string())?
        .with_intra_threads(if matches!(provider, Some(t_ep::EpKind::Cuda)) {
            2
        } else {
            4
        })
        .map_err(|e| e.to_string())?;
    let builder = match provider {
        Some(t_ep::EpKind::Cuda) => builder
            .with_execution_providers([CUDAExecutionProvider::default()
                .with_device_id(0)
                .build()
                .error_on_failure()])
            .map_err(|e| e.to_string())?,
        Some(t_ep::EpKind::DirectMl) => {
            #[cfg(windows)]
            {
                builder
                    .with_execution_providers([ort::execution_providers::DirectMLExecutionProvider::default()
                        .with_device_id(0)
                        .build()])
                    .map_err(|e| e.to_string())?
            }
            #[cfg(not(windows))]
            {
                builder
            }
        }
        _ => builder,
    };
    builder
        .commit_from_file(path)
        .map_err(|e| format!("failed to load {}: {e}", path.display()))
}

fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        for value in vec.iter_mut() {
            *value /= norm;
        }
    }
}

/// Decode one image (thumbnail bytes) into a normalized 224×224 CHW tensor:
/// resize to 224×224 (bilinear), scale to [0,1], normalise with mean/std 0.5.
fn preprocess_image(bytes: &[u8]) -> Result<Vec<f32>, String> {
    let image = image::load_from_memory(bytes).map_err(|e| format!("decode scene image: {e}"))?;
    let side = u32::try_from(IMAGE_SIDE).map_err(|_| "image side overflow".to_string())?;
    let resized = image
        .resize_exact(side, side, image::imageops::FilterType::Triangle)
        .to_rgb8();
    let plane = IMAGE_SIDE * IMAGE_SIDE;
    let mut tensor = vec![0.0_f32; 3 * plane];
    for (x, y, pixel) in resized.enumerate_pixels() {
        let xi = usize::try_from(x).map_err(|_| "image coordinate overflow".to_string())?;
        let yi = usize::try_from(y).map_err(|_| "image coordinate overflow".to_string())?;
        let offset = yi * IMAGE_SIDE + xi;
        for channel in 0..3 {
            tensor[channel * plane + offset] = f32::from(pixel[channel]) / 127.5 - 1.0;
        }
    }
    Ok(tensor)
}

/// Extract the L2-normalized `pooler_output` rows of a model run.
fn pooled_rows(
    outputs: &ort::session::SessionOutputs,
    rows: usize,
    dim: usize,
) -> Result<Vec<Vec<f32>>, String> {
    let pooled = outputs
        .get("pooler_output")
        .ok_or_else(|| "scene model returned no pooler_output".to_string())?;
    let (_shape, data) = pooled.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    if data.len() < rows * dim {
        return Err(format!(
            "scene model returned {} floats, expected {}",
            data.len(),
            rows * dim
        ));
    }
    let mut vectors = Vec::with_capacity(rows);
    for row in 0..rows {
        let mut vector = data[row * dim..(row + 1) * dim].to_vec();
        l2_normalize(&mut vector);
        vectors.push(vector);
    }
    Ok(vectors)
}

/// Loaded SigLIP 2 engine: tokenizer + vision tower + text tower.
pub struct SceneEngine {
    tokenizer: Tokenizer,
    vision: Session,
    text: Session,
    dim: usize,
}

impl SceneEngine {
    /// Load the pack. Fails with a clear message when the pack is missing or
    /// ONNX Runtime cannot create a session.
    pub fn load() -> Result<Self, String> {
        if !is_installed() {
            return Err(
                "the scene enhancement model pack (SigLIP 2 base) is not installed".to_string(),
            );
        }
        let dir = install_dir()?;
        let tokenizer_path = rust_tokenizer_path(&dir)?;
        let tokenizer = Tokenizer::from_file(&tokenizer_path).map_err(|e| e.to_string())?;
        t_ort::ensure()?;
        let effective = t_ep::cached_decision()
            .unwrap_or_else(|| t_ep::ensure_decision(false))
            .effective;
        let provider =
            (effective != t_ep::EpKind::Cpu && t_ep::preference_allows(effective)).then_some(effective);
        let vision = build_session(&dir.join("vision_model.onnx"), provider)?;
        let text = build_session(&dir.join("text_model_int8.onnx"), provider)?;
        Ok(Self {
            tokenizer,
            vision,
            text,
            dim: EMBEDDING_DIM,
        })
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Encode label prompts (Gemma tokenizer: right-padded to 64 with id 0).
    pub fn encode_texts(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let mut ids: Vec<i64> = Vec::with_capacity(texts.len() * TEXT_MAX_LEN);
        for text in texts {
            let encoding = self
                .tokenizer
                .encode(text.as_str(), true)
                .map_err(|e| e.to_string())?;
            let tokens = encoding.get_ids();
            let take = tokens.len().min(TEXT_MAX_LEN);
            ids.extend(tokens[..take].iter().map(|&id| i64::from(id)));
            ids.extend(std::iter::repeat_n(0_i64, TEXT_MAX_LEN - take));
        }
        let input = Array::from_shape_vec((texts.len(), TEXT_MAX_LEN), ids)
            .map_err(|e| e.to_string())?;
        let value = Value::from_array(input).map_err(|e| e.to_string())?;
        let outputs = self
            .text
            .run(ort::inputs!["input_ids" => value])
            .map_err(|e| format!("scene text model failed: {e}"))?;
        pooled_rows(&outputs, texts.len(), self.dim)
    }

    /// Encode a batch of image byte buffers (JPEG/PNG thumbnails).
    pub fn encode_images(&mut self, images: &[Vec<u8>]) -> Result<Vec<Vec<f32>>, String> {
        if images.is_empty() {
            return Ok(Vec::new());
        }
        let mut flat: Vec<f32> = Vec::with_capacity(images.len() * 3 * IMAGE_SIDE * IMAGE_SIDE);
        for bytes in images {
            flat.extend_from_slice(&preprocess_image(bytes)?);
        }
        let input = Array::from_shape_vec((images.len(), 3, IMAGE_SIDE, IMAGE_SIDE), flat)
            .map_err(|e| e.to_string())?;
        let value = Value::from_array(input).map_err(|e| e.to_string())?;
        let outputs = self
            .vision
            .run(ort::inputs!["pixel_values" => value])
            .map_err(|e| format!("scene vision model failed: {e}"))?;
        pooled_rows(&outputs, images.len(), self.dim)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_requires_explicit_license_consent() {
        let error = install(false, |_, _| {}).unwrap_err();
        assert!(error.contains("license consent required"), "{error}");
    }

    #[test]
    fn specs_pin_valid_digests_and_sizes() {
        let total: u64 = FILES.iter().map(|file| file.size).sum();
        assert_eq!(status().total_bytes, total);
        for file in &FILES {
            assert_eq!(file.sha256.len(), 64, "{} must pin a full digest", file.name);
            assert!(file.sha256.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(file.url.starts_with("https://huggingface.co/"));
            assert!(file.size > 0);
        }
        assert_eq!(status().license, "Apache-2.0");
        assert!(!status().license_url.is_empty());
    }

    #[test]
    fn tokenizer_json_pairs_are_converted_to_legacy_merges() {
        let sample = r#"{"model":{"type":"BPE","merges":[["a","b"],["c","d"]],"vocab":{}}}"#;
        let normalized = normalize_tokenizer_json(sample).unwrap();
        let root: serde_json::Value = serde_json::from_str(&normalized).unwrap();
        let merges = root["model"]["merges"].as_array().unwrap();
        assert_eq!(merges.len(), 2);
        assert_eq!(merges[0].as_str(), Some("a b"));
        assert_eq!(merges[1].as_str(), Some("c d"));
        // Already-legacy input is left untouched.
        let legacy = r#"{"model":{"merges":["a b"]}}"#;
        let again = normalize_tokenizer_json(legacy).unwrap();
        assert!(again.contains("a b"));
    }

    /// Engineering probe: loads the real SigLIP 2 files from
    /// `.verify/scenepack` into the test app-data dir and checks the Rust
    /// tokenizer conversion + ONNX sessions + pooled output shape.
    /// Run: cargo test --lib scene_engine_probe -- --ignored --nocapture
    #[test]
    #[ignore = "engineering probe; needs .verify/scenepack model files"]
    fn scene_engine_probe() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(".verify")
            .join("scenepack");
        if !source.join("vision_model.onnx").is_file() {
            eprintln!("skip: .verify/scenepack is missing");
            return;
        }
        let dir = install_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        for file in &FILES {
            std::fs::copy(source.join(file.name), dir.join(file.name)).unwrap();
        }
        let mut engine = SceneEngine::load().expect("scene engine load");
        let texts = vec![
            "a photo of a beach".to_string(),
            "a photo of a cat".to_string(),
        ];
        let vectors = engine.encode_texts(&texts).expect("encode texts");
        assert_eq!(vectors.len(), 2);
        assert_eq!(vectors[0].len(), EMBEDDING_DIM);
        let norm: f32 = vectors[0].iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "text embedding must be normalized");
        let same = vectors[0].iter().zip(&vectors[0]).map(|(a, b)| a * b).sum::<f32>();
        let cross = vectors[0].iter().zip(&vectors[1]).map(|(a, b)| a * b).sum::<f32>();
        assert!(same > 0.999 && cross < same - 0.01, "distinct prompts must differ");
        // A 4x4 generated PNG gives a normalized 768-d image vector.
        let mut png = Vec::new();
        let image = image::RgbImage::from_pixel(4, 4, image::Rgb([128, 128, 128]));
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let images = engine.encode_images(&[png]).expect("encode image");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].len(), EMBEDDING_DIM);
        let image_norm: f32 = images[0].iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((image_norm - 1.0).abs() < 1e-4, "image embedding must be normalized");
        eprintln!(
            "scene engine probe ok: text dim {} image dim {} cross cos {:.4}",
            vectors[0].len(),
            images[0].len(),
            cross
        );
    }

    #[test]
    fn image_preprocess_is_normalized_chw() {
        // A 2x2 white PNG: every channel is +1.0 after (x/127.5 - 1).
        let mut png = Vec::new();
        let image = image::RgbImage::from_pixel(2, 2, image::Rgb([255, 255, 255]));
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let tensor = preprocess_image(&png).unwrap();
        assert_eq!(tensor.len(), 3 * IMAGE_SIDE * IMAGE_SIDE);
        assert!(tensor.iter().all(|value| (value - 1.0).abs() < 1e-4));
    }
}
