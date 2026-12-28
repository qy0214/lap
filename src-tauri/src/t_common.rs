/**
 * Common constants and shared types
 */
// Image support
pub const NORMAL_IMGS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "gif", "bmp", "tif", "tiff", "webp", "avif", "heic", "heif", "hif", "jxl",
];

pub const AFFINITY_IMGS: &[&str] = &["af", "afphoto", "afdesign", "afpub"];

// Image formats decoded through the bundled FFmpeg sidecar.
pub const FFMPEG_BACKED_IMGS: &[&str] = &[
    "psd", // Photoshop native format; preview only (merged composite), no edit support
    "exr", // HDR industry standard (VFX/rendering/Resolve output)
    "hdr", "rgbe", // Radiance RGBE format; HDR panoramas and tonemapped output
    "tga",  // Legacy format; some cameras/scanners/game asset pipelines
    "dds",  // DirectDraw Surface; game texture format; relevant only for game-dev users
    "qoi",  // Fast lossless format (2021); ecosystem still immature
    "jp2", "j2k", "j2c", "jpc", "jpf", "jpx", // JPEG 2000 family; medical/satellite use only
    "dpx", // Digital cinema intermediate format; niche film/grading pipeline only
];

// RAW support
pub const RAW_IMGS: &[&str] = &[
    "cr2", "cr3", "crw", // Canon
    "nef", "nrw", // Nikon
    "arw", "srf", "sr2", // Sony
    "raf", // Fujifilm
    "rw2", // Panasonic
    "orf", // Olympus / OM System
    "pef", // Pentax
    "dng", // Adobe / generic RAW
    "srw", // Samsung
    "rwl", // Leica
    "mrw", // Minolta / Konica Minolta
    "3fr", // Hasselblad
    "mos", "iiq", // Leaf / Phase One
    // "x3f", // Sigma / Foveon - temporarily disabled: current LibRaw path reports FileUnsupported for sampled X3F files, so indexing fails at RAW dimensions.
    "dcr", "kdc", // Kodak
    "erf", // Epson
    "mef", // Mamiya
    "raw", // Generic vendor RAW extension
    "mdc", // Legacy RAW variant in sample set
];

// Video support
pub const VIDEOS: &[&str] = &[
    "mpg", "mpeg", "vob", "mp4", "mkv", "avi", "mov", "webm", "flv", "wmv", "3gp", "m4v", "hevc", "asf",
    "mts", "m2ts", "mod", "tod", "ts",
];
// pub const AUDIOS: &[&str] = &[
//     "mp3", "wav", "flac", "aac", "m4a", "ogg", "wma", "mp2", "mp1", "ape", "alac", "wavpack",
// ];

