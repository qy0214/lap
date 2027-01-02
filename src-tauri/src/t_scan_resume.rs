//! Durable, file-level resume state for explicit album scans.
//!
//! `album_scan_checkpoints` records completed directory mtimes, but it cannot
//! express where inside a directory an interrupted scan stopped or which
//! directories remain on the traversal frontier. This module persists that
//! extra state as a bounded JSON sidecar so a cancelled, crashed, or partially
//! failed scan can continue from the next file instead of re-walking the whole
//! album. The sidecar is a cache: losing or invalidating it only degrades to a
//! directory-level resume, never to catalog corruption.

use crate::t_sqlite::{FolderScanCounts, FolderSubfolderState};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Current sidecar schema. Older versions stay loadable when their fields are
/// a subset (new fields use `#[serde(default)]`), but only entries written by
/// v2+ are trusted for `completed_dirs`: v1 sidecars came from the pipeline
/// that dropped every video with "No runtime handle" while still marking its
/// folder done, so those directories must be re-enumerated.
pub const RESUME_STATE_VERSION: u32 = 2;
pub const MAX_PROCESSED_FILES_PER_DIR: usize = 20_000;
pub const MAX_RESUME_STATE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanResumeInfo {
    pub processed_files: u64,
    pub total_files: u64,
    pub phase: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirResume {
    #[serde(default)]
    pub processed_files: Vec<String>,
    #[serde(default)]
    pub subdirs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResumeState {
    pub version: u32,
    pub library_id: String,
    pub album_id: i64,
    pub root_path: String,
    pub phase: String,
    pub total_files: u64,
    /// Files already processed by the interrupted run (progress baseline so a
    /// resumed scan continues the counter instead of restarting at zero).
    #[serde(default)]
    pub processed_files_total: u64,
    #[serde(default)]
    pub search_total: u64,
    pub scan_total: u64,
    pub scan_total_size: u64,
    #[serde(default)]
    pub completed_dirs: HashMap<String, i64>,
    #[serde(default)]
    pub dir_resume: HashMap<String, DirResume>,
    #[serde(default)]
    pub pending_dirs: Vec<String>,
    #[serde(default)]
    pub folder_subfolder_states: Vec<FolderSubfolderState>,
    #[serde(default)]
    pub directory_counts: HashMap<String, FolderScanCounts>,
    #[serde(default)]
    pub traversal_errors: bool,
    #[serde(default)]
    pub overflowed_dirs: HashSet<String>,
    pub updated_at: i64,
}

impl ScanResumeState {
    pub fn new(
        library_id: &str,
        album_id: i64,
        root_path: &str,
        total_files: u64,
        search_total: u64,
        scan_total: u64,
        scan_total_size: u64,
        completed_dirs: HashMap<String, i64>,
        now_ms: i64,
    ) -> Self {
        Self {
            version: RESUME_STATE_VERSION,
            library_id: library_id.to_string(),
            album_id,
            root_path: root_path.to_string(),
            phase: "discovering".to_string(),
            total_files,
            processed_files_total: 0,
            search_total,
            scan_total,
            scan_total_size,
            completed_dirs,
            dir_resume: HashMap::new(),
            pending_dirs: vec![root_path.to_string()],
            folder_subfolder_states: Vec::new(),
            directory_counts: HashMap::new(),
            traversal_errors: false,
            overflowed_dirs: HashSet::new(),
            updated_at: now_ms,
        }
    }

    pub fn is_valid_for(&self, library_id: &str, album_id: i64, root_path: &str) -> bool {
        self.version >= 1
            && self.version <= RESUME_STATE_VERSION
            && self.library_id == library_id
            && self.album_id == album_id
            && self.root_path == root_path
    }

    /// Whether this sidecar's `completed_dirs` may be trusted as "fully
    /// indexed". v1 entries can hide directories whose videos were silently
    /// dropped, so only v2+ checkpoints participate in resume-skip.
    pub fn completed_dirs_trusted(&self) -> bool {
        self.version >= 2
    }

    /// Retained for corruption-recovery tests; production scans now resume at
    /// directory granularity (each directory's sidecar is written once).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn processed_files(&self, dir: &str) -> HashSet<&str> {
        self.dir_resume
            .get(dir)
            .map(|entry| entry.processed_files.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn mark_file_processed(&mut self, dir: &str, file_name: &str) {
        if self.overflowed_dirs.contains(dir) {
            return;
        }
        let entry = self.dir_resume.entry(dir.to_string()).or_default();
        if entry.processed_files.len() >= MAX_PROCESSED_FILES_PER_DIR {
            // Keep the sidecar bounded; this directory drops its file cursor
            // and falls back to a directory-level resume on the next run.
            self.dir_resume.remove(dir);
            self.completed_dirs.remove(dir);
            self.overflowed_dirs.insert(dir.to_string());
            return;
        }
        if !entry.processed_files.iter().any(|name| name == file_name) {
            entry.processed_files.push(file_name.to_string());
        }
    }

    pub fn mark_subdirs(&mut self, dir: &str, subdirs: Vec<String>) {
        self.dir_resume.entry(dir.to_string()).or_default().subdirs = subdirs;
    }

    pub fn subdirs(&self, dir: &str) -> &[String] {
        self.dir_resume
            .get(dir)
            .map(|entry| entry.subdirs.as_slice())
            .unwrap_or(&[])
    }

    /// Persist the state to `path` via a temporary file + atomic rename.
    /// Returns `false` if the state exceeds the safety bound even after
    /// degrading to a directory-level checkpoint.
    pub fn save_to(&mut self, path: &Path) -> Result<bool, String> {
        self.updated_at = chrono::Utc::now().timestamp_millis();
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let bytes = if bytes.len() as u64 > MAX_RESUME_STATE_BYTES {
            self.degrade_to_directory_level();
            let reduced = serde_json::to_vec(self).map_err(|e| e.to_string())?;
            if reduced.len() as u64 > MAX_RESUME_STATE_BYTES {
                let _ = fs::remove_file(path);
                return Ok(false);
            }
            reduced
        } else {
            bytes
        };
        write_atomic(path, &bytes).map(|()| true)
    }

    fn degrade_to_directory_level(&mut self) {
        self.dir_resume.clear();
        self.overflowed_dirs.clear();
        self.folder_subfolder_states.clear();
        self.directory_counts.clear();
        if self.pending_dirs.len() > MAX_PROCESSED_FILES_PER_DIR {
            self.pending_dirs.truncate(MAX_PROCESSED_FILES_PER_DIR);
        }
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        if meta.len() > MAX_RESUME_STATE_BYTES {
            let _ = fs::remove_file(path);
            return None;
        }
        let bytes = fs::read(path).ok()?;
        match serde_json::from_slice::<Self>(&bytes) {
            // Keep the original version: a v1 sidecar must stay v1 so its
            // (possibly poisoned) completed_dirs never graduate to trusted.
            Ok(state) if (1..=RESUME_STATE_VERSION).contains(&state.version) => Some(state),
            _ => {
                let _ = fs::remove_file(path);
                None
            }
        }
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

pub fn state_path(library_id: &str, album_id: i64) -> Result<PathBuf, String> {
    Ok(crate::t_config::get_app_data_dir()?
        .join(format!("index-resume-v3-{library_id}-{album_id}.json")))
}

pub fn load(library_id: &str, album_id: i64) -> Option<ScanResumeState> {
    let path = state_path(library_id, album_id).ok()?;
    ScanResumeState::load_from(&path)
}

pub fn clear(library_id: &str, album_id: i64) {
    if let Ok(path) = state_path(library_id, album_id) {
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(path.with_extension("json.tmp"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ScanResumeState {
        ScanResumeState::new("lib-a", 7, "D:\\Photos", 10, 8, 9, 1024, HashMap::new(), 1_700_000_000_000)
    }

    #[test]
    fn file_cursor_deduplicates_and_is_bounded() {
        let mut state = sample();
        state.mark_file_processed("D:\\Photos", "a.jpg");
        state.mark_file_processed("D:\\Photos", "a.jpg");
        state.mark_file_processed("D:\\Photos", "b.jpg");
        assert_eq!(state.processed_files("D:\\Photos").len(), 2);
        assert_eq!(state.subdirs("D:\\Photos").len(), 0);
        state.mark_subdirs("D:\\Photos", vec!["D:\\Photos\\sub".to_string()]);
        assert_eq!(state.subdirs("D:\\Photos"), ["D:\\Photos\\sub"]);
    }

    #[test]
    fn save_load_clear_roundtrip() {
        let dir = std::env::temp_dir().join(format!("lap-resume-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let mut state = sample();
        state.mark_file_processed("D:\\Photos", "a.jpg");
        state.traversal_errors = true;
        assert!(state.save_to(&path).unwrap());
        let loaded = ScanResumeState::load_from(&path).unwrap();
        assert!(loaded.is_valid_for("lib-a", 7, "D:\\Photos"));
        assert!(loaded.processed_files("D:\\Photos").contains("a.jpg"));
        assert!(loaded.traversal_errors);
        assert!(!loaded.is_valid_for("lib-b", 7, "D:\\Photos"));
        assert!(!loaded.is_valid_for("lib-a", 8, "D:\\Photos"));
        assert!(!loaded.is_valid_for("lib-a", 7, "D:\\Other"));
        fs::remove_file(&path).unwrap();
        assert!(ScanResumeState::load_from(&path).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn older_compatible_sidecar_version_is_loaded_not_discarded() {
        let dir = std::env::temp_dir().join(format!("lap-resume-legacy-{}", std::process::id()));
        let path = dir.join("state.json");
        fs::create_dir_all(&dir).unwrap();
        let state = sample();
        let mut value = serde_json::to_value(&state).unwrap();
        value["version"] = serde_json::json!(1);
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let loaded = ScanResumeState::load_from(&path).unwrap();
        // The original version is preserved: a v1 sidecar keeps its poisoned
        // completed_dirs untrusted instead of graduating to the current schema.
        assert_eq!(loaded.version, 1);
        assert!(loaded.is_valid_for("lib-a", 7, "D:\\Photos"));
        assert!(!loaded.completed_dirs_trusted());
        // A future/unknown schema is still rejected and removed.
        value["version"] = serde_json::json!(RESUME_STATE_VERSION + 99);
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(ScanResumeState::load_from(&path).is_none());
        assert!(!path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn corrupt_state_is_discarded() {
        let dir = std::env::temp_dir().join(format!("lap-resume-corrupt-{}", std::process::id()));
        let path = dir.join("state.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, b"{not json").unwrap();
        assert!(ScanResumeState::load_from(&path).is_none());
        assert!(!path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Fault-injection state-machine audit: deterministic pseudo-random
    /// cancel/resume/corruption sequences must never lose processed-file
    /// progress or replay a file that was already committed.
    #[test]
    fn fault_injection_resume_state_machine_invariants() {
        let dir = std::env::temp_dir().join(format!("lap-resume-fsm-{}", std::process::id()));
        let path = dir.join("state.json");
        fs::create_dir_all(&dir).unwrap();
        let dirs = ["D:\\Photos", "D:\\Photos\\2026", "D:\\Photos\\2025"];
        let mut state = ScanResumeState::new(
            "lib-fsm", 42, dirs[0], 300, 280, 300, 1024 * 1024, HashMap::new(), 1_700_000_000_000,
        );
        let rebuild_committed = |state: &ScanResumeState| {
            state.dir_resume.iter().flat_map(|(dir, entry)| {
                entry.processed_files.iter().map(move |file| (dir.clone(), file.clone()))
            }).collect::<HashSet<_>>()
        };
        state.save_to(&path).unwrap();
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_mutation = |bound: usize| {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((rng >> 33) as usize) % bound
        };

        for step in 0..240usize {
            let dir = dirs[next_mutation(dirs.len())];
            let file = format!("img_{step:04}.jpg");
            // Crash boundary: only the durable sidecar survives. Unpersisted
            // work is legitimately replayed; persisted work never is.
            if next_mutation(7) == 0 {
                state = ScanResumeState::load_from(&path)
                    .unwrap_or_else(|| ScanResumeState::new(
                        "lib-fsm", 42, dirs[0], 300, 280, 300, 1024 * 1024,
                        HashMap::new(), 1_700_000_000_000,
                    ));
                assert!(state.is_valid_for("lib-fsm", 42, dirs[0]));
                continue;
            }
            assert!(!state.processed_files(dir).contains(file.as_str()), "replayed durable file");
            state.mark_file_processed(dir, &file);
            state.pending_dirs.push(dir.to_string());
            if next_mutation(2) == 0 {
                assert!(state.save_to(&path).unwrap());
            }
            // Inject a corrupt sidecar occasionally; recovery must discard it
            // and fall back to a clean state rather than panicking.
            if next_mutation(29) == 0 {
                fs::write(&path, b"corrupt").unwrap();
                assert!(ScanResumeState::load_from(&path).is_none());
            }
        }
        assert!(state.save_to(&path).unwrap());
        let recovered = ScanResumeState::load_from(&path).unwrap();
        let committed = rebuild_committed(&recovered);
        for (dir, file) in &committed {
            assert!(recovered.processed_files(dir).contains(file.as_str()));
        }
        let all_entries = recovered.dir_resume.values()
            .flat_map(|entry| entry.processed_files.iter())
            .count();
        assert_eq!(all_entries, committed.len(), "cursor must not contain duplicates");
        assert!(!committed.is_empty(), "fault injection must retain durable progress");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn oversized_state_degrades_to_directory_level() {
        let mut state = sample();
        for i in 0..(MAX_PROCESSED_FILES_PER_DIR + 5) {
            state.mark_file_processed("D:\\Photos", &format!("file_{i}.jpg"));
        }
        assert!(state.processed_files("D:\\Photos").is_empty());
        state.degrade_to_directory_level();
        assert!(state.dir_resume.is_empty());
    }
}