/// Human-readable description of a file format extension.
pub(crate) fn extension_description(ext: &str) -> &'static str {
    match ext {
        "3fr" => "Hasselblad RAW",
        "3gp" => "3GPP Multimedia",
        "arw" => "Sony Alpha RAW",
        "asf" => "Advanced Systems Format",
        "avi" => "Audio Video Interleave",
        "avif" => "AV1 Image File Format",
        "bmp" => "Bitmap Image File",
        "cr2" => "Canon RAW 2",
        "cr3" => "Canon RAW 3",
        "crw" => "Canon RAW",
        "dcr" => "Kodak RAW",
        "dds" => "DirectDraw Surface",
        "dng" => "Digital Negative",
        "dpx" => "Digital Picture Exchange",
        "erf" => "Epson RAW",
        "exr" => "OpenEXR High Dynamic Range Image",
        "flv" => "Flash Video",
        "gif" => "Graphics Interchange Format",
        "hdr" => "Radiance High Dynamic Range Image",
        "heic" => "High Efficiency Image Container",
        "heif" => "High Efficiency Image File",
        "hevc" => "High Efficiency Video Coding",
        "hif" => "HEIF Image File",
        "j2c" => "JPEG 2000 Codestream",
        "j2k" => "JPEG 2000 Codestream",
        "jp2" => "JPEG 2000 Image",
        "jpc" => "JPEG 2000 Codestream",
        "jpeg" => "Joint Photographic Experts Group",
        "jfif" => "JPEG File Interchange Format",
        "jpf" => "JPEG 2000 Image",
        "jpg" => "Joint Photographic Experts Group",
        "jpx" => "JPEG 2000 Extended Image",
        "jxl" => "JPEG XL",
        "kdc" => "Kodak Digital Camera RAW",
        "m2ts" => "Blu-ray BDAV Video",
        "m4v" => "MPEG-4 Video",
        "mdc" => "Minolta RAW",
        "mef" => "Mamiya RAW",
        "mkv" => "Matroska Video",
        "mod" => "Camcorder Video",
        "mos" => "Leaf RAW",
        "mov" => "QuickTime Movie",
        "mp4" => "MPEG-4 Video",
        "mpeg" => "Moving Picture Experts Group Video",
        "mpg" => "MPEG Video",
        "mrw" => "Minolta RAW",
        "mts" => "AVCHD Video",
        "nef" => "Nikon Electronic Format",
        "nrw" => "Nikon RAW",
        "orf" => "Olympus RAW Format",
        "pef" => "Pentax Electronic File",
        "png" => "Portable Network Graphics",
        "af" | "afphoto" | "afdesign" | "afpub" => "Affinity Document",
        "psd" => "Photoshop Document",
        "qoi" => "Quite OK Image",
        "raf" => "Fujifilm RAW",
        "raw" => "Generic Camera RAW",
        "rgbe" => "Radiance RGBE Image",
        "rw2" => "Panasonic RAW 2",
        "rwl" => "Leica RAW",
        "sr2" => "Sony RAW 2",
        "srf" => "Sony RAW Format",
        "srw" => "Samsung RAW",
        "tga" => "Truevision Targa Image",
        "tif" => "Tagged Image File",
        "tiff" => "Tagged Image File Format",
        "tod" => "JVC HD Camcorder Video",
        "ts" => "MPEG Transport Stream",
        "vob" => "DVD Video Object",
        "webm" => "WebM Video",
        "webp" => "Web Picture Format",
        "wmv" => "Windows Media Video",
        _ => "File Format",
    }
}

// AI search
pub const AI_TEXT_MODEL: &str = "text_model.onnx";
pub const AI_VISION_MODEL: &str = "vision_model.onnx";
pub const AI_TOKENIZER: &str = "tokenizer.json";

// Face Recognition Constants

// models
pub const DETECTION_MODEL: &str = "det_500m.onnx"; // RetinaFace
/// High-quality SCRFD-10GF detector; preferred when present (see
/// `t_face::detect_model_path`).
pub const DETECTION_MODEL_HQ: &str = "det_10g.onnx";
pub const EMBEDDING_MODEL: &str = "w600k_mbf.onnx"; // MobileFaceNet (fast profile)
/// High-accuracy profile (buffalo_l): stronger detector + ArcFace ResNet50.
/// Embeddings are tagged per row (`faces.embedding_model`) so profiles never mix.
pub const EMBEDDING_MODEL_ACC: &str = "w600k_r50.onnx"; // ArcFace ResNet50
/// Ultra-fine profile (antelopev2): SCRFD-10GF detector + ArcFace R100 (glintr100).
pub const DETECTION_MODEL_ULTRA: &str = "scrfd_10g_bnkps.onnx";
pub const EMBEDDING_MODEL_ULTRA: &str = "glintr100.onnx"; // ArcFace ResNet100
/// Row tag written to faces.embedding_model for the fast profile.
pub const EMBEDDING_TAG_FAST: &str = "mbf";
/// Row tag for the high-accuracy profile.
pub const EMBEDDING_TAG_ACC: &str = "r50";
/// Row tag for the ultra-fine profile.
pub const EMBEDDING_TAG_ULTRA: &str = "r100";
/// Clustering distance epsilon per profile. R50/R100 genuine-pair similarity
/// distributions sit higher than MBF's, so those profiles run tighter.
pub const DEFAULT_EPSILON_FAST: f32 = 0.60;
pub const DEFAULT_EPSILON_ACC: f32 = 0.45;
pub const DEFAULT_EPSILON_ULTRA: f32 = 0.45;

/// Normalize a model profile name. Unknown/absent values mean the fast profile,
/// matching the historical behaviour of `load_models_from_dir_with_ep`.
pub fn face_profile(profile: Option<&str>) -> &'static str {
    match profile {
        Some("accurate") => "accurate",
        Some("ultra") => "ultra",
        _ => "fast",
    }
}

pub fn profile_embedding_model(profile: &str) -> &'static str {
    match profile {
        "ultra" => EMBEDDING_MODEL_ULTRA,
        "accurate" => EMBEDDING_MODEL_ACC,
        _ => EMBEDDING_MODEL,
    }
}

pub fn profile_embedding_tag(profile: &str) -> &'static str {
    match profile {
        "ultra" => EMBEDDING_TAG_ULTRA,
        "accurate" => EMBEDDING_TAG_ACC,
        _ => EMBEDDING_TAG_FAST,
    }
}

pub fn profile_default_epsilon(profile: &str) -> f32 {
    match profile {
        "ultra" => DEFAULT_EPSILON_ULTRA,
        "accurate" => DEFAULT_EPSILON_ACC,
        _ => DEFAULT_EPSILON_FAST,
    }
}

pub fn profile_is_high_quality(profile: Option<&str>) -> bool {
    matches!(face_profile(profile), "accurate" | "ultra")
}

// Quality thresholds - Recommended Values
pub const MIN_CONFIDENCE: f32 = 0.65; // 0.6-0.7 is standard. 0.65 balances precision/recall.
// pub const MIN_FACE_RATIO: f32 = 0.0; // Disabled. Rely on absolute pixel size instead (better for high-res photos).
// pub const MIN_FACE_SIZE: f32 = 90.0; // 80-112px is minimum for good recognition. 90.0 is a safe high-quality baseline.
pub const MIN_BLUR_SCORE: f32 = 200.0; // Standard Laplacian variance threshold. Below 100 is usually blurry.

// Clustering Constants
pub const K_NEIGHBORS: usize = 80; // Prune edges to Top-K (K-NN)
pub const MIN_SAMPLES: usize = 2; // Single-face clusters stay unassigned instead of becoming a person
pub const MIN_CLUSTER_QUALITY: f32 = 0.10; // Faces below this quality are kept but ignored when building the graph
pub const MIN_FACE_PX: f32 = 12.0; // Hard minimum face box side (processed coords) to be eligible for clustering

// Face crop refinement: when a detected face is small in the 512px thumbnail /
// 640px detection pass, re-embed it from a higher-resolution decode of the
// original so the 112x112 ArcFace input has real detail instead of an
// upscaled blur (no second detection pass — geometry comes from stage 1).
/// Upper bound for the adaptive small-face re-decode target (stage 2:
/// the target scales with the detected face size instead of one fixed
/// value, so very distant faces get more pixels while ordinary photos
/// keep the fast path).
pub const HIGH_RES_FACE_TARGET_MAX: u32 = 2048;
/// Refinement trigger: faces narrower than this (processed-image pixels) pay
/// for the stage-2 re-decode. The decode is a full-image pass (~300ms on
/// large originals) and ANY small face in the photo triggers it, so the
/// threshold directly bounds indexing throughput on people-heavy libraries.
/// 48px still gives the 112px ArcFace template real detail (~2.3x upscale of
/// a clean crop) while keeping the refinement for the faces that need it.
pub const REFINE_FACE_MIN_SIDE: f32 = 48.0;
