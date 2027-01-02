/**
 * General utility functions.
 * project: Lap
 * author:  julyx10
 * date:    2024-08-08
 */
use crate::t_common;
use crate::metadata::apple_sidecar;
use crate::t_sqlite::{AFile, AFolder, Album, FolderScanState, FolderSubfolderState};
use crate::t_raw_display::RawDisplayOptions;
use chrono::{DateTime, Local, TimeZone, Utc};
use once_cell::sync::Lazy;
use pinyin::ToPinyin;
use rstar::{AABB, PointDistance, RTree, RTreeObject};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Manager};
use walkdir::WalkDir; // https://docs.rs/walkdir/2.5.0/walkdir/

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Saturating non-negative float-to-integer conversions.
///
/// Rust's `as` casts saturate and map NaN to zero; these helpers make the
/// boundary explicit without scattering unchecked casts through the callers.
pub(crate) fn f32_to_u32(value: f32) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation)]
    {
        value as u32
    }
}

pub(crate) fn f64_to_u64(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation)]
    {
        value as u64
    }
}

pub(crate) fn f64_to_i64(value: f64) -> i64 {
    if !value.is_finite() {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation)]
    {
        value as i64
    }
}

pub fn path_exists(path: &str) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub fn directory_accessible(path: &str) -> bool {
    if !fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return false;
    }

    match fs::read_dir(path) {
        Ok(mut entries) => !matches!(entries.next(), Some(Err(_))),
        Err(_) => false,
    }
}

/// Run a synchronous command body with panic isolation (audit item C1).
///
/// A panic inside a synchronous `#[tauri::command]` surfaces to the renderer as
/// an opaque invocation failure, and Tauri's generated dispatch cannot be
/// wrapped from the outside. Converting the unwind into a normal `Err` keeps the
/// message actionable while the existing panic hook still writes `crash.log`.
pub fn guard_command<T>(name: &str, body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    match panic::catch_unwind(AssertUnwindSafe(body)) {
        Ok(result) => result,
        Err(payload) => {
            let detail = if let Some(text) = payload.downcast_ref::<&str>() {
                (*text).to_string()
            } else if let Some(text) = payload.downcast_ref::<String>() {
                text.clone()
            } else {
                "unknown panic payload".to_string()
            };
            crate::t_log::lap_warn!("Command '{name}' panicked: {detail}");
            Err(format!("Internal error in {name}: {detail}"))
        }
    }
}

pub fn trash_path(path: &str) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|_| format!("Path does not exist: {path}"))?;
    if !metadata.is_file() {
        return Err(format!("Trash only supports files: {path}"));
    }

    move_to_trash(path).map_err(|error| error.to_string())?;

    if path_exists(path) {
        return Err(format!(
            "Failed to move path to Trash. The path still exists on disk: {path}"
        ));
    }

    Ok(())
}

#[cfg(target_os = "macos")]
fn finder_script_safe_path(path: &str) -> bool {
    // trash 3.3.1's Finder backend interpolates the path into AppleScript
    // without escaping. Do not pass quotes, backslashes or control characters
    // to it; use NSFileManager for those names instead.
    !path.chars().any(|c| c == '"' || c == '\\' || c.is_control())
}

#[cfg(target_os = "macos")]
fn finder_trash_path(path: &Path) -> Option<PathBuf> {
    let canonical = path.parent()?.canonicalize().ok()?.join(path.file_name()?);
    canonical.to_str().is_some_and(finder_script_safe_path).then_some(canonical)
}

#[cfg(target_os = "macos")]
pub(crate) fn move_to_trash(path: &str) -> Result<(), trash::Error> {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};

    // Finder records the original location for Put Back. NSFileManager is a
    // safe fallback when Automation is denied or the filename cannot be safely
    // interpolated into Finder's AppleScript.
    if let Some(canonical) = finder_trash_path(Path::new(path)) {
        let mut finder = trash::TrashContext::default();
        finder.set_delete_method(DeleteMethod::Finder);
        if finder.delete(canonical).is_ok() && !path_exists(path) {
            return Ok(());
        }
    }
    if !path_exists(path) {
        return Ok(());
    }
    let mut fallback = trash::TrashContext::default();
    fallback.set_delete_method(DeleteMethod::NsFileManager);
    fallback.delete(path)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn move_to_trash(path: &str) -> Result<(), trash::Error> {
    trash::delete(path)
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn move_folder_to_trash(path: &str) -> Result<(), trash::Error> {
    move_to_trash(path)
}

#[cfg(target_os = "windows")]
pub(crate) fn move_folder_to_trash(path: &str) -> Result<(), trash::Error> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        COPYENGINE_E_USER_CANCELLED, FOF_ALLOWUNDO, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
        FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IShellItem,
        SHCreateItemFromParsingName,
    };

    let absolute_path = std::path::absolute(path).map_err(|error| trash::Error::CouldNotAccess {
        target: format!("{path}: {error}"),
    })?;
    let wide_path: Vec<_> = absolute_path.as_os_str().encode_wide().chain([0]).collect();
    let windows_error = |error: windows::core::Error| trash::Error::Os {
        code: error.code().0,
        description: error.to_string(),
    };

    // The trash crate enumerates the directory tree on Windows. Queue a single
    // Shell item on an STA thread so Explorer recycles the folder as a unit.
    let operation = std::thread::Builder::new().spawn(move || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(windows_error)?;
        let result = (|| {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)?;
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            operation.SetOperationFlags(
                FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_SILENT | FOF_NOERRORUI
                    | FOFX_EARLYFAILURE | FOF_WANTNUKEWARNING,
            )?;
            operation.DeleteItem(&item, None)?;
            operation.PerformOperations()?;
            if operation.GetAnyOperationsAborted()?.as_bool() {
                return Err(windows::core::Error::from_hresult(COPYENGINE_E_USER_CANCELLED));
            }
            Ok(())
        })();
        CoUninitialize();
        result.map_err(windows_error)
    }).map_err(|error| trash::Error::Unknown { description: error.to_string() })?;
    operation.join().map_err(|_| trash::Error::Unknown {
        description: "Windows folder recycle operation did not finish".into(),
    })?
}

pub fn delete_file_permanently(path: &str) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| {
        format!(
            "Failed to read metadata before permanent delete: {path} ({e})"
        )
    })?;

    if metadata.is_dir() {
        return Err(format!(
            "Permanent delete only supports files, not directories: {path}"
        ));
    }

    fs::remove_file(path)
        .map_err(|e| format!("Failed to permanently delete file: {path} ({e})"))?;

    if path_exists(path) {
        return Err(format!(
            "Failed to permanently delete file. The path still exists on disk: {path}"
        ));
    }

    Ok(())
}

pub fn delete_folder_permanently(path: &str) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| {
        format!(
            "Failed to read metadata before permanent delete: {path} ({e})"
        )
    })?;

    if !metadata.is_dir() {
        return Err(format!(
            "Permanent folder delete only supports directories, not files: {path}"
        ));
    }

    fs::remove_dir_all(path)
        .map_err(|e| format!("Failed to permanently delete folder: {path} ({e})"))?;

    if path_exists(path) {
        return Err(format!(
            "Failed to permanently delete folder. The path still exists on disk: {path}"
        ));
    }

    Ok(())
}

// reverse geocoder
#[derive(serde::Deserialize)]
pub struct GeoRecord {
    pub lat: f64,
    pub lon: f64,
    pub name: String,
    pub admin1: String,
    pub admin2: String,
    pub cc: String,
}

struct CityPoint {
    xyz: [f64; 3],
    idx: u32,
}

impl RTreeObject for CityPoint {
    type Envelope = AABB<[f64; 3]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xyz)
    }
}

impl PointDistance for CityPoint {
    fn distance_2(&self, point: &[f64; 3]) -> f64 {
        let dx = self.xyz[0] - point[0];
        let dy = self.xyz[1] - point[1];
        let dz = self.xyz[2] - point[2];
        dx * dx + dy * dy + dz * dz
    }
}

fn lat_lon_to_xyz(lat: f64, lon: f64) -> [f64; 3] {
    let lat = lat.to_radians();
    let lon = lon.to_radians();
    [lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin()]
}

pub struct ReverseGeocoder {
    records: Vec<GeoRecord>,
    tree: RTree<CityPoint>,
}

pub struct SearchResult<'a> {
    pub record: &'a GeoRecord,
}

impl ReverseGeocoder {
    pub fn new() -> ReverseGeocoder {
        let cities = include_str!("../data/cities.csv");
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(true)
            .from_reader(cities.as_bytes());
        let mut records: Vec<GeoRecord> = Vec::with_capacity(150_000);
        let mut points: Vec<CityPoint> = Vec::with_capacity(150_000);
        for row in reader.deserialize() {
            let r: GeoRecord = row.expect("malformed cities.csv row");
            points.push(CityPoint {
                xyz: lat_lon_to_xyz(r.lat, r.lon),
                idx: u32::try_from(records.len()).unwrap_or(u32::MAX),
            });
            records.push(r);
        }
        ReverseGeocoder {
            records,
            tree: RTree::bulk_load(points),
        }
    }

    pub fn search(&self, loc: (f64, f64)) -> Option<SearchResult<'_>> {
        if self.tree.size() == 0 {
            return None;
        }
        if loc.0.is_nan() || loc.1.is_nan() {
            return None;
        }
        let query = lat_lon_to_xyz(loc.0, loc.1);
        // Guard against panics inside the R-tree's internal unwraps; the geocoder
        // must never take the app down when the index is corrupted.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.tree.nearest_neighbor(query)
        }));
        match result {
            Ok(Some(nearest)) => Some(SearchResult {
                record: &self.records[nearest.idx as usize],
            }),
            Ok(None) => {
                crate::t_log::lap_warn!(
                    "Geocoder: no nearest neighbor found for ({}, {})",
                    loc.0, loc.1
                );
                None
            }
            Err(_) => {
                crate::t_log::lap_warn!(
                    "Geocoder: rstar nearest_neighbor panicked for ({}, {})",
                    loc.0, loc.1
                );
                None
            }
        }
    }

    pub fn search_by_name(&self, query: &str, limit: usize) -> Vec<&GeoRecord> {
        let trimmed = query.trim().to_lowercase();
        if trimmed.is_empty() || limit == 0 {
            return Vec::new();
        }
        let tokens: Vec<&str> = trimmed
            .split(|c: char| c.is_whitespace() || c == ',' || c == '，')
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return Vec::new();
        }
        let eq_ci = |haystack: &str, needle_lower: &str| {
            if haystack.is_ascii() && needle_lower.is_ascii() {
                haystack.eq_ignore_ascii_case(needle_lower)
            } else {
                haystack.to_lowercase() == needle_lower
            }
        };
        let starts_with_ci = |haystack: &str, needle_lower: &str| {
            if haystack.is_ascii() && needle_lower.is_ascii() {
                haystack.len() >= needle_lower.len()
                    && haystack.as_bytes()[..needle_lower.len()]
                        .eq_ignore_ascii_case(needle_lower.as_bytes())
            } else {
                haystack.to_lowercase().starts_with(needle_lower)
            }
        };
        let contains_ci = |haystack: &str, needle_lower: &str| {
            if needle_lower.is_empty() {
                return true;
            }
            if haystack.is_ascii() && needle_lower.is_ascii() {
                let nb = needle_lower.as_bytes();
                haystack
                    .as_bytes()
                    .windows(nb.len())
                    .any(|w| w.eq_ignore_ascii_case(nb))
            } else {
                haystack.to_lowercase().contains(needle_lower)
            }
        };
        let mut matches: Vec<(u8, usize, &GeoRecord)> = Vec::new();
        for record in &self.records {
            let all_match = tokens.iter().all(|tok| {
                contains_ci(&record.name, tok)
                    || contains_ci(&record.admin1, tok)
                    || contains_ci(&record.admin2, tok)
                    || eq_ci(&record.cc, tok)
            });
            if !all_match {
                continue;
            }
            let rank = if eq_ci(&record.name, &trimmed) {
                0
            } else if starts_with_ci(&record.name, tokens[0]) {
                1
            } else if contains_ci(&record.name, tokens[0]) {
                2
            } else {
                3
            };
            matches.push((rank, record.name.len(), record));
        }
        matches.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.name.cmp(&b.2.name))
                .then_with(|| a.2.cc.cmp(&b.2.cc))
        });
        matches.truncate(limit);
        matches.into_iter().map(|(_, _, r)| r).collect()
    }
}

pub static GEOCODER: Lazy<ReverseGeocoder> = Lazy::new(|| {
    println!("Initializing ReverseGeocoder...");
    ReverseGeocoder::new()
});

// #[cfg(target_os = "windows")]
// use std::os::windows::fs::MetadataExt; // Windows-specific extensions

#[derive(serde::Serialize)]
pub struct PackageInfo {
    name: String,
    version: String,
    commit_hash: Option<String>,
    description: String,
    authors: Vec<String>,
    repository: Option<String>,
    license: Option<String>,
    homepage: Option<String>,
}

impl PackageInfo {
    pub fn new(commit_hash: &str) -> Self {
        Self {
            name: env!("CARGO_PKG_NAME").to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            commit_hash: (!commit_hash.is_empty()).then(|| commit_hash.to_string()),
            description: env!("CARGO_PKG_DESCRIPTION").to_string(),
            authors: env!("CARGO_PKG_AUTHORS")
                .split(':')
                .map(std::string::ToString::to_string)
                .collect(),
            repository: option_env!("CARGO_PKG_REPOSITORY").map(std::string::ToString::to_string),
            license: option_env!("CARGO_PKG_LICENSE").map(std::string::ToString::to_string),
            homepage: option_env!("CARGO_PKG_HOMEPAGE").map(std::string::ToString::to_string),
        }
    }
}

/// FileNode struct to represent a file system node
#[derive(serde::Serialize)]
pub struct FileNode {
    id: Option<i64>, // unique id(in database)
    name: String,    // folder name
    path: String,    // folder path
    created_at: Option<i64>,
    modified_at: Option<i64>,
    is_dir: bool, // is directory
    is_expanded: bool,
    has_subfolders: bool,
    is_favorite: bool,
    is_excluded_from_search: bool,
    is_unscanned: bool,
    children: Option<Vec<Self>>,
}

impl FileNode {
    /// Create a new FileNode
    fn new(
        path: &str,
        is_dir: bool,
        is_expanded: bool,
        created_at: Option<i64>,
        modified_at: Option<i64>,
    ) -> Self {
        FileNode {
            id: None,
            name: get_file_name(path),
            path: path.to_string(),
            created_at,
            modified_at,
            is_dir,
            is_expanded,
            has_subfolders: false,
            is_favorite: false,
            is_excluded_from_search: false,
            is_unscanned: false,
            children: None,
        }
    }

    /// Read folders from a path and build a FileNode
    pub fn build_nodes(path: &str, is_recursive: bool, sort: i64) -> Result<Self, String> {
        let root_path = Path::new(&path);

        // Check if the path exists and is a directory
        if !root_path.exists() {
            return Err(format!("Path does not exist: {path}"));
        }

        if !root_path.is_dir() {
            return Err(format!("Path is not a directory: {path}"));
        }

        // Create the root FileNode
        let root_meta = fs::metadata(root_path).ok();
        let mut root_node = FileNode::new(
            path,
            root_path.is_dir(),
            false,
            root_meta
                .as_ref()
                .and_then(|m| systemtime_to_timestamp(m.created().ok())),
            root_meta
                .as_ref()
                .and_then(|m| systemtime_to_timestamp(m.modified().ok())),
        );

        // Recursively read subfolders and files
        let album = Album::get_all_albums()?.into_iter()
            .filter(|album| root_path.starts_with(&album.path))
            .max_by_key(|album| Path::new(&album.path).components().count());
        root_node.children = Some(Self::recurse_nodes(root_path, is_recursive, sort, album.as_ref())?);
        root_node.has_subfolders = root_node
            .children
            .as_ref()
            .is_some_and(|children| !children.is_empty());

        let mut paths = vec![root_node.path.clone()];
        if let Some(children) = &root_node.children {
            Self::collect_paths(children, &mut paths);
        }
        let flags = AFolder::get_flags_many(&paths).unwrap_or_else(|error| {
            crate::t_log::lap_warn!("Failed to read folder flags: {error}");
            HashMap::new()
        });
        let deferred = match album.as_ref() {
            Some(album) if album.last_scan_time.unwrap_or(0) == 0 =>
                FolderScanState::deferred_albums()?.contains(&album.id.unwrap_or(0)),
            _ => false,
        };
        root_node.apply_flags(&flags, deferred);

        Ok(root_node)
    }

    fn collect_paths(nodes: &[Self], paths: &mut Vec<String>) {
        for node in nodes {
            paths.push(node.path.clone());
            if let Some(children) = &node.children {
                Self::collect_paths(children, paths);
            }
        }
    }

    fn apply_flags(&mut self, flags: &HashMap<String, (i64, bool, bool, bool)>, deferred: bool) {
        self.is_unscanned = deferred;
        if let Some((id, favorite, excluded, scanned)) = flags.get(&self.path) {
            self.id = Some(*id);
            self.is_unscanned = deferred && !scanned;
            self.is_favorite = *favorite;
            self.is_excluded_from_search = *excluded;
        }
        if let Some(children) = self.children.as_mut() {
            for child in children {
                child.apply_flags(flags, deferred);
            }
        }
    }

    /// Recurse sub-folders
    fn recurse_nodes(path: &Path, is_recursive: bool, sort: i64, album: Option<&Album>) -> Result<Vec<Self>, String> {
        let mut nodes: Vec<FileNode> = Vec::new();
        let mut sync_timestamps: Vec<Option<i64>> = Vec::new();

        for entry in WalkDir::new(path)
            .min_depth(1)
            .max_depth(1)
            .into_iter()
            .filter_entry(|entry| is_visible_or_root(entry) && !album.is_some_and(|album| album.excludes_path(entry.path())))
        {
            let entry = entry.map_err(|e| e.to_string())?;
            let entry_path = entry.path();
            let path_str = entry_path.to_string_lossy().to_string();

            if entry.file_type().is_dir() {
                let metadata = fs::metadata(entry_path).ok();
                let sync_ts = metadata.as_ref().and_then(folder_sync_timestamp);
                let mut node = FileNode::new(
                    &path_str,
                    true,
                    false,
                    metadata
                        .as_ref()
                        .and_then(|m| systemtime_to_timestamp(m.created().ok())),
                    metadata
                        .as_ref()
                        .and_then(|m| systemtime_to_timestamp(m.modified().ok())),
                );

                if is_recursive {
                    node.children = Some(Self::recurse_nodes(entry_path, is_recursive, sort, album)?);
                    node.has_subfolders = node
                        .children
                        .as_ref()
                        .is_some_and(|children| !children.is_empty());
                }

                nodes.push(node);
                sync_timestamps.push(sync_ts);
            }
        }

        if !is_recursive {
            Self::hydrate_subfolder_states(&mut nodes, &sync_timestamps);
        }

        match sort {
            1 => nodes.sort_by(|a, b| {
                natural_sort_key(&b.name.to_lowercase())
                    .cmp(&natural_sort_key(&a.name.to_lowercase()))
            }),
            2 => nodes.sort_by(|a, b| {
                a.modified_at
                    .or(a.created_at)
                    .unwrap_or(0)
                    .cmp(&b.modified_at.or(b.created_at).unwrap_or(0))
            }),
            3 => nodes.sort_by(|a, b| {
                b.modified_at
                    .or(b.created_at)
                    .unwrap_or(0)
                    .cmp(&a.modified_at.or(a.created_at).unwrap_or(0))
            }),
            _ => nodes.sort_by(|a, b| {
                natural_sort_key(&a.name.to_lowercase())
                    .cmp(&natural_sort_key(&b.name.to_lowercase()))
            }),
        }
        Ok(nodes)
    }

    /// Resolve direct-child state from the cache in one database query.  A
    /// shallow directory read is only needed when a folder has changed since
    /// it was indexed (or has not yet been indexed).
    fn hydrate_subfolder_states(nodes: &mut [Self], sync_timestamps: &[Option<i64>]) {
        let paths = nodes.iter().map(|node| node.path.clone()).collect::<Vec<_>>();
        let cached = FolderSubfolderState::get_many(&paths).unwrap_or_else(|error| {
            crate::t_log::lap_warn!("Failed to read folder subfolder-state cache: {error}");
            HashMap::new()
        });
        for (node, sync_ts) in nodes.iter_mut().zip(sync_timestamps.iter().copied()) {
            let cached_state = cached.get(&node.path);
            if let (Some(current_ts), Some(state)) = (sync_ts, cached_state) {
                if state.modified_at == Some(current_ts) {
                    node.has_subfolders = state.has_subfolders;
                    continue;
                }
            }

            // An unreadable directory is not known to be a leaf. Keep its
            // expand control available so a transient permission or network
            // error does not make the branch inaccessible from the sidebar.
            node.has_subfolders = detect_visible_subfolder(Path::new(&node.path)).unwrap_or(true);
        }
    }
}

/// True when the file name starts with `.` (Unix dotfile convention).
/// Non-UTF-8 names are silently treated as not-hidden.
fn is_dotfile(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|s| s.starts_with('.'))
}

/// True on Windows when `FILE_ATTRIBUTE_HIDDEN` is set; always false on other platforms.
#[cfg(target_os = "windows")]
fn has_hidden_attribute(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    (metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0
}

#[cfg(not(target_os = "windows"))]
fn has_hidden_attribute(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// True on Windows for a cloud-only placeholder (OneDrive Files On-Demand):
/// reading its content downloads it, reading this attribute does not.
#[cfg(target_os = "windows")]
pub fn is_cloud_only(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    windows_content_is_offline(metadata.file_attributes())
}

#[cfg(any(target_os = "windows", test))]
fn windows_content_is_offline(attributes: u32) -> bool {
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    attributes & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(target_os = "macos")]
pub fn is_cloud_only(metadata: &std::fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    const SF_DATALESS: u32 = 0x4000_0000;
    (metadata.st_flags() & SF_DATALESS) != 0
}

// Other platforms have no supported placeholder detection yet.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn is_cloud_only(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// True when reading the file's content cannot trigger a cloud download.
/// Reads the live attributes, never the catalog's stored state.
pub fn content_readable(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && !is_cloud_only(&m))
}

/// True for an existing cloud-only file (live attributes).
pub fn is_cloud_only_path(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|m| is_cloud_only(&m))
}

pub(crate) fn online_only_message(path: &Path) -> String {
    format!("File is online-only. Download it in your cloud storage app first: {}", path.display())
}

pub(crate) fn require_local_content(path: &Path) -> std::io::Result<()> {
    if is_cloud_only(&fs::metadata(path)?) {
        return Err(std::io::Error::other(online_only_message(path)));
    }
    Ok(())
}

pub(crate) fn open_local_content(path: &Path) -> std::io::Result<fs::File> {
    require_local_content(path)?;
    fs::File::open(path)
}

pub fn is_hidden(entry: &walkdir::DirEntry) -> bool {
    is_dotfile(entry.file_name())
        || entry
            .metadata()
            .ok()
            .is_some_and(|m| has_hidden_attribute(&m))
}

/// Predicate for `WalkDir::filter_entry`. Always keeps the walk root (depth 0)
/// so an explicitly-selected NTFS volume root — which can report
/// `Hidden | System` attributes — is still traversed. Hidden filtering applies
/// only below the root.
pub fn is_visible_or_root(entry: &walkdir::DirEntry) -> bool {
    entry.depth() == 0
        || (!is_hidden(entry) && !is_own_cache_directory(entry.path()))
}

/// The app's own thumbnail cache, wherever it lives.
///
/// It must never be scanned as content: the cache is full of `.jpg` files, so
/// indexing it makes the catalog grow with its own thumbnails, and every
/// generated thumbnail then looks like a new photo — the scan never converges.
/// The default cache lives in the app data directory, but a user-chosen cache
/// directory can point inside a library, so filter by name as well.
/// Last-line guard before a destructive file operation (audit item M1).
///
/// The app deliberately lets the user move files anywhere they choose, so this
/// is not a sandbox. It refuses the shapes that only appear when a caller passed
/// something it should never have: an empty or relative path, an embedded NUL,
/// a filesystem root, or a Windows system directory. Legitimate user paths under
/// any drive or profile keep working.
pub fn validate_destructive_target(path: &str) -> Result<(), String> {
    validate_destructive_shape(path)?;
    // The lexical pass cannot see through `..`, symlinks, junctions or 8.3
    // aliases, so repeat it against the canonical parent and the unchanged
    // final component. The target itself may already be gone (retry after a
    // partial delete), which is why only the parent is canonicalized.
    let candidate = Path::new(path);
    if let (Some(parent), Some(name)) = (candidate.parent(), candidate.file_name())
        && let Ok(canonical_parent) = parent.canonicalize()
    {
        let canonical = strip_verbatim_prefix(canonical_parent.join(name).to_string_lossy().as_ref());
        if canonical != path {
            validate_destructive_shape(&canonical)?;
        }
    }
    Ok(())
}

/// `fs::canonicalize` returns `\\?\C:\...` (or `\\?\UNC\server\...`) on Windows.
/// The protected-directory comparison works on plain paths, so drop the prefix.
fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!("\\\\{rest}");
    }
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}

fn validate_destructive_shape(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("refusing an empty path".to_string());
    }
    if path.contains('\0') {
        return Err("refusing a path with an embedded NUL".to_string());
    }
    let candidate = std::path::Path::new(path);
    if !candidate.is_absolute() {
        return Err(format!("refusing a relative path: {path}"));
    }
    // \?\C:\  -> components: Prefix, RootDir, Normal(..)
    if candidate.parent().is_none() || candidate.components().count() <= 1 {
        return Err(format!("refusing the filesystem root: {path}"));
    }

    #[cfg(windows)]
    {
        let normalized = path.replace('/', "\\").to_ascii_lowercase();
        let trimmed = normalized.trim_end_matches('\\');
        // A drive root such as "c:" or "c:\".
        if trimmed.len() <= 2 && trimmed.ends_with(':') {
            return Err(format!("refusing a drive root: {path}"));
        }
        const PROTECTED: [&str; 5] = [
            "c:\\windows",
            "c:\\program files",
            "c:\\program files (x86)",
            "c:\\programdata",
            "c:\\$recycle.bin",
        ];
        for root in PROTECTED {
            if trimmed == root || trimmed.starts_with(&format!("{root}\\")) {
                return Err(format!("refusing a system directory: {path}"));
            }
        }
    }

    Ok(())
}

pub fn is_own_cache_directory(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "lap-thumbnail-cache")
}

/// Hidden-file check for `std::fs::DirEntry` (used by fs::read_dir callers).
/// Note: `file_name()` returns an owned `OsString` (unlike `walkdir::DirEntry`'s `&OsStr`).
pub fn is_fs_entry_hidden(entry: &std::fs::DirEntry) -> bool {
    is_dotfile(&entry.file_name())
        || entry
            .metadata()
            .ok()
            .is_some_and(|m| has_hidden_attribute(&m))
}

/// Detect whether a directory contains a visible direct subdirectory.
/// This is only used to fill a missing or stale cache entry.
pub fn detect_visible_subfolder(path: &Path) -> std::io::Result<bool> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry
            .file_type()
            .is_ok_and(|file_type| file_type.is_dir())
            && !is_fs_entry_hidden(&entry)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

// file metadata struct
#[derive(serde::Serialize)]
pub struct FileInfo {
    pub file_path: String,
    pub file_name: String,
    pub file_type: Option<String>, // file type (dir, file)
    pub created: Option<i64>,
    pub modified: Option<i64>, // modified date as a timestamp
    pub file_size: i64,
    pub inode: u64,
}

impl FileInfo {
    /// Get file info from a folder/file path (on Windows)
    pub fn new(file_path: &str) -> Result<Self, String> {
        // Convert the string path into a Path object
        let path = Path::new(file_path);
        let metadata = fs::metadata(path).map_err(|e| e.to_string())?;

        let inode = file_id(path).unwrap_or(0);

        Ok(FileInfo {
            file_path: file_path.to_string(),
            file_name: get_file_name(file_path),
            file_type: metadata.file_type().is_dir().then(|| "dir".to_string()),
            created: systemtime_to_timestamp(metadata.created().ok()),
            modified: systemtime_to_timestamp(metadata.modified().ok()),
            file_size: metadata.len() as i64,
            inode,
        })
    }
}

/// Return a stable filesystem identifier for rename detection.
#[cfg(unix)]
fn file_id(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|m| m.ino())
}

#[cfg(windows)]
fn file_id(path: &Path) -> Option<u64> {
    file_identity(path).map(|(_, id)| id)
}

#[cfg(unix)]
pub(crate) fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(windows)]
pub(crate) fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use win32_imports::*;

    let path_wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let handle = CreateFileW(
            path_wide.as_ptr(),
            0,   // dwDesiredAccess — 0 is sufficient for metadata
            0x7, // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
            core::ptr::null_mut(),
            3,           // OPEN_EXISTING
            0x0200_0000, // FILE_FLAG_BACKUP_SEMANTICS (required for directories)
            core::ptr::null_mut(), // null template HANDLE
        );
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut info = core::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>();
        let ok = GetFileInformationByHandle(handle, &mut info);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        Some((info.dwVolumeSerialNumber as u64,
            ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64)))
    }
}

#[cfg(windows)]
mod win32_imports {
    #![allow(non_camel_case_types, non_snake_case, unused)]

    pub type FileHandle = isize;

    #[repr(C)]
    pub struct FileTime {
        pub dwLowDateTime: u32,
        pub dwHighDateTime: u32,
    }

    #[repr(C)]
    pub struct BY_HANDLE_FILE_INFORMATION {
        pub dwFileAttributes: u32,
        pub ftCreationTime: FileTime,
        pub ftLastAccessTime: FileTime,
        pub ftLastWriteTime: FileTime,
        pub dwVolumeSerialNumber: u32,
        pub nFileSizeHigh: u32,
        pub nFileSizeLow: u32,
        pub nNumberOfLinks: u32,
        pub nFileIndexHigh: u32,
        pub nFileIndexLow: u32,
    }

    pub const INVALID_HANDLE_VALUE: FileHandle = -1isize;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *mut core::ffi::c_void,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *mut core::ffi::c_void,
        ) -> FileHandle;

        pub fn GetFileInformationByHandle(
            hFile: FileHandle,
            lpFileInformation: *mut BY_HANDLE_FILE_INFORMATION,
        ) -> i32;

        pub fn CloseHandle(hObject: FileHandle) -> i32;

    }
}

pub fn authorize_directory_scope(
    app_handle: &tauri::AppHandle,
    dir_path: &str,
) -> Result<(), String> {
    let scopes = app_handle.state::<tauri::Scopes>();
    scopes
        .allow_directory(dir_path, true)
        .map_err(|e| format!("Failed to authorize directory '{dir_path}': {e}"))?;
    // Album roots are the only files the asset/media scope may serve (the static
    // scope in tauri.conf.json is just the app cache). The scope matches the
    // canonicalized request path against the patterns it was handed, so register
    // the canonical form too when it differs: a stored path whose casing or
    // symlink target differs from the on-disk one would otherwise be denied.
    if let Ok(canonical) = std::fs::canonicalize(dir_path) {
        let canonical = canonical.to_string_lossy();
        if canonical != dir_path {
            scopes
                .allow_directory(canonical.as_ref(), true)
                .map_err(|e| format!("Failed to authorize directory '{canonical}': {e}"))?;
        }
    }
    Ok(())
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct RelinkProgress {
    checked: u64,
    matched: u64,
    changed: u64,
    missing: u64,
    added: u64,
}

static RELINK_CHECKS: Lazy<Mutex<HashMap<String, Arc<std::sync::atomic::AtomicBool>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

pub(crate) fn cancel_album_relink(request_id: &str) {
    if let Some(cancel) = RELINK_CHECKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(request_id)
    {
        cancel.store(true, std::sync::atomic::Ordering::Release);
    }
}

// One catalog map, a bounded queue, and four metadata readers. No disk-file list is retained.
fn compare_relink_directory(
    catalog: crate::t_sqlite::RelinkCatalog,
    album: &Album,
    target: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &(impl Fn(RelinkProgress) -> Result<(), String> + Sync),
) -> Result<RelinkProgress, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let state = Mutex::new((
        catalog.entries,
        RelinkProgress {
            missing: catalog.unmatched,
            ..Default::default()
        },
        Instant::now(),
        None::<String>,
    ));
    let failed = AtomicBool::new(false);
    let (sender, receiver) = std::sync::mpsc::sync_channel::<PathBuf>(64);
    let receiver = Mutex::new(receiver);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let (receiver, state, failed) = (&receiver, &state, &failed);
            scope.spawn(move || loop {
                let path = match receiver.lock().unwrap_or_else(std::sync::PoisonError::into_inner).recv() {
                    Ok(path) => path,
                    Err(_) => break,
                };
                if cancel.load(Ordering::Acquire) || failed.load(Ordering::Acquire) {
                    continue;
                }
                let metadata = fs::metadata(&path);
                let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                match metadata {
                    Ok(metadata) if metadata.is_file() => {
                        let relative = path
                            .strip_prefix(target)
                            .expect("walked path belongs to target");
                        if let Some(sizes) = state.0.remove(relative) {
                            for size in sizes {
                                if metadata.len() == size {
                                    state.1.matched += 1;
                                } else {
                                    state.1.changed += 1;
                                }
                            }
                        } else {
                            state.1.added += 1;
                        }
                        state.1.checked += 1;
                        if state.2.elapsed() >= Duration::from_millis(100) {
                            if let Err(error) = progress(state.1.clone()) {
                                state.3 = Some(error);
                                failed.store(true, Ordering::Release);
                            }
                            state.2 = Instant::now();
                        }
                    }
                    _ => {
                        state.3 = Some("album.relink.errors.unavailable".into());
                        failed.store(true, Ordering::Release);
                    }
                }
            });
        }
        for entry in WalkDir::new(target).follow_links(false).max_open(16) {
            if cancel.load(Ordering::Acquire) || failed.load(Ordering::Acquire) {
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).3 =
                        Some("album.relink.errors.unavailable".into());
                    break;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(target)
                .expect("walked path belongs to target");
            let indexed = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0
                .contains_key(relative);
            if !indexed {
                let kind = entry.path().to_str().and_then(get_file_type);
                if !kind.is_some_and(|kind| album.allows_file_type(kind))
                    || Album::path_is_excluded(target, &album.excluded_folders, entry.path())
                {
                    continue;
                }
            }
            if sender.send(entry.into_path()).is_err() {
                break;
            }
        }
        drop(sender);
    });
    if cancel.load(Ordering::Acquire) {
        return Err("album.relink.errors.cancelled".into());
    }
    let (remaining, mut result, _, error) = state.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(error) = error {
        return Err(error);
    }
    result.missing += remaining
        .values()
        .map(|sizes| sizes.len() as u64)
        .sum::<u64>();
    progress(result.clone())?;
    Ok(result)
}

pub(crate) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", rest));
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
        path
    }
    #[cfg(not(windows))]
    {
        path
    }
}

pub(crate) fn strip_path_prefix_platform(path: &Path, base: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(base) {
        return Some(rel.to_path_buf());
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let path_comps: Vec<_> = path.components().collect();
        let base_comps: Vec<_> = base.components().collect();
        if base_comps.len() > path_comps.len() {
            return None;
        }
        for (p, b) in path_comps.iter().zip(base_comps.iter()) {
            if p.as_os_str().to_string_lossy().to_lowercase()
                != b.as_os_str().to_string_lossy().to_lowercase()
            {
                return None;
            }
        }
        let mut rel = PathBuf::new();
        for comp in &path_comps[base_comps.len()..] {
            rel.push(comp.as_os_str());
        }
        Some(rel)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

// Filesystem preflight may wait on an offline NAS. Never run it under library/writer locks.
pub(crate) fn validate_relink_location(
    expected_path: &str,
    target: &str,
    locations: &[String],
) -> Result<PathBuf, String> {
    let target = strip_windows_verbatim_prefix(
        fs::canonicalize(target).map_err(|_| "album.relink.errors.unavailable")?,
    );
    if !target.is_dir() {
        return Err("album.relink.errors.unavailable".into());
    }
    fs::read_dir(&target).map_err(|_| "album.relink.errors.unavailable")?;
    let old = fs::canonicalize(expected_path)
        .map(strip_windows_verbatim_prefix)
        .unwrap_or_else(|_| strip_windows_verbatim_prefix(PathBuf::from(expected_path)));
    if strip_path_prefix_platform(&target, &old).is_some_and(|r| r.as_os_str().is_empty()) {
        return Err("album.relink.errors.same".into());
    }
    for path in locations {
        let other = fs::canonicalize(path)
            .map(strip_windows_verbatim_prefix)
            .unwrap_or_else(|_| strip_windows_verbatim_prefix(PathBuf::from(path)));
        if strip_path_prefix_platform(&target, &other).is_some()
            || strip_path_prefix_platform(&other, &target).is_some()
        {
            return Err("album.relink.errors.overlap".into());
        }
    }
    Ok(target)
}

pub(crate) fn preview_album_relink(
    library_id: &str,
    album_id: i64,
    expected_path: &str,
    target: Option<&str>,
    request_id: &str,
    progress: impl Fn(RelinkProgress) -> Result<(), String> + Sync,
) -> Result<serde_json::Value, String> {
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    RELINK_CHECKS
        .lock()
        .map_err(|_| "album.relink.errors.failed")?
        .insert(request_id.to_owned(), cancel.clone());
    let result = (|| {
        progress(RelinkProgress::default())?;
        let (catalog, album, locations) = crate::t_cmds::with_current_library(library_id, || {
            let conn = crate::t_sqlite::open_conn()?;
            let catalog = Album::relink_catalog(&conn, album_id, expected_path, target.is_some())?;
            let album = Album::get_album_by_id(album_id)?;
            let locations = Album::relink_locations(&conn, album_id, expected_path)?;
            Ok((catalog, album, locations))
        })?;
        let Some(target) = target else {
            return Ok(
                serde_json::json!({"files":catalog.files,"folders":catalog.folders,"size":catalog.size}),
            );
        };
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err("album.relink.errors.cancelled".into());
        }
        let target = validate_relink_location(expected_path, target, &locations)?;
        let result = compare_relink_directory(catalog, &album, &target, &cancel, &progress)?;
        Ok(
            serde_json::json!({"target":target,"checked":result.checked,"matched":result.matched,"changed":result.changed,"missing":result.missing,"added":result.added}),
        )
    })();
    RELINK_CHECKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(request_id);
    result
}

pub(crate) fn relink_album(
    app_handle: &tauri::AppHandle,
    library_id: &str,
    album_id: i64,
    expected_path: &str,
    target: &str,
) -> Result<Album, String> {
    let locations = crate::t_cmds::with_current_library(library_id, || {
        let conn = crate::t_sqlite::open_conn()?;
        Album::relink_locations(&conn, album_id, expected_path)
    })?;
    let target = validate_relink_location(expected_path, target, &locations)?;
    let target = target.to_str().ok_or("album.relink.errors.unavailable")?;
    authorize_directory_scope(app_handle, target).map_err(|_| "album.relink.errors.unavailable")?;
    let (mut album, generation) = {
        let _scan = AlbumScanGuard::acquire(album_id).map_err(|_| "album.relink.errors.scan")?;
        let _library = crate::t_cmds::FILE_REFRESH_LIBRARY_LOCK
            .write()
            .map_err(|e| e.to_string())?;
        if crate::t_config::current_library_id()? != library_id {
            return Err("album.relink.errors.changed".into());
        }
        if index_marker_path(library_id, album_id)?.exists() {
            return Err("album.relink.errors.scan".into());
        }
        let _activity = crate::metadata::files::SidecarLease::write()?;
        let mut conn = crate::t_sqlite::open_conn()?;
        Album::apply_relink(&mut conn, album_id, expected_path, target, &locations)?;
        (
            Album::get_album_by_id(album_id)?,
            album_accessibility_generation(),
        )
    };
    refresh_album_accessibility_if_current(&mut album, generation);
    Ok(album)
}

pub fn restore_album_scopes(app_handle: &tauri::AppHandle) -> Result<(), String> {
    let albums = Album::get_all_albums()?;

    for album in albums {
        authorize_directory_scope(app_handle, &album.path)?;
    }

    Ok(())
}

fn normalize_external_app_name(name: &str) -> String {
    let known_suffixes = [
        ".appimage",
        ".desktop",
        ".bundle",
        ".app",
        ".exe",
        ".lnk",
        ".cmd",
        ".bat",
    ];

    let trimmed_name = name.trim();
    let lower_name = trimmed_name.to_lowercase();
    for suffix in known_suffixes {
        if lower_name.ends_with(suffix) {
            let trimmed = &trimmed_name[..trimmed_name.len() - suffix.len()];
            return trimmed.to_string();
        }
    }

    trimmed_name.to_string()
}

fn fallback_external_app_name(app_path: &str) -> String {
    let clean_path = app_path.trim().trim_end_matches(['/', '\\']);
    let fallback = Path::new(clean_path)
        .file_name()
        .or_else(|| Path::new(clean_path).file_stem())
        .and_then(|name| name.to_str())
        .unwrap_or(clean_path);

    normalize_external_app_name(fallback)
}

fn command_stdout(mut command: Command) -> Option<String> {
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() || stdout == "(null)" {
        None
    } else {
        Some(stdout)
    }
}

#[cfg(target_os = "macos")]
fn resolve_external_app_display_name(app_path: &str) -> Option<String> {
    command_stdout({
        let mut command = Command::new("mdls");
        command.args(["-name", "kMDItemDisplayName", "-raw", app_path]);
        command
    })
}

#[cfg(target_os = "windows")]
fn resolve_external_app_display_name(app_path: &str) -> Option<String> {
    let script = r#"
$path = $env:LAP_APP_PATH
if (-not $path) { exit 1 }

function Get-ResolvedTarget([string]$candidate) {
  if (-not $candidate) { return $null }
  if ($candidate.ToLower().EndsWith('.lnk')) {
    try {
      $shell = New-Object -ComObject WScript.Shell
      $shortcut = $shell.CreateShortcut($candidate)
      if ($shortcut.TargetPath) { return $shortcut.TargetPath }
    } catch {}
  }
  return $candidate
}

$candidate = Get-ResolvedTarget $path
if (-not $candidate) { exit 1 }

try {
  $item = Get-Item -LiteralPath $candidate -ErrorAction Stop
  $info = $item.VersionInfo
  if ($info) {
    if ($info.FileDescription) {
      [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
      Write-Output $info.FileDescription
      exit 0
    }
    if ($info.ProductName) {
      [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
      Write-Output $info.ProductName
      exit 0
    }
  }
} catch {}

exit 1
"#;

    command_stdout({
        let mut command = Command::new("powershell");
        command
            .args(["-NoProfile", "-Command", script])
            .env("LAP_APP_PATH", app_path)
            .creation_flags(CREATE_NO_WINDOW);
        command
    })
}

#[cfg(target_os = "linux")]
fn resolve_external_app_display_name(app_path: &str) -> Option<String> {
    let path = Path::new(app_path);
    let lower_path = app_path.to_lowercase();
    if lower_path.ends_with(".desktop") {
        let desktop_file = fs::read_to_string(path).ok()?;
        for line in desktop_file.lines() {
            if let Some(name) = line.strip_prefix("Name=") {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    None
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn resolve_external_app_display_name(_app_path: &str) -> Option<String> {
    None
}

pub fn get_external_app_display_name(app_path: &str) -> Result<String, String> {
    if app_path.trim().is_empty() {
        return Err("Missing app path".to_string());
    }

    Ok(resolve_external_app_display_name(app_path)
        .filter(|name| !name.trim().is_empty()).map_or_else(|| fallback_external_app_name(app_path), |name| normalize_external_app_name(&name)))
}

/// create a new folder at a given path
/// Returns the folder path if successful
pub fn create_new_folder(folder_path: &str) -> Option<String> {
    let path = Path::new(folder_path);

    if path.exists() {
        crate::t_log::lap_warn!("Folder already exists: {folder_path}");
        return None;
    }

    match fs::create_dir_all(path) {
        Ok(_) => {
            println!("Folder created successfully: {folder_path}");
            let folder_name = path.to_string_lossy().into_owned();
            Some(folder_name)
        }
        Err(e) => {
            crate::t_log::lap_warn!("Failed to create folder '{folder_path}': {e}");
            None
        }
    }
}

/// Renames a folder
/// Returns the new folder path if successful
pub fn rename_folder(folder_path: &str, new_folder_name: &str) -> Option<String> {
    let path = Path::new(folder_path);

    // Check if the folder exists
    if !path.exists() {
        crate::t_log::lap_warn!("Folder does not exist: {folder_path}");
        return None;
    }

    // Construct the new folder path
    let mut new_folder_path = PathBuf::from(path);
    new_folder_path.set_file_name(new_folder_name);

    // Check if the new folder name already exists
    if new_folder_path.exists() {
        crate::t_log::lap_warn!(
            "A file or folder with the name '{}' already exists at: {}",
            new_folder_name,
            new_folder_path.display()
        );
        return None;
    }

    // Attempt to rename the folder
    match fs::rename(path, &new_folder_path) {
        Ok(_) => {
            let new_path_str = new_folder_path.to_string_lossy().into_owned();
            println!("Folder renamed successfully: {new_path_str}");
            Some(new_path_str)
        }
        Err(e) => {
            crate::t_log::lap_warn!("Failed to rename folder '{folder_path}': {e}");
            None
        }
    }
}

/// Checks if a path exists, and if so, returns a new unique path
/// by appending a number like (1), (2), etc.
fn get_unique_path(path: PathBuf) -> PathBuf {
    if fs::symlink_metadata(&path).is_err() {
        return path;
    }

    let parent_dir = path.parent().unwrap_or_else(|| Path::new(""));
    let stem_os = path.file_stem().unwrap_or_default();
    let stem = stem_os.to_string_lossy();
    let ext_os = path.extension().unwrap_or_default();
    let ext = ext_os.to_string_lossy();

    let mut i = 1;
    loop {
        let new_name = if ext.is_empty() {
            format!("{stem}({i})")
        } else {
            format!("{stem}({i}).{ext}")
        };

        let new_path = parent_dir.join(&new_name);

        if fs::symlink_metadata(&new_path).is_err() {
            return new_path;
        }
        i += 1;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FileConflictPolicy {
    KeepBoth,
    Replace,
}

impl FileConflictPolicy {
    pub fn from_str(value: &str) -> Self {
        match value {
            "replace" => Self::Replace,
            _ => Self::KeepBoth,
        }
    }
}

fn transfer_temp_path(destination: &Path, label: &str) -> PathBuf {
    let parent = destination.parent().unwrap_or_else(|| Path::new(""));
    parent.join(format!(".lap-{}-{}", label, uuid::Uuid::new_v4()))
}

fn resolve_transfer_destination(
    source: &Path,
    dest_folder: &str,
    policy: FileConflictPolicy,
) -> Result<PathBuf, String> {
    let mut destination = PathBuf::from(dest_folder);
    destination.push(
        source
            .file_name()
            .ok_or_else(|| format!("Invalid source path: {}", source.display()))?,
    );
    Ok(
        if destination.exists() && policy == FileConflictPolicy::KeepBoth {
            get_unique_path(destination)
        } else {
            destination
        },
    )
}

pub fn resolve_file_transfer_destination(
    file_path: &str,
    dest_folder: &str,
    policy: FileConflictPolicy,
) -> Result<PathBuf, String> {
    resolve_transfer_destination(Path::new(file_path), dest_folder, policy)
}

pub(crate) fn paths_refer_to_same_item(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

#[derive(Debug)]
pub struct TransferResult {
    pub path: String,
    backup: Option<PathBuf>,
}

impl TransferResult {
    fn new(destination: &Path, backup: Option<PathBuf>) -> Self {
        Self {
            path: destination.to_string_lossy().into_owned(),
            backup,
        }
    }

    pub fn finalize(self) -> Result<String, String> {
        if let Some(backup) = self.backup {
            let result = if backup.is_dir() {
                fs::remove_dir_all(&backup)
            } else {
                fs::remove_file(&backup)
            };
            if let Err(error) = result {
                crate::t_log::lap_warn!(
                    "Transfer completed but backup cleanup failed for '{}': {}",
                    backup.display(),
                    error
                );
            }
        }
        Ok(self.path)
    }

    pub fn rollback_move(self, source: &Path) -> Result<(), String> {
        let destination = PathBuf::from(&self.path);
        if fs::rename(&destination, source).is_err() {
            if destination.is_dir() {
                copy_folder_to(&destination, source).map_err(|e| {
                    format!(
                        "Failed to restore source folder '{}' from '{}': {}",
                        source.display(),
                        destination.display(),
                        e
                    )
                })?;
                fs::remove_dir_all(&destination)
                    .map_err(|e| format!("Failed to clean rollback source folder: {e}"))?;
            } else {
                copy_file_to_path(&destination, source).map_err(|e| {
                    format!(
                        "Failed to restore source file '{}' from '{}': {}",
                        source.display(),
                        destination.display(),
                        e
                    )
                })?;
                fs::remove_file(&destination)
                    .map_err(|e| format!("Failed to clean rollback source file: {e}"))?;
            }
        }
        self.restore_backup(&destination)
    }

    pub fn rollback_copy(self) -> Result<(), String> {
        let destination = PathBuf::from(&self.path);
        if destination.is_dir() {
            fs::remove_dir_all(&destination)
        } else {
            fs::remove_file(&destination)
        }
        .map_err(|e| format!("Failed to remove copied destination: {e}"))?;
        self.restore_backup(&destination)
    }

    fn restore_backup(self, destination: &Path) -> Result<(), String> {
        if let Some(backup) = self.backup {
            fs::rename(&backup, destination).map_err(|e| {
                format!(
                    "Failed to restore previous destination '{}' from '{}': {}",
                    destination.display(),
                    backup.display(),
                    e
                )
            })?;
        }
        Ok(())
    }
}

fn replace_path_with_staged(
    staged: &Path,
    destination: &Path,
) -> Result<Option<PathBuf>, std::io::Error> {
    if !destination.exists() {
        fs::rename(staged, destination)?;
        return Ok(None);
    }

    let backup = transfer_temp_path(destination, "backup");
    fs::rename(destination, &backup)?;
    if let Err(error) = fs::rename(staged, destination) {
        let _ = fs::rename(&backup, destination);
        return Err(error);
    }
    Ok(Some(backup))
}

pub fn move_folder_with_policy(
    folder_path: &str,
    dest_folder: &str,
    policy: FileConflictPolicy,
) -> Result<TransferResult, String> {
    let path = Path::new(folder_path);
    let destination_parent = Path::new(dest_folder);

    // Ensure the source folder exists
    if !path.exists() {
        return Err(format!("Folder does not exist: {folder_path}"));
    }
    if destination_parent.starts_with(path) || path.parent() == Some(destination_parent) {
        return Err(format!("Invalid folder move destination: {dest_folder}"));
    }

    let destination = resolve_transfer_destination(path, dest_folder, policy)?;
    if paths_refer_to_same_item(path, &destination) {
        return Err("Source and destination are the same folder".to_string());
    }

    if policy != FileConflictPolicy::Replace || !destination.exists() {
        if fs::rename(path, &destination).is_ok() {
            println!("Folder moved to: {}", destination.display());
            return Ok(TransferResult::new(&destination, None));
        }
    }

    let staged = transfer_temp_path(&destination, "move");
    if let Err(copy_error) = copy_folder_to(path, &staged) {
        let _ = fs::remove_dir_all(&staged);
        return Err(format!("Failed to stage folder move: {copy_error}"));
    }

    let backup = replace_path_with_staged(&staged, &destination).map_err(|replace_error| {
        let _ = fs::remove_dir_all(&staged);
        format!("Failed to finalize folder move: {replace_error}")
    })?;

    if let Err(remove_error) = fs::remove_dir_all(path) {
        let rollback_error = TransferResult::new(&destination, backup)
            .rollback_move(path)
            .err();
        return Err(match rollback_error {
            Some(rollback_error) => format!(
                "Folder source cleanup failed: {remove_error}; rollback also failed: {rollback_error}"
            ),
            None => format!(
                "Folder source cleanup failed; move was rolled back: {remove_error}"
            ),
        });
    }

    println!("Folder moved to: {}", destination.display());
    Ok(TransferResult::new(&destination, backup))
}

fn copy_folder_to(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let source_path = entry.path();
        let destination_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_folder_to(&source_path, &destination_path)?;
        } else if file_type.is_file() {
            require_local_content(&source_path)?;
            fs::copy(&source_path, &destination_path)?;
        }
    }
    Ok(())
}

pub fn copy_folder_with_policy(
    folder_path: &str,
    dest_folder: &str,
    policy: FileConflictPolicy,
) -> Result<TransferResult, String> {
    let src = Path::new(folder_path);
    let destination_parent = Path::new(dest_folder);

    if !src.exists() || !src.is_dir() {
        return Err(format!(
            "Source folder does not exist or is not a directory: {folder_path}"
        ));
    }
    if destination_parent.starts_with(src) {
        return Err(format!("Invalid folder copy destination: {dest_folder}"));
    }

    let destination = resolve_transfer_destination(src, dest_folder, policy)?;
    if policy == FileConflictPolicy::Replace && paths_refer_to_same_item(src, &destination) {
        return Err("Cannot replace a folder with itself".to_string());
    }
    let staged = transfer_temp_path(&destination, "copy");
    if let Err(copy_error) = copy_folder_to(src, &staged) {
        let _ = fs::remove_dir_all(&staged);
        return Err(format!("Failed to copy folder: {copy_error}"));
    }

    let backup = replace_path_with_staged(&staged, &destination).map_err(|replace_error| {
        let _ = fs::remove_dir_all(&staged);
        format!("Failed to finalize folder copy: {replace_error}")
    })?;

    println!("Folder copied successfully to: {}", destination.display());
    Ok(TransferResult::new(&destination, backup))
}

fn copy_file_to_path(source: &Path, destination: &Path) -> Result<(), std::io::Error> {
    require_local_content(source)?;
    if let Err(error) = fs::copy(source, destination) {
        let _ = fs::remove_file(destination);
        return Err(error);
    }
    Ok(())
}

pub fn move_file_to_path_with_policy(
    file_path: &str,
    destination: &Path,
    policy: FileConflictPolicy,
) -> Result<TransferResult, String> {
    let source = Path::new(file_path);
    if paths_refer_to_same_item(source, destination) {
        return Err("Source and destination are the same file".to_string());
    }
    if policy != FileConflictPolicy::Replace && destination.exists() {
        return Err(format!(
            "Destination file already exists: {}",
            destination.display()
        ));
    }

    if policy != FileConflictPolicy::Replace || !destination.exists() {
        if crate::t_batch_rename::rename_exclusive(source, destination).is_ok() {
            println!("File moved successfully: {}", destination.display());
            return Ok(TransferResult::new(destination, None));
        }
    }

    let staged = transfer_temp_path(destination, "move");
    if let Err(copy_error) = copy_file_to_path(source, &staged) {
        return Err(format!("Failed to stage file move: {copy_error}"));
    }
    let backup = replace_path_with_staged(&staged, destination).map_err(|replace_error| {
        let _ = fs::remove_file(&staged);
        format!("Failed to finalize file move: {replace_error}")
    })?;
    if let Err(remove_error) = fs::remove_file(source) {
        let rollback_error = TransferResult::new(destination, backup)
            .rollback_move(source)
            .err();
        return Err(match rollback_error {
            Some(rollback_error) => format!(
                "File source cleanup failed: {remove_error}; rollback also failed: {rollback_error}"
            ),
            None => format!(
                "File source cleanup failed; move was rolled back: {remove_error}"
            ),
        });
    }

    println!("File moved successfully: {}", destination.display());
    Ok(TransferResult::new(destination, backup))
}

pub fn copy_file_to_path_with_policy(
    file_path: &str,
    destination: &Path,
    policy: FileConflictPolicy,
) -> Result<TransferResult, String> {
    let source = Path::new(file_path);
    if policy == FileConflictPolicy::Replace && paths_refer_to_same_item(source, destination) {
        return Err("Cannot replace a file with itself".to_string());
    }
    if policy != FileConflictPolicy::Replace && destination.exists() {
        return Err(format!(
            "Destination file already exists: {}",
            destination.display()
        ));
    }
    let staged = transfer_temp_path(destination, "copy");
    if let Err(copy_error) = copy_file_to_path(source, &staged) {
        return Err(format!("Failed to copy file: {copy_error}"));
    }
    let backup = replace_path_with_staged(&staged, destination).map_err(|replace_error| {
        let _ = fs::remove_file(&staged);
        format!("Failed to finalize file copy: {replace_error}")
    })?;

    println!("File copied successfully: {}", destination.display());
    Ok(TransferResult::new(destination, backup))
}

/// Import a file into a destination folder preserving the original file name.
/// If the target already exists, append a numeric suffix like `(1)`.
pub fn import_file(source_path: &str, dest_folder: &str) -> Option<String> {
    let source = Path::new(source_path);
    let mut destination = PathBuf::from(dest_folder);
    destination.push(source.file_name()?);
    loop {
        let candidate = get_unique_path(destination.clone());
        match copy_import_file_to(source, &candidate) {
            Ok(()) => return candidate.to_str().map(str::to_owned),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                crate::t_log::lap_warn!("Failed to import file: {error}");
                return None;
            }
        }
    }
}

pub(crate) fn copy_import_file_to(source: &Path, destination: &Path) -> std::io::Result<()> {
    let mut input = open_local_content(source)?;
    let permissions = input.metadata()?.permissions();
    // Reserve the destination atomically so concurrent imports cannot overwrite it.
    let mut output = fs::OpenOptions::new().write(true).create_new(true).open(destination)?;
    let result = std::io::copy(&mut input, &mut output)
        .and_then(|_| output.set_permissions(permissions));
    if result.is_err() {
        drop(output);
        let _ = fs::remove_file(destination);
    }
    result
}

// Compare in fixed-size chunks; unreadable files must never be treated as duplicates.
fn import_files_equal(left: &Path, right: &Path, cancelled: &impl Fn() -> bool) -> std::io::Result<bool> {
    require_local_content(left)?;
    require_local_content(right)?;
    let mut left = fs::File::open(left)?;
    let mut right = fs::File::open(right)?;
    let size = left.metadata()?.len();
    if size != right.metadata()?.len() { return Ok(false); }
    let mut remaining = size;
    let mut a = [0u8; 65536];
    let mut b = [0u8; 65536];
    while remaining > 0 {
        if cancelled() { return Ok(false); }
        let len = usize::try_from(remaining).unwrap_or(usize::MAX).min(a.len());
        left.read_exact(&mut a[..len])?;
        right.read_exact(&mut b[..len])?;
        if a[..len] != b[..len] { return Ok(false); }
        remaining -= len as u64;
    }
    Ok(true)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOrganizeProgress {
    pub phase: String,
    pub processed: usize,
    pub total: usize,
    pub total_size: u64,
    pub imported: usize,
    pub skipped: usize,
    pub failed: usize,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOrganizeResult {
    pub completed_paths: Vec<String>,
    pub total: usize,
    pub imported: usize,
    pub skipped: usize,
    pub failed: usize,
    pub cancelled: bool,
}

fn import_structure_folder(source: &Path, root_name: &std::ffi::OsStr, file: &Path) -> Result<PathBuf, String> {
    let parent = file.parent().and_then(|parent| parent.strip_prefix(source).ok())
        .ok_or_else(|| "Import file is outside the source folder".to_string())?;
    Ok(Path::new(root_name).join(parent))
}

/// Copy supported media into an album, organized by date or by source folder structure.
fn same_import_extension(left: &Path, right: &Path) -> bool {
    match (left.extension().and_then(|ext| ext.to_str()), right.extension().and_then(|ext| ext.to_str())) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    }
}

fn import_media_with_sidecars_equal(
    source: &Path,
    destination: &Path,
    aae_cache: &mut apple_sidecar::ImportAaeCache,
    xmp_cache: &mut crate::metadata::files::Cache,
    is_cancelled: &impl Fn() -> bool,
) -> Result<bool, String> {
    let equal = |left: &Path, right: &Path| import_files_equal(left, right, is_cancelled).unwrap_or(false);
    if !equal(source, destination) { return Ok(false); }
    let left = aae_cache.paths(source);
    let right = aae_cache.paths(destination);
    if left.len() != right.len() || !left.iter().zip(&right).all(|(a, b)| equal(a, b)) {
        return Ok(false);
    }
    let left = xmp_cache.import_sidecars(source)?;
    let right = xmp_cache.import_sidecars(destination)?;
    Ok(left.len() == right.len() && left.iter().zip(&right).all(|(a, b)| equal(a, b)))
}

pub fn import_and_organize<F, C>(
    album_id: i64,
    source_path: &str,
    destination_path: &str,
    layout: &str,
    completed_paths: HashSet<String>,
    group_raw_jpeg_pairs: bool,
    mut report_progress: F,
    is_cancelled: C,
) -> Result<ImportOrganizeResult, String>
where
    F: FnMut(ImportOrganizeProgress),
    C: Fn() -> bool,
{
    let started = Instant::now();
    let mut aae_cache = apple_sidecar::ImportAaeCache::default();
    let mut xmp_cache = crate::metadata::files::Cache::default();
    let album = Album::get_album_by_id(album_id)?;
    let source = fs::canonicalize(source_path)
        .map_err(|e| format!("Cannot access source folder: {e}"))?;
    if !source.is_dir() {
        return Err("The import source must be a folder".to_string());
    }
    let structure_root = if layout == "structure" {
        Some(Path::new(source_path).file_name().or_else(|| source.file_name())
            .ok_or_else(|| "The import source must have a folder name".to_string())?)
    } else {
        None
    };
    let album_root = fs::canonicalize(&album.path)
        .map_err(|e| format!("Cannot access album folder: {e}"))?;
    let destination_folder = fs::canonicalize(destination_path)
        .map_err(|e| format!("Cannot access destination folder: {e}"))?;
    if !destination_folder.starts_with(&album_root) {
        return Err("The destination folder must be inside the album".to_string());
    }
    if source == destination_folder
        || destination_folder.starts_with(&source)
        || source.starts_with(&destination_folder)
    {
        return Err(
            "The import source and destination folders cannot contain one another".to_string(),
        );
    }
    let destination_components = destination_folder
        .strip_prefix(&album_root)
        .map_err(|_| "The destination folder must be inside the album".to_string())?
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>();

    report_progress(ImportOrganizeProgress {
        phase: "preparing".to_string(), processed: 0, total: 0, total_size: 0,
        imported: 0, skipped: 0, failed: 0, cancelled: false,
    });
    // Resume only files successfully imported by this dialog, including renamed collisions.
    let mut completed_paths = completed_paths;
    let mut last_progress = Instant::now();
    let mut source_files = Vec::new();
    let mut files = Vec::new();
    let mut failed = 0;
    let mut total_size: u64 = 0;
    for entry in WalkDir::new(&source)
        .into_iter()
        .filter_entry(is_visible_or_root)
    {
        if last_progress.elapsed() >= Duration::from_millis(100) {
            report_progress(ImportOrganizeProgress {
                phase: "preparing".to_string(), processed: source_files.len() + failed,
                total: source_files.len() + failed, total_size, imported: 0, skipped: 0, failed, cancelled: false,
            });
            last_progress = Instant::now();
        }
        if is_cancelled() {
            report_progress(ImportOrganizeProgress {
                phase: "preparing".to_string(), processed: source_files.len() + failed, total: source_files.len() + failed, total_size,
                imported: 0, skipped: 0, failed, cancelled: true,
            });
            return Ok(ImportOrganizeResult { completed_paths: completed_paths.into_iter().collect(), total: source_files.len() + failed, imported: 0, skipped: 0, failed, cancelled: true });
        }
        let Ok(entry) = entry else { continue; };
        if !entry.file_type().is_file() { continue; }
        let path = entry.into_path();
        if get_file_type(&path.to_string_lossy()).is_some() {
            total_size += path.metadata().map_or(0, |metadata| metadata.len());
            source_files.push(path);
        }
    }
    let source_paths = source_files.iter().map(PathBuf::as_path).collect::<Vec<_>>();
    let groups = crate::t_cmds::group_media_paths(&source_paths, group_raw_jpeg_pairs, true);
    total_size = 0;
    for (path, companion) in groups {
        if is_cancelled() {
            return Ok(ImportOrganizeResult {
                completed_paths: completed_paths.into_iter().collect(),
                total: source_files.len(), imported: 0, skipped: 0, failed, cancelled: true,
            });
        }
        let path_string = path.to_string_lossy();
        if std::iter::once(path).chain(companion)
            .all(|component| completed_paths.contains(component.to_string_lossy().as_ref()))
        {
            continue;
        }
        if !content_readable(&path_string)
            || companion.is_some_and(|component| !content_readable(&component.to_string_lossy()))
        {
            crate::t_log::lap_warn!("Skipping online-only import source: {path_string}");
            failed += 1;
            continue;
        }
        total_size += std::iter::once(path).chain(companion)
            .map(|component| component.metadata().map_or(0, |metadata| metadata.len()))
            .sum::<u64>();
        let file_type = get_file_type(&path_string).expect("supported import file");
        let raw_info = if companion.is_none() && file_type == 3 && structure_root.is_none() {
            crate::t_libraw::get_raw_info(&path_string).ok()
        } else { None };
        let relative_folder = match (|| -> Result<PathBuf, String> {
            if let Some(root_name) = structure_root {
                return import_structure_folder(&source, root_name, path);
            }
            let sidecar_timestamp = if crate::metadata::xmp::is_xmp_import_enabled() {
                let sidecars = xmp_cache.import_sidecars(path).unwrap_or_default();
                sidecars.first()
                    .filter(|sidecar| content_readable(&sidecar.to_string_lossy()))
                    .and_then(|sidecar| crate::metadata::xmp::read_sidecar_capture_timestamp(sidecar))
            } else {
                None
            };
            let timestamp = match sidecar_timestamp {
                Some(timestamp) => timestamp,
                None => AFile::capture_timestamp_with_raw_info(&path_string, file_type, raw_info.as_ref())?,
            };
            let date = Local.timestamp_opt(timestamp, 0).single()
                .ok_or_else(|| format!("Invalid capture date: {path_string}"))?;
            Ok(PathBuf::from(match layout {
                "day" => date.format("%Y/%Y-%m-%d").to_string(),
                "month" => date.format("%Y/%Y-%m").to_string(),
                "year" => date.format("%Y").to_string(),
                _ => return Err("Invalid import folder layout".to_string()),
            }))
        })() {
            Ok(relative_folder) => relative_folder,
            Err(_) => {
                failed += 1;
                continue;
            }
        };
        files.push((path, companion, file_type, relative_folder, raw_info));
    }
    crate::t_log::lap_warn!("Import preparation: {:?}, files: {}", started.elapsed(), files.len() + failed);
    let import_started = Instant::now();
    let mut compare_time = Duration::ZERO;
    let mut copy_time = Duration::ZERO;
    let mut database_time = Duration::ZERO;
    let total = files.len() + failed;
    let mut processed = failed;
    let mut imported = 0;
    let mut skipped = 0;
    let mut folder_ids: HashMap<PathBuf, i64> = HashMap::new();
    let mut candidates: HashMap<PathBuf, HashMap<u64, Vec<PathBuf>>> = HashMap::new();
    report_progress(ImportOrganizeProgress {
        phase: "importing".to_string(), processed,
        total, total_size, imported, skipped, failed, cancelled: false,
    });

    let mut occupied_stems = HashMap::new();
    let mut pending_pairs = HashMap::<i64, Vec<_>>::new();
    let mut imported_singles = HashMap::<i64, Vec<AFile>>::new();
    let mut cancelled = false;
    for (path, companion, file_type, relative_folder, raw_info) in files {
        if is_cancelled() {
            cancelled = true;
            break;
        }

        let path_string = path.to_string_lossy().to_string();
        let target_folder = destination_folder.join(&relative_folder);
        let result = (|| -> Result<bool, String> {
            // Cache file sizes once per target directory. Include successful copies below.
            if !candidates.contains_key(&target_folder) {
                // Source names can collide with links in the destination tree.
                if structure_root.is_some() {
                    let mut folder = destination_folder.clone();
                    for component in relative_folder.components() {
                        folder.push(component);
                        match fs::symlink_metadata(&folder) {
                            Ok(metadata) if metadata.file_type().is_symlink() => {
                                return Err(format!("Import destination contains a symbolic link: {}", folder.display()));
                            }
                            Ok(_) => {}
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                            Err(error) => return Err(error.to_string()),
                        }
                    }
                }
                let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
                if target_folder.exists() {
                    for entry in fs::read_dir(&target_folder).map_err(|e| e.to_string())? {
                        let entry = entry.map_err(|e| e.to_string())?;
                        let metadata = entry.metadata().map_err(|e| e.to_string())?;
                        if metadata.is_file() && get_file_type(&entry.path().to_string_lossy()).is_some() {
                            by_size.entry(metadata.len()).or_default().push(entry.path());
                        }
                    }
                }
                candidates.insert(target_folder.clone(), by_size);
            }
            let size = path.metadata().map_err(|e| e.to_string())?.len();
            let folder_id = if let Some(&id) = folder_ids.get(&target_folder) {
                id
            } else {
                fs::create_dir_all(&target_folder).map_err(|e| format!("Cannot create destination folder: {e}"))?;

                let mut folder = AFolder::add_to_db(album_id, &album_root.to_string_lossy())?;
                for component in destination_components.iter().map(std::ffi::OsStr::new)
                    .chain(relative_folder.components().map(std::path::Component::as_os_str))
                {
                    let parent = Path::new(&folder.path).join(component);
                    folder = AFolder::add_to_db(album_id, &parent.to_string_lossy())?;
                }
                let id = folder.id.ok_or_else(|| "Imported folder is missing its database id".to_string())?;
                folder_ids.insert(target_folder.clone(), id);
                id
            };
            if let Some(companion) = companion {
                let companion_size = companion.metadata().map_err(|error| error.to_string())?.len();
                let by_size = &candidates[&target_folder];
                for candidate in by_size.get(&size).into_iter().flatten() {
                    if is_cancelled() { return Err("Import cancelled".into()); }
                    if !import_media_with_sidecars_equal(path, candidate, &mut aae_cache, &mut xmp_cache, &is_cancelled)? {
                        continue;
                    }
                    for other in by_size.get(&companion_size).into_iter().flatten() {
                        let same_pair_name = if companion.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mov")) {
                            apple_sidecar::live_photo_video_stem_rank(candidate, other).is_some()
                        } else {
                            candidate.file_stem() == other.file_stem()
                        };
                        if candidate == other || !same_pair_name
                            || !same_import_extension(path, candidate) || !same_import_extension(companion, other)
                        {
                            continue;
                        }
                        if import_media_with_sidecars_equal(companion, other, &mut aae_cache, &mut xmp_cache, &is_cancelled)? {
                            let mut indexed = Vec::new();
                            for component in [candidate, other] {
                                let destination = component.to_string_lossy();
                                let file_type = get_file_type(&destination).ok_or("Unsupported import candidate")?;
                                let (file, _) = AFile::add_to_db(folder_id, &destination, file_type, chrono::Utc::now().timestamp_millis())?;
                                indexed.push(file);
                            }
                            crate::t_cmds::reconcile_imported_media_pairs(folder_id, &indexed, group_raw_jpeg_pairs)?;
                            return Ok(true);
                        }
                    }
                }
                if is_cancelled() { return Err("Import cancelled".into()); }
                if !occupied_stems.contains_key(&target_folder) {
                    occupied_stems.insert(target_folder.clone(), crate::t_cmds::media_destination_stems(&target_folder)?);
                }
                let pair = crate::t_cmds::import_media_pair(
                    path, companion, folder_id, &target_folder.to_string_lossy(),
                    occupied_stems.get_mut(&target_folder).unwrap(),
                )?;
                let mut aae_paths = Vec::new();
                let result = (|| {
                    let mut seen_sidecars = HashSet::new();
                    for (source, destination) in [path, companion].into_iter().zip(&pair.paths) {
                        let sidecars = aae_cache.paths(source).into_iter()
                            .filter(|sidecar| seen_sidecars.insert(sidecar.clone())).collect();
                        aae_paths.extend(apple_sidecar::copy_apple_aae_paths_for_import(
                            &source.to_string_lossy(), &destination.to_string_lossy(), sidecars,
                        )?);
                    }
                    Ok::<_, String>(())
                })();
                if let Err(error) = result {
                    pair.rollback();
                    for sidecar in aae_paths { let _ = fs::remove_file(sidecar); }
                    return Err(error);
                }
                aae_cache.record(&aae_paths);
                for (bytes, destination) in [size, companion_size].into_iter().zip(&pair.paths) {
                    candidates.get_mut(&target_folder).unwrap().entry(bytes).or_default().push(destination.clone());
                }
                pending_pairs.entry(folder_id).or_default().push((path, companion, pair, aae_paths));
                return Ok(false);
            }
            if let Some(matches) = candidates[&target_folder].get(&size) {
                for candidate in matches {
                    if is_cancelled() { return Err("Import cancelled".to_string()); }
                    let compare_started = Instant::now();
                    let duplicate = import_media_with_sidecars_equal(path, candidate, &mut aae_cache, &mut xmp_cache, &is_cancelled)?;
                    compare_time += compare_started.elapsed();
                    if duplicate {
                        let database_started = Instant::now();
                        let destination = candidate.to_string_lossy().to_string();
                        if AFile::fetch(folder_id, &destination)?.is_none() {
                            let candidate_type = get_file_type(&destination)
                                .ok_or_else(|| format!("Unsupported import candidate: {destination}"))?;
                            AFile::add_to_db(folder_id, &destination, candidate_type, chrono::Utc::now().timestamp_millis())?;
                        }
                        database_time += database_started.elapsed();
                        return Ok(true);
                    }
                }
            }
            if is_cancelled() { return Err("Import cancelled".to_string()); }
            let copy_started = Instant::now();
            xmp_cache.ensure_directory(&target_folder)?;
            let destination = import_file(&path_string, &target_folder.to_string_lossy())
                .ok_or_else(|| format!("Failed to copy file: {path_string}"))?;
            // The media copy changed the directory; acknowledge this known entry
            // before checking for outside changes in the cached sidecar index.
            xmp_cache.record(Path::new(&destination), &[]);
            let xmp = match crate::metadata::files::Guard::with_cache(
                [(path, Path::new(&destination))], crate::metadata::files::Operation::Copy, &mut xmp_cache,
            ) {
                Ok(guard) => guard,
                Err(error) => { let _ = fs::remove_file(&destination); return Err(error); }
            };
            let copied_sidecars = match apple_sidecar::copy_apple_aae_paths_for_import(
                &path_string,
                &destination,
                aae_cache.paths(path),
            ) {
                Ok(sidecars) => sidecars,
                Err(error) => {
                    let _ = fs::remove_file(&destination);
                    return Err(error);
                }
            };
            copy_time += copy_started.elapsed();
            let database_started = Instant::now();
            let (file, _) = match AFile::add_to_db_with_raw_info(
                folder_id, &destination, file_type, chrono::Utc::now().timestamp_millis(), raw_info,
            ) {
                Ok(file) => file,
                Err(error) => {
                    let _ = fs::remove_file(&destination);
                    for sidecar in copied_sidecars {
                        let _ = fs::remove_file(sidecar);
                    }
                    return Err(error);
                }
            };
            imported_singles.entry(folder_id).or_default().push(file);
            database_time += database_started.elapsed();
            xmp_cache.record(Path::new(&destination), &xmp.paths());
            xmp.commit();
            aae_cache.record(&copied_sidecars);
            candidates.get_mut(&target_folder).unwrap().entry(size).or_default()
                .push(PathBuf::from(&destination));
            if let Some(stems) = occupied_stems.get_mut(&target_folder)
                && let Some(stem) = Path::new(&destination).file_stem()
            {
                stems.insert(stem.to_string_lossy().to_ascii_lowercase());
            }
            Ok(false)
        })();
        if result.is_err() && is_cancelled() {
            cancelled = true;
            break;
        }
        match result {
            Ok(duplicate) => {
                if duplicate { skipped += 1; } else { imported += 1; }
                completed_paths.insert(path_string);
                if let Some(companion) = companion {
                    completed_paths.insert(companion.to_string_lossy().into_owned());
                }
            }
            Err(error) => {
                crate::t_log::lap_warn!("Failed to import '{path_string}': {error}");
                failed += 1;
            }
        };
        processed += 1;
        report_progress(ImportOrganizeProgress {
            phase: "importing".to_string(), processed, total, total_size, imported, skipped, failed, cancelled: false,
        });
    }

    let folders = pending_pairs.keys().chain(imported_singles.keys()).copied().collect::<HashSet<_>>();
    for folder_id in folders {
        let pairs = pending_pairs.remove(&folder_id).unwrap_or_default();
        let singles = imported_singles.remove(&folder_id).unwrap_or_default();
        let result = crate::t_cmds::reconcile_imported_media_pairs(
            folder_id,
            singles.iter().chain(pairs.iter().flat_map(|(_, _, pair, _)| pair.files.iter())),
            group_raw_jpeg_pairs,
        );
        for (primary, companion, pair, sidecars) in pairs {
            if let Err(error) = &result {
                crate::t_log::lap_warn!("Failed to pair imported media '{}': {error}", primary.display());
                pair.rollback();
                for sidecar in sidecars { let _ = fs::remove_file(sidecar); }
                completed_paths.remove(primary.to_string_lossy().as_ref());
                completed_paths.remove(companion.to_string_lossy().as_ref());
                imported -= 1;
                failed += 1;
            } else {
                pair.commit();
            }
        }
    }
    report_progress(ImportOrganizeProgress {
        phase: "importing".to_string(), processed, total, total_size, imported, skipped, failed, cancelled,
    });

    crate::t_log::lap_warn!("Import successful steps: comparison {compare_time:?}, copy/sidecars {copy_time:?}, file database {database_time:?}");
    crate::t_log::lap_warn!("Import processing: {:?}, imported: {}, skipped: {}, failed: {}", import_started.elapsed(), imported, skipped, failed);
    Ok(ImportOrganizeResult { completed_paths: completed_paths.into_iter().collect(), total, imported, skipped, failed, cancelled })
}

/// Map an image MIME type to the canonical file extension.
/// Returns `None` for unsupported formats so callers can reject them
/// before writing a file.
pub fn image_mime_to_ext(content_type: &str) -> Option<&'static str> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim();
    match mime {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/avif" => Some("avif"),
        "image/bmp" => Some("bmp"),
        _ => None,
    }
}

/// Validate that `bytes` starts with the expected magic bytes for `ext`.
fn validate_image_bytes(ext: &str, bytes: &[u8]) -> bool {
    match ext {
        "jpg" => bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF,
        "png" => bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n",
        "gif" => bytes.len() >= 4 && (&bytes[..3] == b"GIF"),
        "webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        "bmp" => bytes.len() >= 2 && &bytes[..2] == b"BM",
        "avif" => {
            // ISOBMFF: 4 bytes size, then 'ftyp' box with 'avif' or 'avis' brand
            bytes.len() >= 12
                && &bytes[4..8] == b"ftyp"
                && (&bytes[8..12] == b"avif" || &bytes[8..12] == b"avis")
        }
        _ => false,
    }
}

/// Save bytes to a folder preserving the original file name.
/// If the target already exists, append a numeric suffix like `(1)`.
fn write_unique_bytes(base_dest: PathBuf, bytes: &[u8]) -> Option<String> {
    for _ in 0..1024 {
        let destination = get_unique_path(base_dest.clone());
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
        {
            Ok(mut file) => {
                if let Err(e) = std::io::Write::write_all(&mut file, bytes) {
                    crate::t_log::lap_warn!("Failed to write file: {}", e);
                    let _ = fs::remove_file(&destination);
                    return None;
                }
                return destination.to_str().map(|s| s.to_string());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                crate::t_log::lap_warn!("Failed to create file: {}", e);
                return None;
            }
        }
    }
    None
}

pub fn save_bytes_with_name(bytes: &[u8], name: &str, dest_folder: &str) -> Option<String> {
    let filename = Path::new(name)
        .file_name()
        .and_then(|item| item.to_str())
        .filter(|item| !item.trim().is_empty())?;
    let mut destination = PathBuf::from(dest_folder);
    destination.push(filename);
    let saved = write_unique_bytes(destination, bytes)?;
    println!("File saved with name: {saved}");
    Some(saved)
}

/// Save downloaded bytes to a folder preserving the original file name when possible.
/// MIME and magic-byte validation are performed before writing.
pub fn save_downloaded_bytes_with_name(
    bytes: &[u8],
    content_type: &str,
    name: &str,
    dest_folder: &str,
) -> Option<String> {
    let ext = image_mime_to_ext(content_type)?;
    if !validate_image_bytes(ext, bytes) {
        crate::t_log::lap_warn!("Downloaded bytes do not match expected format for .{ext}");
        return None;
    }

    let filename = Path::new(name)
        .file_name()
        .and_then(|item| item.to_str())
        .filter(|item| !item.trim().is_empty())?;
    let filename_path = Path::new(filename);
    let filename = match filename_path.extension().and_then(|item| item.to_str()) {
        Some(file_ext) if !file_ext.trim().is_empty() && get_file_type(filename).is_some() => {
            filename.to_string()
        }
        Some(_) => {
            let stem = filename_path
                .file_stem()
                .and_then(|item| item.to_str())
                .filter(|item| !item.trim().is_empty())
                .unwrap_or("image");
            format!("{stem}.{ext}")
        }
        _ => format!("{filename}.{ext}"),
    };

    let mut destination = PathBuf::from(dest_folder);
    destination.push(filename);
    let saved = write_unique_bytes(destination, bytes)?;
    println!("File saved from URL: {saved}");
    Some(saved)
}

/// Save downloaded bytes to a folder with auto-generated name.
/// Content type is used to determine the file extension.
/// Byte-level magic-number validation is performed before writing.
pub fn save_bytes_to_folder(bytes: &[u8], content_type: &str, dest_folder: &str) -> Option<String> {
    let ext = image_mime_to_ext(content_type)?;
    if !validate_image_bytes(ext, bytes) {
        crate::t_log::lap_warn!("Downloaded bytes do not match expected format for .{ext}");
        return None;
    }

    let now = chrono::Local::now();
    let name = format!("IMG_{}.{}", now.format("%Y%m%d_%H%M%S"), ext);
    let mut destination = PathBuf::from(dest_folder);
    destination.push(&name);
    let saved = write_unique_bytes(destination, bytes)?;
    println!("File saved from URL: {saved}");
    Some(saved)
}

pub(crate) fn is_case_only_rename(old: &Path, new: &Path) -> bool {
    if old.parent() != new.parent() || old.file_name() == new.file_name() {
        return false;
    }
    let (Some(old_name), Some(new_name)) = (
        old.file_name().and_then(|n| n.to_str()),
        new.file_name().and_then(|n| n.to_str()),
    ) else {
        return false;
    };
    if old_name.to_lowercase() != new_name.to_lowercase() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::symlink_metadata(old), fs::symlink_metadata(new)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        paths_refer_to_same_item(old, new)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// Rename a file within the same directory, allowing case-only renames on case-insensitive filesystems.
pub fn rename_file(file_path: &str, new_file_name: &str) -> Option<String> {
    let path = Path::new(file_path);

    // Check if the file exists
    if !path.exists() {
        crate::t_log::lap_warn!("File does not exist: {file_path}");
        return None;
    }

    // Construct the new file path
    let mut new_file_path = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    new_file_path.push(new_file_name);

    let case_only = is_case_only_rename(path, &new_file_path);
    // Check if the new file name already exists (unless this is a case-only rename of the same file)
    if !case_only && new_file_path.exists() {
        crate::t_log::lap_warn!(
            "Target file already exists: {}",
            new_file_path.to_string_lossy()
        );
        return None;
    }

    // Attempt to rename the file
    let result = if case_only {
        fs::rename(path, &new_file_path).map_err(|e| e.to_string())
    } else {
        crate::t_batch_rename::rename_exclusive(path, &new_file_path)
    };
    match result {
        Ok(_) => {
            let new_path_str = new_file_path.to_string_lossy().into_owned();
            println!("File renamed successfully: {new_path_str}");
            Some(new_path_str)
        }
        Err(e) => {
            crate::t_log::lap_warn!("Failed to rename file '{file_path}': {e}");
            None
        }
    }
}

/// reveal a file or folder in the file explorer (or finder)
pub fn reveal_path(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("Missing path".to_string());
    }

    let is_dir = Path::new(path).is_dir();

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if !is_dir {
            cmd.arg("-R");
        }
        cmd.arg(path).spawn().map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("explorer");
        if is_dir {
            cmd.arg(path);
        } else {
            cmd.arg("/select,").arg(path);
        }
        cmd.spawn().map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "linux")]
    {
        if is_dir {
            opener::open(path).map_err(|e| e.to_string())?;
        } else {
            // Includes FileManager1, portal, and parent-directory fallbacks.
            opener::reveal(path).map_err(|e| e.to_string())?;
        }
    }

    Ok(())
}

/// Get all files in a folder(not include sub-folders)
/// Returns (files, new_count, updated_count)
pub fn get_folder_files(
    file_type: i64,
    sort_type: i64,
    sort_order: i64,
    folder_id: i64,
    folder_path: &str,
    from_db_only: bool,
) -> (Vec<AFile>, u32, u32) {
    fn matches_file_type_filter(filter: i64, file_type: i64) -> bool {
        if filter <= 0 {
            return true;
        }

        let bit = match file_type {
            1 => 1,
            2 => 2,
            3 => 4,
            _ => 0,
        };

        bit > 0 && (filter & bit) == bit
    }

    fn hide_live_photo_companion_videos(files: Vec<AFile>) -> Vec<AFile> {
        let companion_ids: HashSet<i64> = files
            .iter()
            .filter_map(|file| file.live_photo_video_id)
            .collect();

        if companion_ids.is_empty() {
            return files;
        }

        files
            .into_iter()
            .filter(|file| {
                file.id
                    .is_none_or(|id| !companion_ids.contains(&id))
            })
            .collect()
    }

    let mut new_count = 0;
    let mut updated_count = 0;
    let folder = match AFolder::fetch(folder_path) {
        Ok(Some(folder)) if !album_removal_pending(folder.album_id) => folder,
        _ => return (Vec::new(), new_count, updated_count),
    };
    let album = match Album::get_album_by_id(folder.album_id) {
        Ok(album) if !album.excludes_path(Path::new(folder_path)) => album,
        _ => return (Vec::new(), 0, 0),
    };
    let album_sync_lock = album_sync_lock(folder.album_id);
    let _album_sync_guard = match album_sync_lock.lock() {
        Ok(guard) => guard,
        Err(_) => return (Vec::new(), new_count, updated_count),
    };
    let resolved_folder_id = match AFolder::fetch(folder_path) {
        Ok(Some(folder)) if !album_removal_pending(folder.album_id) => {
            let database_folder_id = folder.id.unwrap_or(folder_id);
            if database_folder_id != folder_id {
                crate::t_log::lap_warn!(
                    "get_folder_files: using folder id {database_folder_id} from DB for path {folder_path} instead of stale id {folder_id}"
                );
            }
            database_folder_id
        }
        _ => return (Vec::new(), new_count, updated_count),
    };

    let from_db_only = from_db_only
        || album_scan_active(folder.album_id)
        || Album::relink_is_protected(folder.album_id).unwrap_or(true);
    let mut files: Vec<AFile> = if from_db_only {
        match AFile::get_files_by_folder_id(resolved_folder_id) {
            Ok(files) => files,
            Err(e) => {
                crate::t_log::lap_warn!("Failed to get files from DB: {e}");
                Vec::new()
            }
        }
    } else {
        let mut file_list = Vec::new();
        for entry in WalkDir::new(folder_path)
            .min_depth(1)
            .max_depth(1)
            .into_iter()
            .filter_entry(is_visible_or_root)
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_file())
        {
            let path = entry.path();
            let file_path_str = match path.to_str() {
                Some(p) => p,
                None => continue,
            };

            if let Some(ftype) = get_file_type(file_path_str) {
                if !album.allows_file_type(ftype) { continue; }
                match skip_excluded_image(&album, file_path_str, ftype) {
                    Ok(Some(changed)) => {
                        updated_count += changed;
                        continue;
                    }
                    Ok(None) => {},
                    Err(error) => {
                        crate::t_log::lap_warn!("Failed to retain excluded image: {error}");
                        continue;
                    }
                }
                let now = Utc::now().timestamp_millis();
                match AFile::add_to_db(resolved_folder_id, file_path_str, ftype, now) {
                    Ok((file, status)) => {
                        if status == 1 {
                            new_count += 1;
                        } else if status == 2 {
                            updated_count += 1;
                        }
                        if matches_file_type_filter(file_type, ftype) {
                            file_list.push(file);
                        }
                    }
                    Err(e) => {
                        crate::t_log::lap_warn!("Failed to add file to DB: {file_path_str} ({e})");
                    }
                }
            }
        }
        file_list
    };

    files.retain(|file| album.allows_file_type(file.file_type.unwrap_or_default()));
    files.retain(|file| {
        if file.file_type == Some(2) { return true; }
        let threshold = u32::try_from(album.small_image_filter).unwrap_or(u32::MAX);
        let width = file.width.unwrap_or(0);
        let height = file.height.unwrap_or(0);
        width == 0 || height == 0 || width >= threshold || height >= threshold
    });
    files = hide_live_photo_companion_videos(files);
    files.retain(|file| matches_file_type_filter(file_type, file.file_type.unwrap_or_default()));

    files.sort_by(|a, b| {
        let ordering = match sort_type {
            0 => a.taken_date.cmp(&b.taken_date),   // Taken Date
            1 => a.created_at.cmp(&b.created_at),   // Created Date
            2 => a.modified_at.cmp(&b.modified_at), // Modified Date
            3 => natural_sort_key(&a.name.to_lowercase()) // name
                .cmp(&natural_sort_key(&b.name.to_lowercase())), // support pinyin
            4 => a.size.cmp(&b.size),               // size
            5 => {
                if a.width == b.width {
                    a.height.cmp(&b.height)
                } else {
                    a.width.cmp(&b.width)
                }
            } // dimension
            6 => a.duration.cmp(&b.duration),       // duration
            9 => a.id.cmp(&b.id),                   // ID sort
            _ => a.taken_date.cmp(&b.taken_date),   // Default to taken date
        };
        if sort_order == 1 {
            ordering.reverse()
        } else {
            ordering
        }
    });

    (files, new_count, updated_count)
}

#[derive(serde::Serialize, Default)]
pub struct FolderMtimeSyncResult {
    pub dirty_folder_count: u32,
    pub new_folder_count: u32,
    pub new_file_count: u32,
    pub updated_file_count: u32,
    pub deleted_file_count: u32,
    pub rename_count: u32,
    pub deleted_folder_count: u32,
    pub folder_path_migrations: Vec<FolderPathMigration>,
    /// True when the synchronized folder's file list changed (new, updated,
    /// deleted or renamed file), so the foreground view needs a refresh.
    pub current_folder_changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderPathMigration {
    pub album_id: i64,
    pub old_path: String,
    pub new_path: String,
}

#[derive(Clone)]
struct SyncedFileTask {
    library_id: String,
    file_id: i64,
    file_path: String,
    file_type: i64,
    orientation: i32,
    album_id: i64,
    invalidate_thumbnail: bool,
}

#[derive(Default)]
struct FolderSyncOutcome {
    new_file_count: u32,
    updated_file_count: u32,
    deleted_file_count: u32,
    rename_count: u32,
    unchanged_file_count: u32,
    failed_file_count: u32,
    counts: crate::t_sqlite::FolderScanCounts,
    tasks: Vec<SyncedFileTask>,
}

pub(crate) const FOLDER_SYNC_THUMBNAIL_SIZE: u32 = 512;

fn is_path_not_found(err: &str) -> bool {
    err.contains("No such file or directory")
        || err.contains("The system cannot find the file specified")
}

/// Guard to ensure only one folder sync runs at a time. When a new sync
/// starts the previous one is cancelled (its generation is invalidated).
static FOLDER_SYNC_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ACTIVE_ALBUM_SCANS: Lazy<Mutex<HashSet<i64>>> = Lazy::new(|| Mutex::new(HashSet::new()));
#[derive(Default)]
struct AlbumAccessibilityCache {
    generation: u64,
    ids: HashSet<i64>,
}

impl AlbumAccessibilityCache {
    fn replace_if_current(&mut self, generation: u64, ids: HashSet<i64>) {
        if self.generation == generation { self.ids = ids; }
    }

    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.ids.clear();
    }
}

static INACCESSIBLE_ALBUM_IDS: Lazy<Mutex<AlbumAccessibilityCache>> =
    Lazy::new(|| Mutex::new(AlbumAccessibilityCache::default()));
static ALBUM_SYNC_LOCKS: Lazy<Mutex<HashMap<i64, Arc<Mutex<()>>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

static REMOVING_ALBUMS: Lazy<Mutex<HashMap<i64, usize>>> = Lazy::new(|| Mutex::new(HashMap::new()));

pub(crate) struct AlbumScanGuard {
    album_id: i64,
}

pub(crate) fn has_active_album_scans() -> bool {
    !ACTIVE_ALBUM_SCANS.lock().unwrap().is_empty()
}

impl AlbumScanGuard {
    pub(crate) fn acquire(album_id: i64) -> Result<Self, String> {
        let sync_lock = album_sync_lock(album_id);
        let _sync_guard = sync_lock.lock()
            .map_err(|_| format!("Album sync lock poisoned: {album_id}"))?;
        if album_removal_pending(album_id) {
            return Err(format!("Album {album_id} is being removed"));
        }
        let mut active = ACTIVE_ALBUM_SCANS.lock().unwrap();
        if !active.insert(album_id) {
            return Err(format!("Album {album_id} is already being scanned"));
        }
        Ok(Self { album_id })
    }
}

impl Drop for AlbumScanGuard {
    fn drop(&mut self) {
        ACTIVE_ALBUM_SCANS.lock().unwrap().remove(&self.album_id);
    }
}

/// Marks an album as being removed so no new scan can start while it is being
/// deleted. Cleared automatically on drop.
pub(crate) struct AlbumRemovalGuard {
    album_id: i64,
}

impl AlbumRemovalGuard {
    pub(crate) fn acquire(album_id: i64) -> Self {
        *REMOVING_ALBUMS
            .lock()
            .unwrap()
            .entry(album_id)
            .or_default() += 1;
        Self { album_id }
    }
}

impl Drop for AlbumRemovalGuard {
    fn drop(&mut self) {
        let mut removing = REMOVING_ALBUMS.lock().unwrap();
        if removing.get(&self.album_id).copied().unwrap_or(0) <= 1 {
            removing.remove(&self.album_id);
        } else if let Some(count) = removing.get_mut(&self.album_id) {
            *count -= 1;
        }
    }
}

pub(crate) fn album_removal_pending(album_id: i64) -> bool {
    REMOVING_ALBUMS.lock().unwrap().contains_key(&album_id)
}

fn album_scan_active(album_id: i64) -> bool {
    ACTIVE_ALBUM_SCANS.lock().unwrap().contains(&album_id)
}

pub fn album_sync_lock(album_id: i64) -> Arc<Mutex<()>> {
    ALBUM_SYNC_LOCKS
        .lock()
        .unwrap()
        .entry(album_id)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Drop the per-album sync lock entry after deletion. Any stale queued sync
/// revalidates the album before writing and exits safely.
pub fn release_album_sync_lock(album_id: i64) {
    ALBUM_SYNC_LOCKS.lock().unwrap().remove(&album_id);
}

pub async fn wait_for_album_scan_end(album_id: i64) -> Result<(), String> {
    // Bounded wait: the scan honors the cancellation flag, so it should finish
    // shortly. A deadline prevents `remove_album` from hanging forever if the
    // scan is stuck.
    let deadline = Instant::now() + Duration::from_secs(30);
    while album_scan_active(album_id) {
        if Instant::now() >= deadline {
            return Err(format!(
                "Timed out waiting for album {album_id} scan to finish"
            ));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

pub(crate) fn cancel_folder_mtime_sync() {
    FOLDER_SYNC_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    crate::t_background_pacer::notify_pacing_changed();
}

fn sync_generation_valid(generation: u64) -> bool {
    FOLDER_SYNC_GENERATION.load(std::sync::atomic::Ordering::SeqCst) == generation
}

/// True when background maintenance should yield to foreground browsing work.
/// A recent foreground activity (or an active query) delays background sync for
/// a short grace window without cancelling it, so user interactions stay
/// responsive while scanning still makes steady low-frequency progress.
#[allow(dead_code)]
pub fn background_sync_should_yield(last_activity: Instant, now: Instant, active_queries: usize) -> bool {
    const IDLE_GRACE: Duration = Duration::from_millis(750);
    active_queries > 0 || now.saturating_duration_since(last_activity) < IDLE_GRACE
}

/// Delay background folder mtime sync until the first screen has settled, then
/// run the normal mtime sync (which yields between folders when the user is
/// actively browsing).
static WAL_MAINTENANCE_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const WAL_MAINTENANCE_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// Ask the resident WAL maintenance thread to stop (clean exit).
pub fn stop_wal_maintenance() {
    WAL_MAINTENANCE_STOP.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::t_sqlite::set_background_writes_paused(false);
    crate::t_background_pacer::notify_pacing_changed();
}

struct WalMaintenanceState {
    was_paused: bool,
    last_log: Instant,
    last_threshold_bucket: u8,
    last_optimize: Instant,
    last_optimize_revision: u64,
    backoff: crate::t_sqlite::CheckpointBackoff,
}

/// Minimum interval between idle `PRAGMA optimize` passes.
const PRAGMA_OPTIMIZE_INTERVAL: Duration = Duration::from_secs(300);

fn wal_threshold_bucket(wal_bytes: u64) -> u8 {
    if wal_bytes >= crate::t_sqlite::WAL_TRUNCATE_THRESHOLD_BYTES {
        2
    } else if wal_bytes >= crate::t_sqlite::WAL_SOFT_CHECKPOINT_BYTES {
        1
    } else {
        0
    }
}

fn wal_maintenance_tick(state: &mut WalMaintenanceState) {
    let wal_bytes = crate::t_sqlite::wal_size_bytes();
    let foreground_active = crate::t_query_timing::foreground_query_active();
    let paused = crate::t_sqlite::next_background_pause(state.was_paused, wal_bytes);
    state.was_paused = paused;
    crate::t_sqlite::set_background_writes_paused(paused);

    let planned = crate::t_sqlite::plan_checkpoint(wal_bytes, foreground_active);
    let mut outcome_note = String::from("none");
    let now = Instant::now();
    if let Some(mode) = planned {
        if !state.backoff.allow_attempt(now) {
            outcome_note = format!("{mode:?}:backoff");
        } else {
            // Close idle pooled handles before attempting a truncate so they do
            // not pin a WAL read mark; never hold the pool lock during the pragma.
            if mode == crate::t_sqlite::CheckpointMode::Truncate {
                crate::t_sqlite::release_idle_connections();
            }
            match crate::t_sqlite::checkpoint_with_mode(mode) {
                Ok(crate::t_sqlite::CheckpointOutcome::Checkpointed {
                    busy,
                    log,
                    checkpointed,
                }) => {
                    outcome_note = format!(
                        "{mode:?}:busy={busy},log={log},checkpointed={checkpointed}"
                    );
                    if busy {
                        state.backoff.record_busy(now);
                    } else {
                        state.backoff.record_success(now);
                    }
                }
                Ok(crate::t_sqlite::CheckpointOutcome::Busy) => {
                    outcome_note = format!("{mode:?}:busy");
                    state.backoff.record_busy(now);
                }
                Ok(crate::t_sqlite::CheckpointOutcome::Skipped) => {
                    outcome_note = format!("{mode:?}:skipped");
                }
                Err(error) => {
                    outcome_note = format!("{mode:?}:error={error}");
                    state.backoff.record_busy(now);
                    crate::t_log::lap_warn!("[wal] checkpoint failed: {error}");
                }
            }
        }
    }

    // Lightweight planner-statistics refresh while completely idle: only when
    // the catalog changed since the last pass and the WAL is small, so the
    // optimize write never competes with foreground reads or a checkpoint.
    if !foreground_active && !paused && wal_bytes < crate::t_sqlite::WAL_SOFT_CHECKPOINT_BYTES {
        let revision = crate::t_sqlite::catalog_revision();
        if revision != state.last_optimize_revision
            && state.last_optimize.elapsed() >= PRAGMA_OPTIMIZE_INTERVAL
        {
            match crate::t_sqlite::run_pragma_optimize() {
                Ok(()) => {
                    state.last_optimize = Instant::now();
                    state.last_optimize_revision = revision;
                }
                Err(error) => crate::t_log::lap_warn!("[wal] PRAGMA optimize failed: {error}"),
            }
        }
    }

    let bucket = wal_threshold_bucket(wal_bytes);
    let crossed = bucket > state.last_threshold_bucket;
    let due = state.last_log.elapsed() >= WAL_MAINTENANCE_LOG_INTERVAL;
    if due || crossed {
        state.last_log = Instant::now();
        state.last_threshold_bucket = bucket;
        let mode_text = planned.map_or("none", |mode| match mode {
            crate::t_sqlite::CheckpointMode::Passive => "passive",
            crate::t_sqlite::CheckpointMode::Truncate => "truncate",
        });
        crate::t_log::info(
            "wal",
            &format!(
                "[wal] size_bytes={wal_bytes} paused={paused} foreground_active={foreground_active} plan={mode_text} outcome={outcome_note}"
            ),
        );
    } else if bucket < state.last_threshold_bucket {
        state.last_threshold_bucket = bucket;
    }
}

/// Start the resident WAL maintenance thread. It periodically plans checkpoints
/// from the WAL size and foreground activity, releases idle connections before
/// TRUNCATE, and updates the background write backpressure flag. Errors are
/// logged and retried on the next tick; this thread never panics the process.
pub fn start_wal_maintenance(app_handle: tauri::AppHandle) {
    WAL_MAINTENANCE_STOP.store(false, std::sync::atomic::Ordering::SeqCst);
    let spawn = std::thread::Builder::new()
        .name("wal-maintenance".to_string())
        .spawn(move || {
            use std::sync::atomic::Ordering;
            let mut state = WalMaintenanceState {
                was_paused: crate::t_sqlite::background_writes_paused(),
                last_log: Instant::now(),
                last_threshold_bucket: wal_threshold_bucket(crate::t_sqlite::wal_size_bytes()),
                last_optimize: Instant::now(),
                last_optimize_revision: crate::t_sqlite::catalog_revision(),
                backoff: crate::t_sqlite::CheckpointBackoff::default(),
            };
            loop {
                if WAL_MAINTENANCE_STOP.load(Ordering::SeqCst) {
                    break;
                }
                // If the Tauri state manager is gone the app is shutting down.
                if app_handle
                    .try_state::<crate::t_cmds::IndexCancellation>()
                    .is_none()
                {
                    break;
                }
                let tick = panic::catch_unwind(AssertUnwindSafe(|| {
                    wal_maintenance_tick(&mut state);
                }));
                if tick.is_err() {
                    crate::t_log::lap_warn!("[wal] maintenance tick panicked; continuing");
                }
                // Park on the pacing signal until the next tick, waking early
                // for shutdown and pacing-state notifications.
                let deadline = Instant::now() + crate::t_sqlite::WAL_MAINTENANCE_TICK;
                while !WAL_MAINTENANCE_STOP.load(Ordering::SeqCst) {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    crate::t_background_pacer::wait_for_pacing_signal(remaining);
                }
            }
            crate::t_sqlite::set_background_writes_paused(false);
        });
    if let Err(error) = spawn {
        crate::t_log::lap_warn!("Failed to start WAL maintenance thread: {error}");
    }
}

pub fn schedule_folder_mtime_sync(app: tauri::AppHandle) {
    tauri::async_runtime::spawn_blocking(move || {
        const STARTUP_SETTLE: Duration = Duration::from_millis(1500);
        const YIELD_POLL: Duration = Duration::from_millis(250);
        crate::t_background_pacer::wait_for_pacing_signal(STARTUP_SETTLE);
        // Wait for an initial foreground query burst to finish, but bounded so
        // a continuously busy UI never starves maintenance forever.
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline && crate::t_query_timing::foreground_query_active() {
            crate::t_background_pacer::wait_for_pacing_signal(YIELD_POLL);
        }
        // One lightweight PRAGMA optimize pass per startup session once the
        // first screen has settled; best effort and skipped while the user is
        // still actively querying.
        if !crate::t_query_timing::foreground_query_active() {
            if let Err(error) = crate::t_sqlite::run_pragma_optimize() {
                crate::t_log::lap_warn!("startup PRAGMA optimize failed: {error}");
            }
        }
        // Reclaim a WAL left by a previous session only if it has crossed the
        // threshold and the foreground is idle; never on the startup path.
        let _ = crate::t_sqlite::checkpoint_if_idle(false);
        start_folder_mtime_sync(app);
    });
}

pub fn start_folder_mtime_sync(app_handle: tauri::AppHandle) {
    let Ok(library_id) = crate::t_config::current_library_id() else { return; };
    let generation = FOLDER_SYNC_GENERATION
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        .wrapping_add(1);

    tauri::async_runtime::spawn_blocking(move || {
        match sync_dirty_folders_by_mtime(generation, &library_id) {
            Ok((result, tasks)) => {
                if !sync_generation_valid(generation)
                    || crate::t_config::current_library_id().as_deref() != Ok(library_id.as_str()) {
                    return;
                }
                if !result.folder_path_migrations.is_empty() {
                    let _ = app_handle.emit(
                        "album-folder-paths-migrated",
                        &result.folder_path_migrations,
                    );
                }
                for task in tasks {
                    schedule_synced_file_processing(app_handle.clone(), task);
                }
                if result.dirty_folder_count > 0 || result.new_folder_count > 0 {
                    let _ = app_handle.emit("library-folder-sync-finished", &result);
                    let _ = app_handle.emit("library-total-refreshed", ());
                }
            }
            Err(e) => crate::t_log::lap_warn!("folder mtime sync failed: {e}"),
        }
    });
}

/// Effective directory change timestamp for startup and incremental folder sync.
/// On Unix (notably macOS File Provider volumes such as OneDrive under
/// `~/Library/CloudStorage`), syncing a new subfolder or file can update
/// `st_ctime` on the parent directory while leaving `st_mtime` at an older
/// cloud timestamp. Taking `max(mtime, ctime)` detects both without a schema
/// migration.
fn folder_sync_timestamp(metadata: &fs::Metadata) -> Option<i64> {
    let modified = systemtime_to_timestamp(metadata.modified().ok());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let ctime = metadata.ctime();
        if ctime > 0 {
            return Some(modified.map_or(ctime, |m| m.max(ctime)));
        }
    }
    modified
}

fn folder_sync_timestamp_for_path(folder_path: &str) -> Result<Option<i64>, String> {
    let metadata = fs::metadata(Path::new(folder_path)).map_err(|e| e.to_string())?;
    Ok(folder_sync_timestamp(&metadata))
}

/// Check every known folder in the current library using directory mtime/ctime.
/// Dirty folders are synced in the background without touching unrelated views.
fn sync_dirty_folders_by_mtime(
    generation: u64,
    expected_library_id: &str,
) -> Result<(FolderMtimeSyncResult, Vec<SyncedFileTask>), String> {
    if crate::t_config::current_library_id()? != expected_library_id {
        return Ok((FolderMtimeSyncResult::default(), Vec::new()));
    }
    let mut dirty_folder_count = 0u32;
    let mut new_folder_count = 0u32;
    let mut new_file_count = 0u32;
    let mut updated_file_count = 0u32;
    let mut deleted_file_count = 0u32;
    let mut rename_count = 0u32;
    let mut deleted_folder_count = 0u32;
    let mut folder_path_migrations = Vec::new();
    let mut tasks = Vec::new();
    let mut queue = Vec::new();
    let mut album_accessibility = HashMap::new();
    let pending_live_photo_folders = FolderScanState::folders_needing_version(
        FolderScanState::LIVE_PHOTO_PAIRING,
        FolderScanState::LIVE_PHOTO_PAIRING_VERSION,
    )?;

    // Read folders before their deferred markers: a concurrently created album
    // publishes its root and marker atomically and must not slip into this batch.
    let folders = AFolder::get_all()?;
    let deferred_albums = FolderScanState::deferred_albums()?;
    // A discovered folder is not necessarily visited: only sync directories whose
    // files have already been indexed, even after restarting the application.
    let unvisited_folders = if deferred_albums.is_empty() {
        HashSet::new()
    } else {
        FolderScanState::unvisited_deferred_folders()?
    };
    let mut pacer = crate::t_background_pacer::BackgroundPacer::new(std::time::Duration::ZERO);
    for folder in folders {
        if deferred_albums.contains(&folder.album_id)
            && folder.id.is_none_or(|id| unvisited_folders.contains(&id))
        {
            continue;
        }
        // Yield to foreground queries and to the WAL hard pause; a paused pass
        // stops here and the next maintenance cycle picks the remaining folders.
        if !crate::t_background_pacer::wait_while_background_paused(
            std::time::Duration::from_millis(150),
        ) {
            break;
        }
        if crate::t_query_timing::foreground_query_active() {
            // Stateful condvar-based pacing wait, woken early when the UI goes
            // idle or the sync generation is cancelled.
            pacer.wait_before(crate::t_background_pacer::BackgroundWork::FolderSync);
        }
        if !sync_generation_valid(generation) {
            return Ok((FolderMtimeSyncResult::default(), Vec::new()));
        }
        if album_scan_active(folder.album_id) {
            continue;
        }
        let root_accessible = *album_accessibility
            .entry(folder.album_id)
            .or_insert_with(|| {
                Album::relink_is_protected(folder.album_id)
                    .and_then(|protected| if protected { Ok(false) } else {
                        Album::get_album_by_id(folder.album_id).map(|album| directory_accessible(&album.path))
                    })
                    .unwrap_or(false)
            });
        if !root_accessible {
            continue;
        }
        let folder_ts = match folder_sync_timestamp_for_path(&folder.path) {
            Ok(ts) => ts,
            Err(e) => {
                if is_path_not_found(&e) {
                    // A missing folder may have been renamed or moved outside
                    // its parent. Keep its metadata until an explicit parent
                    // refresh can reconcile or remove it.
                } else {
                    crate::t_log::lap_warn!(
                        "sync_dirty_folders_by_mtime: failed to stat {} ({})",
                        folder.path, e
                    );
                }
                continue;
            }
        };
        let needs_live_photo_reindex = folder
            .id
            .is_none_or(|id| pending_live_photo_folders.contains(&id));
        if folder_ts != folder.modified_at || needs_live_photo_reindex {
            queue.push((folder, folder_ts, needs_live_photo_reindex));
        }
    }

    let mut folders_since_checkpoint: u32 = 0;
    while let Some((folder, latest_mtime, needs_live_photo_reindex)) = queue.pop() {
        if !sync_generation_valid(generation) {
            return Ok((FolderMtimeSyncResult::default(), Vec::new()));
        }
        if album_scan_active(folder.album_id) || album_removal_pending(folder.album_id) {
            continue;
        }
        let gate = FolderSyncWriteGate::new(folder.album_id, expected_library_id, generation);
        let album_usable = match gate.with_write(|| {
            Ok((
                Album::relink_is_protected(folder.album_id)?,
                Album::get_album_by_id(folder.album_id).is_ok(),
            ))
        }) {
            Ok((protected, exists)) => !protected && exists,
            Err(error) if is_folder_sync_abort_error(&error) => {
                return Ok((FolderMtimeSyncResult::default(), Vec::new()));
            }
            Err(error) => {
                crate::t_log::lap_warn!(
                    "sync_dirty_folders_by_mtime: failed to validate album {} ({error})",
                    folder.album_id
                );
                continue;
            }
        };
        if !album_usable {
            continue;
        }
        let folder_id = match folder.id {
            Some(id) => id,
            None => continue,
        };
        dirty_folder_count += 1;

        let child_scan = match gate.with_write(|| {
            scan_new_child_folders(
                folder.album_id,
                &folder.path,
                false,
                &mut folder_path_migrations,
            )
        }) {
            Ok(scan) => scan,
            Err(error) if is_folder_sync_abort_error(&error) => {
                return Ok((FolderMtimeSyncResult::default(), Vec::new()));
            }
            Err(error) => {
                crate::t_log::lap_warn!("Skipping unreadable folder during mtime sync ({}): {}", folder.path, error);
                continue;
            }
        };
        new_folder_count = new_folder_count.saturating_add(u32::try_from(child_scan.folders.len()).unwrap_or(u32::MAX));
        deleted_folder_count += child_scan.deleted_folder_count;
        if !deferred_albums.contains(&folder.album_id) {
            for child in child_scan.folders {
                queue.push((child, None, true));
            }
        }

        let outcome = match sync_folder_direct_files(
            folder_id,
            folder.album_id,
            &folder.path,
            FolderSyncOptions {
                generation,
                full_live_photo_reindex: needs_live_photo_reindex,
                expected_library_id: Some(expected_library_id),
                ..Default::default()
            },
        ) {
            Ok(outcome) => outcome,
            Err(error) if is_folder_sync_abort_error(&error) => {
                return Ok((FolderMtimeSyncResult::default(), Vec::new()));
            }
            Err(error) => {
                crate::t_log::lap_warn!("Skipping folder direct sync ({}): {}", folder.path, error);
                continue;
            }
        };
        if sync_generation_valid(generation) {
            match gate.with_write(|| FolderScanState::save_counts([(folder_id, &outcome.counts)])) {
                Ok(()) => {}
                Err(error) if is_folder_sync_abort_error(&error) => {
                    return Ok((FolderMtimeSyncResult::default(), Vec::new()));
                }
                Err(error) => return Err(error),
            }
        }
        new_file_count += outcome.new_file_count;
        updated_file_count += outcome.updated_file_count;
        deleted_file_count += outcome.deleted_file_count;
        rename_count += outcome.rename_count;
        tasks.extend(outcome.tasks);

        let modified_at = latest_mtime
            .or_else(|| folder_sync_timestamp_for_path(&folder.path).ok().flatten());
        if let Err(error) = gate.with_write(|| {
            let _ = FolderSubfolderState::update_after_scan(folder.album_id, &[FolderSubfolderState {
                path: folder.path.clone(),
                created_at: None,
                modified_at,
                inode: None,
                has_subfolders: child_scan.has_subfolders,
            }]);
            Ok(())
        }) {
            if is_folder_sync_abort_error(&error) {
                return Ok((FolderMtimeSyncResult::default(), Vec::new()));
            }
        }
        // Interruptible batch yield instead of a fixed per-folder sleep: the
        // wait parks on the pacing signal, ends immediately when the sync
        // generation is cancelled or the foreground becomes idle, and idle
        // scanning checkpoints once per batch rather than sleeping per folder.
        folders_since_checkpoint = folders_since_checkpoint.wrapping_add(1);
        if crate::t_query_timing::foreground_query_active() {
            if !crate::t_background_pacer::yield_to_foreground(
                crate::t_background_pacer::BackgroundWork::FolderSync,
                || sync_generation_valid(generation),
            ) {
                return Ok((FolderMtimeSyncResult::default(), Vec::new()));
            }
        } else if folders_since_checkpoint.is_multiple_of(8) {
            let _ = crate::t_sqlite::checkpoint_if_idle(false);
        }
    }

    Ok((
        FolderMtimeSyncResult {
            dirty_folder_count,
            new_folder_count,
            new_file_count,
            updated_file_count,
            deleted_file_count,
            rename_count,
            deleted_folder_count,
            folder_path_migrations,
            current_folder_changed: new_file_count > 0
                || updated_file_count > 0
                || deleted_file_count > 0
                || rename_count > 0,
            refresh_error: None,
        },
        tasks,
    ))
}

struct ChildFolderScan {
    folders: Vec<AFolder>,
    child_paths: Vec<String>,
    has_subfolders: bool,
    deleted_folder_count: u32,
}

/// One-time-per-path hint when a source directory accumulates tens of
/// thousands of entries: flat megadirectories are the single largest scan
/// bottleneck (EXT4 direntry lookups + mandatory name sorting), and PhotoPrism
/// measured 0.5 files/s there vs normal throughput after YYYY-MM layering.
static LARGE_DIRECTORY_WARNED: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
    std::sync::Mutex::new(None);
const LARGE_DIRECTORY_FILE_LIMIT: usize = 50_000;

fn warn_large_source_directory(path: &str, entry_count: usize) {
    if entry_count < LARGE_DIRECTORY_FILE_LIMIT {
        return;
    }
    let mut seen = match LARGE_DIRECTORY_WARNED.lock() {
        Ok(seen) => seen,
        Err(poisoned) => poisoned.into_inner(),
    };
    let seen = seen.get_or_insert_with(std::collections::HashSet::new);
    if seen.insert(path.to_string()) {
        crate::t_log::lap_warn!(
            "directory '{path}' holds {entry_count} entries; consider splitting into YYYY-MM subfolders to keep indexing fast"
        );
    }
}

fn scan_new_child_folders(
    album_id: i64,
    folder_path: &str,
    reconcile_removed_children: bool,
    folder_path_migrations: &mut Vec<FolderPathMigration>,
) -> Result<ChildFolderScan, String> {
    let album = Album::get_album_by_id(album_id)?;
    if album.excludes_path(Path::new(folder_path)) {
        return Ok(ChildFolderScan { folders: Vec::new(), child_paths: Vec::new(), has_subfolders: false,
            deleted_folder_count: 0 });
    }
    let entries = fs::read_dir(folder_path).map_err(|e| e.to_string())?;
    let mut has_subfolders = false;
    let mut seen_paths = HashSet::new();
    let mut entry_count = 0usize;

    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        entry_count += 1;
        if is_fs_entry_hidden(&entry) {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        if album.excludes_path(&entry.path()) { continue; }
        has_subfolders = true;

        let child_path = entry.path().to_string_lossy().to_string();
        seen_paths.insert(child_path.clone());
    }

    warn_large_source_directory(folder_path, entry_count);

    let mut new_folders = Vec::new();
    for child_path in &seen_paths {
        if AFolder::fetch(child_path)?.is_some() {
            continue;
        }
        let inode = FileInfo::new(child_path)
            .ok()
            .map(|info| info.inode as i64)
            .filter(|inode| *inode != 0);
        if let Some(old_path) = AFolder::migrate_path_by_inode(album_id, child_path, inode)? {
            folder_path_migrations.push(FolderPathMigration {
                album_id,
                old_path,
                new_path: child_path.clone(),
            });
        }
        if AFolder::fetch(child_path)?.is_some() {
            continue;
        }
        new_folders.push(AFolder::add_to_db(album_id, child_path)?);
    }

    // The background mtime sync visits every known folder but preserves
    // missing paths. Avoid loading every album path once per dirty folder;
    // reconciliation is needed only for an explicit subfolder refresh.
    let deleted_folder_count = if reconcile_removed_children {
        let deleted = AFolder::delete_unseen_direct_children(album_id, folder_path, &seen_paths)?;
        u32::try_from(deleted).unwrap_or(u32::MAX)
    } else {
        0
    };

    Ok(ChildFolderScan {
        folders: new_folders,
        child_paths: seen_paths.into_iter().collect(),
        has_subfolders,
        deleted_folder_count,
    })
}

pub(crate) fn is_live_photo_candidate_name(name: &str) -> bool {
    matches!(
        Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "heic" | "heif" | "hif" | "jpg" | "jpeg" | "mov"
    )
}

#[derive(Default)]
struct FolderSyncOptions<'a> {
    generation: u64,
    full_live_photo_reindex: bool,
    explicit_refresh: bool,
    interactive: bool,
    /// Library whose catalog this sync may write. When set, every write is
    /// validated against it under a short-lived library read lock.
    expected_library_id: Option<&'a str>,
    on_first_batch: Option<(u32, &'a dyn Fn())>,
    on_progress: Option<&'a dyn Fn(usize, usize)>,
    /// Extra cancellation predicate for an explicit album scan that drives
    /// this directory pipeline (generation 0 alone never cancels).
    cancel: Option<&'a (dyn Fn() -> bool + Sync)>,
    /// File to skip during recovered indexing after a crash on a bad file.
    skip_file_path: Option<&'a str>,
    /// Observe child directories from the single directory walk so the
    /// caller never needs a second enumeration pass.
    on_child_dir: Option<&'a dyn Fn(PathBuf)>,
    /// Observe a file about to undergo metadata parsing, so an explicit album
    /// scan can keep its crash-recovery marker current without touching
    /// unchanged files.
    on_file_attempt: Option<&'a dyn Fn(&str)>,
}

/// Short-lived write gate for folder sync.
///
/// Directory walking, stat calls and metadata parsing stay outside any lock.
/// Only individual catalog mutations acquire the library read lock (so a
/// library switch/removal waits for at most one small operation) and the
/// per-album sync mutex (so concurrent syncs of the same album serialize their
/// writes). Lock order is always library → album, matching destructive album
/// removal.
struct FolderSyncWriteGate<'a> {
    album_id: i64,
    expected_library_id: &'a str,
    generation: u64,
}

impl<'a> FolderSyncWriteGate<'a> {
    fn new(album_id: i64, expected_library_id: &'a str, generation: u64) -> Self {
        Self {
            album_id,
            expected_library_id,
            generation,
        }
    }

    fn with_write<T>(
        &self,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _library_guard = crate::t_cmds::FILE_REFRESH_LIBRARY_LOCK
            .try_read()
            .map_err(|_| "Library changed".to_string())?;
        if crate::t_config::current_library_id()? != self.expected_library_id {
            return Err("Library changed".to_string());
        }
        self.validate_generation_and_album()?;
        let album_lock = album_sync_lock(self.album_id);
        let _album_guard = album_lock
            .lock()
            .map_err(|_| format!("Album sync lock poisoned: {}", self.album_id))?;
        // Re-check after waiting for the album lock: removal or library switch
        // may have started while this operation was queued.
        self.validate_generation_and_album()?;
        operation()
    }

    fn validate_generation_and_album(&self) -> Result<(), String> {
        if self.generation != 0 && !sync_generation_valid(self.generation) {
            return Err("Sync cancelled".to_string());
        }
        if album_removal_pending(self.album_id) {
            return Err("Album is being removed".to_string());
        }
        Ok(())
    }
}

fn is_folder_sync_abort_error(error: &str) -> bool {
    matches!(
        error,
        "Library changed" | "Sync cancelled" | "Album is being removed"
    ) || error.starts_with("Album sync lock poisoned")
}

#[derive(Clone)]
struct PendingNewFile {
    file_path: String,
    file_type: i64,
}

#[allow(clippy::too_many_arguments)]
fn process_pending_new_files(
    jobs: Vec<PendingNewFile>,
    folder_id: i64,
    album: &Album,
    album_id: i64,
    library_id: &str,
    gate: &FolderSyncWriteGate<'_>,
    scan_time: i64,
    writer: &mut crate::t_sqlite::folder_sync::FolderCatalogWriter,
    new_count: &mut u32,
    failed_file_count: &mut u32,
    counts: &mut crate::t_sqlite::FolderScanCounts,
    tasks: &mut Vec<SyncedFileTask>,
    live_photo_affected_names: &mut HashSet<String>,
    on_first_batch: Option<(u32, &dyn Fn())>,
    first_batch_notified: &mut bool,
    interactive: bool,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<bool, String> {
    if jobs.is_empty() {
        return Ok(false);
    }
    let workers = crate::t_sqlite::scan_pipeline::parse_worker_count(interactive);
    let outputs = crate::t_sqlite::scan_pipeline::run_parse_pipeline(
        jobs,
        workers,
        |job| {
            let started = Instant::now();
            let parsed = crate::t_sqlite::folder_sync::build_new_file(
                folder_id,
                &job.file_path,
                job.file_type,
                None,
            );
            crate::t_scan_timing::add_unified_phase(
                crate::t_scan_timing::UnifiedPhase::Parse,
                u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            );
            parsed
        },
        is_cancelled,
    );
    if is_cancelled() {
        return Ok(true);
    }
    for output in outputs {
        match output.result {
            Ok(mut file) => {
                file.last_scan_time = Some(scan_time);
                file.file_path = Some(output.job.file_path);
                writer.push(crate::t_sqlite::folder_sync::FolderWrite::New(Box::new(file)));
            }
            Err(error) => {
                *failed_file_count += 1;
                counts.failed_size += fs::metadata(&output.job.file_path).map_or(0, |m| m.len());
                crate::t_log::lap_warn!(
                    "sync_folder: failed to add file to DB: {} ({error})",
                    output.job.file_path
                );
            }
        }
    }
    if writer.should_flush() {
        let outcome = gate.with_write(|| writer.flush_batch())?;
        apply_folder_flush_outcome(
            outcome,
            album,
            album_id,
            library_id,
            new_count,
            tasks,
            live_photo_affected_names,
            on_first_batch,
            first_batch_notified,
        );
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn apply_folder_flush_outcome(
    outcome: crate::t_sqlite::folder_sync::FolderFlushOutcome,
    album: &Album,
    album_id: i64,
    library_id: &str,
    new_count: &mut u32,
    tasks: &mut Vec<SyncedFileTask>,
    live_photo_affected_names: &mut HashSet<String>,
    on_first_batch: Option<(u32, &dyn Fn())>,
    first_batch_notified: &mut bool,
) {
    for file in outcome.new_files {
        *new_count += 1;
        if let Some((batch_size, notify)) = on_first_batch {
            if *new_count == batch_size && !*first_batch_notified {
                notify();
                *first_batch_notified = true;
            }
        }
        if is_live_photo_candidate_name(&file.name) {
            live_photo_affected_names.insert(file.name.clone());
        }
        let file_type = file.file_type.unwrap_or(0);
        if should_process_synced_file(&file, file_type, album.small_image_filter) {
            if let Some(file_id) = file.id {
                tasks.push(SyncedFileTask {
                    library_id: library_id.to_string(),
                    file_id,
                    file_path: file.file_path.clone().unwrap_or_default(),
                    file_type,
                    orientation: file.e_orientation.unwrap_or(1) as i32,
                    album_id,
                    invalidate_thumbnail: false,
                });
            }
        }
    }
}

fn sync_folder_direct_files(
    folder_id: i64,
    album_id: i64,
    folder_path: &str,
    options: FolderSyncOptions<'_>,
) -> Result<FolderSyncOutcome, String> {
    let FolderSyncOptions { generation, full_live_photo_reindex, explicit_refresh, interactive, expected_library_id, on_first_batch, on_progress, cancel, skip_file_path, on_child_dir, on_file_attempt } = options;
    let relink_protected = Album::relink_is_protected(album_id)?;
    if !explicit_refresh && relink_protected {
        return Ok(FolderSyncOutcome::default());
    }
    let album = Album::get_album_by_id(album_id)?;
    if album.excludes_path(Path::new(folder_path)) { return Ok(FolderSyncOutcome::default()); }
    let library_id = match expected_library_id {
        Some(id) => id.to_string(),
        None => crate::t_config::current_library_id()?,
    };
    let gate = FolderSyncWriteGate::new(album_id, &library_id, generation);
    let scan_time = Utc::now().timestamp_millis();
    // Phase timing: catalog_us accumulates time spent inside AFile writes
    // (SELECT + INSERT/UPDATE per file); walk_total covers the whole loop.
    let walk_start = Instant::now();
    let mut catalog_us = 0u64;
    let mut seen_names = HashSet::new();
    let mut seen_inodes = HashSet::new();
    let mut new_count = 0u32;
    let mut updated_count = 0u32;
    let mut rename_count = 0u32;
    let mut unchanged_count = 0u32;
    let mut tasks = Vec::new();
    let mut live_photo_affected_names = HashSet::new();
    let mut failed_file_count = 0;
    let mut counts = crate::t_sqlite::FolderScanCounts::default();

    // Helper to check background cancellation (generation 0 = foreground, never cancels
    // unless an explicit caller-supplied predicate asks to stop).
    let is_cancelled = || {
        (generation != 0 && (!sync_generation_valid(generation) || album_scan_active(album_id)))
            || cancel.is_some_and(|predicate| predicate())
    };

    // Load one lightweight snapshot for rename detection, unchanged detection,
    // deletion candidates and live-photo reindexing (instead of full-row reads).
    let snapshot = gate.with_write(|| {
        let conn = crate::t_sqlite::open_conn()?;
        crate::t_sqlite::folder_sync::load_folder_snapshot(&conn, folder_id)
    })?;
    // Existing folders must finish rename/deletion reconciliation before being refreshed.
    let on_first_batch = on_first_batch.filter(|_| snapshot.rows_by_name.is_empty());
    let db_inodes = snapshot.rows_by_inode.clone();
    let mut writer = crate::t_sqlite::folder_sync::FolderCatalogWriter::new(library_id.clone())?;
    let mut first_batch_notified = false;
    let parse_batch_size = crate::t_sqlite::scan_pipeline::ScanPipeline::new(interactive).batch_size;
    let mut pending_new_files: Vec<PendingNewFile> = Vec::new();

    let mut current = 0;
    let mut last_progress = Instant::now();
    // A zero total means discovery is still in progress; do not pre-read the directory.
    if let Some(report) = on_progress { report(0, 0); }
    for entry in WalkDir::new(folder_path)
        .min_depth(1)
        .max_depth(1)
        .into_iter()
        .filter_entry(is_visible_or_root)
    {
        let entry = entry.map_err(|error| error.to_string())?;
        if !entry.file_type().is_file() {
            if entry.file_type().is_dir() {
                let path = entry.path();
                if !is_own_cache_directory(path) && !album.excludes_path(path) {
                    if let Some(observe) = on_child_dir {
                        observe(path.to_path_buf());
                    }
                }
            }
            continue;
        }
        if let Some(report) = on_progress {
            if last_progress.elapsed() >= Duration::from_millis(200) {
                report(current, 0);
                last_progress = Instant::now();
            }
        }
        current += 1;
        let path = entry.path();
        let file_path_str = match path.to_str() {
            Some(p) => p,
            None => continue,
        };
        let file_name = get_file_name(file_path_str);
        seen_names.insert(file_name.clone());

        if skip_file_path == Some(file_path_str) {
            failed_file_count += 1;
            counts.failed_size += entry.metadata().map_or(0, |m| m.len());
            crate::t_log::lap_warn!(
                "Skipping suspected problematic file during recovered indexing: {file_path_str}"
            );
            continue;
        }

        // Inode lookup on Windows opens a file handle (CreateFileW). Rows already
        // tracked by name with a stored inode take the unchanged fast path without
        // probing it; compute it lazily for new/renamed records, inode backfill,
        // and deletion reconciliation.
        if let Some(ftype) = get_file_type(file_path_str) {
            if !album.allows_file_type(ftype) { continue; }
            match gate.with_write(|| skip_excluded_image(&album, file_path_str, ftype)) {
                Ok(None) => {}
                Ok(Some(changed)) => {
                    updated_count += changed;
                    if changed > 0 && is_live_photo_candidate_name(&file_name) {
                        live_photo_affected_names.insert(file_name.clone());
                    }
                    continue;
                }
                Err(error) => {
                    if is_folder_sync_abort_error(&error) {
                        return Err(error);
                    }
                    failed_file_count += 1;
                    counts.failed_size += fs::metadata(file_path_str).map_or(0, |m| m.len());
                    crate::t_log::lap_warn!("sync_folder: failed to retain excluded image {file_path_str}: {error}");
                    continue;
                }
            }
            // Check for rename: a file whose file_id matches a known DB record
            // with a different name.
            // A name already in the snapshot is not a rename candidate; avoid
            // opening a Windows file handle for unchanged files.
            let current_inode = if snapshot.rows_by_name.contains_key(&file_name) {
                None
            } else {
                let fid = file_id(path);
                if let Some(fid) = fid.filter(|fid| *fid > 0) {
                    seen_inodes.insert(fid);
                }
                fid
            };
            let renamed: Option<(i64, String)> = current_inode.and_then(|fid| {
                if fid > 0 {
                    db_inodes.get(&fid).and_then(|(db_id, db_name)| {
                        if db_name != &file_name {
                            Some((*db_id, db_name.clone()))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            });

            if let Some((db_id, old_file_name)) = renamed {
                if is_cancelled() {
                    return Ok(FolderSyncOutcome::default());
                }
                // Update the existing DB record to point to the new name/path.
                let renamed_file = {
                    let t = Instant::now();
                    let r = gate.with_write(|| if content_readable(file_path_str) {
                        AFile::update_file_info(db_id, file_path_str, scan_time)
                    } else {
                        AFile::update_path(db_id, file_path_str, scan_time)
                    });
                    catalog_us += u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
                    r
                };
                let updated_file = match renamed_file {
                    Ok(Some(file)) => file,
                    Err(error) if is_folder_sync_abort_error(&error) => return Err(error),
                    result => {
                        failed_file_count += 1;
                        counts.failed_size += fs::metadata(file_path_str).map_or(0, |m| m.len());
                        let error = result.err().unwrap_or_else(|| "Catalog row not found".into());
                        crate::t_log::lap_warn!("sync_folder: failed to update renamed file {file_path_str}: {error}");
                        continue;
                    }
                };
                rename_count += 1;
                if is_live_photo_candidate_name(&file_name) {
                    live_photo_affected_names.insert(file_name.clone());
                }
                if is_live_photo_candidate_name(&old_file_name) {
                    live_photo_affected_names.insert(old_file_name);
                }
                if should_process_synced_file(&updated_file, ftype, album.small_image_filter) {
                    tasks.push(SyncedFileTask {
                        library_id: library_id.clone(),
                        file_id: db_id,
                        file_path: file_path_str.to_string(),
                        file_type: ftype,
                        orientation: updated_file.e_orientation.unwrap_or(1) as i32,
                        album_id,
                        invalidate_thumbnail: false,
                    });
                }
            } else {
                if is_cancelled() {
                    return Ok(FolderSyncOutcome::default());
                }
                let metadata = fs::metadata(file_path_str).ok();
                let full_path = file_path_str.to_string();
                let snapshot_row = snapshot.rows_by_name.get(&file_name);
                // Only probe the inode when the existing row lacks one, so an
                // ordinary incremental scan avoids one CreateFileW per file.
                let current_inode = if snapshot_row.is_some_and(|row| row.inode.is_none()) {
                    let fid = file_id(path);
                    if let Some(fid) = fid.filter(|fid| *fid > 0) {
                        seen_inodes.insert(fid);
                    }
                    fid
                } else {
                    current_inode
                };
                // A row marked metadata_pending only carries deferred XMP/embedded
                // text work: the background XMP queue drains it from the DB. Sending
                // those rows through AFile::add_to_db re-parsed every EXIF field
                // (~70ms/file on a real 250k-photo library) and invalidated the
                // thumbnail, so a routine rescan spent tens of minutes redoing work
                // and regenerated tens of thousands of thumbnails. Keep them on the
                // batch mark-seen fast path.
                let unchanged_existing = snapshot_row.is_some_and(|row| {
                    !row.cloud_only
                        && row.file_type == ftype
                        // A record with a missing inode can still take the fast
                        // path when the inode is unobtainable; when it is
                        // obtainable, ExistingUnchanged backfills it without a
                        // full metadata re-parse.
                        && (row.inode.is_some() || current_inode.is_none())
                        && !(ftype == 2
                            && row
                                .e_date_time
                                .as_deref()
                                .and_then(metadata_wallclock_date)
                                .is_some())
                        && metadata.as_ref().is_some_and(|meta| {
                            row.size == i64::try_from(meta.len()).unwrap_or(i64::MAX)
                                && row.modified_at
                                    == systemtime_to_timestamp(meta.modified().ok()).unwrap_or(0)
                        })
                });
                // With XMP import enabled, only re-parse files whose sidecar
                // actually changed since the last scan. Previously every
                // existing file was forcibly sent through the full path,
                // defeating incremental scans entirely.
                let needs_full_existing_refresh = (crate::metadata::xmp::is_xmp_import_enabled()
                    && crate::metadata::xmp::sidecar_newer_than(
                        Path::new(file_path_str),
                        snapshot_row.map_or(0, |row| row.last_scan_time),
                    ))
                    || snapshot_row.is_some_and(|row| {
                        row.comments_missing
                            && Path::new(file_path_str)
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                    })
                    // Only an explicit refresh probes ordinary JPEGs for a
                    // newly added motion-photo offset; routine incremental
                    // scans must not re-parse every JPEG whose offset is NULL.
                    || (explicit_refresh
                        && ftype == 1
                        && crate::t_image::is_jpeg_path(file_path_str)
                        && snapshot_row.is_some_and(|row| row.motion_photo_offset.is_none()));
                if let Some(row) = snapshot_row.filter(|_| {
                    unchanged_existing && !needs_full_existing_refresh
                }) {
                    // Existing unchanged row: batch the mark-seen update and
                    // only queue a thumbnail task if the row has none yet. The
                    // old `!has_embedding` arm re-queued every unchanged photo
                    // on every scan; thumbnail-only jobs cannot create missing
                    // embeddings anyway (embeddings come from the embed queue).
                    unchanged_count += 1;
                    writer.push(crate::t_sqlite::folder_sync::FolderWrite::ExistingUnchanged {
                        id: row.id,
                        last_scan_time: scan_time,
                        inode: current_inode.filter(|inode| *inode > 0 && row.inode.is_none())
                            .map(|inode| inode as i64),
                    });
                    if row.album_visible
                        && !dimensions_excluded(
                            ftype,
                            u32::try_from(row.width.max(0)).unwrap_or(0),
                            u32::try_from(row.height.max(0)).unwrap_or(0),
                            album.small_image_filter,
                        )
                        && !row.has_thumbnail
                    {
                        tasks.push(SyncedFileTask {
                            library_id: library_id.clone(),
                            file_id: row.id,
                            file_path: full_path.clone(),
                            file_type: ftype,
                            orientation: row.e_orientation.unwrap_or(1) as i32,
                            album_id,
                            invalidate_thumbnail: false,
                        });
                    }
                } else if snapshot_row.is_none()
                    && metadata
                        .as_ref()
                        .is_some_and(|meta| !is_cloud_only(meta))
                {
                    // New regular file: queue metadata parsing on the bounded
                    // worker pipeline, then batch-insert the results.
                    if let Some(observe) = on_file_attempt {
                        observe(file_path_str);
                    }
                    pending_new_files.push(PendingNewFile {
                        file_path: full_path,
                        file_type: ftype,
                    });
                    if pending_new_files.len() >= parse_batch_size {
                        let jobs = std::mem::take(&mut pending_new_files);
                        let cancelled = process_pending_new_files(
                            jobs,
                            folder_id,
                            &album,
                            album_id,
                            &library_id,
                            &gate,
                            scan_time,
                            &mut writer,
                            &mut new_count,
                            &mut failed_file_count,
                            &mut counts,
                            &mut tasks,
                            &mut live_photo_affected_names,
                            on_first_batch,
                            &mut first_batch_notified,
                            interactive,
                            &is_cancelled,
                        )?;
                        if cancelled {
                            return Ok(FolderSyncOutcome::default());
                        }
                    }
                } else {
                    // Existing changed/cloud/metadata-pending row: keep the full
                    // refresh semantics (stat updates, XMP/comment import, etc.).
                    if let Some(observe) = on_file_attempt {
                        observe(file_path_str);
                    }
                    let res = {
                        let t = Instant::now();
                        let r = gate.with_write(|| AFile::add_to_db(folder_id, file_path_str, ftype, scan_time));
                        catalog_us += u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
                        r
                    };
                    match res {
                        Ok((file, status)) => {
                            if status == 1 {
                                new_count += 1;
                                if let Some((batch_size, notify)) = on_first_batch {
                                    if new_count == batch_size && !first_batch_notified {
                                        notify();
                                        first_batch_notified = true;
                                    }
                                }
                                if is_live_photo_candidate_name(&file_name) {
                                    live_photo_affected_names.insert(file_name.clone());
                                }
                            } else if status == 2 {
                                updated_count += 1;
                                if is_live_photo_candidate_name(&file_name) {
                                    live_photo_affected_names.insert(file_name.clone());
                                }
                            }
                            if should_process_synced_file(&file, ftype, album.small_image_filter) {
                                if let Some(file_id) = file.id {
                                    tasks.push(SyncedFileTask {
                                        library_id: library_id.clone(),
                                        file_id,
                                        file_path: file_path_str.to_string(),
                                        file_type: ftype,
                                        orientation: file.e_orientation.unwrap_or(1) as i32,
                                        album_id,
                                        invalidate_thumbnail: status == 2,
                                    });
                                }
                            }
                        }
                        Err(error) => {
                            if is_folder_sync_abort_error(&error) {
                                return Err(error);
                            }
                            failed_file_count += 1;
                            counts.failed_size +=
                                fs::metadata(file_path_str).map_or(0, |m| m.len());
                            crate::t_log::lap_warn!(
                                "sync_folder: failed to add file to DB: {file_path_str} ({error})"
                            );
                        }
                    }
                }
                if writer.should_flush() {
                    let outcome = gate.with_write(|| writer.flush_batch())?;
                    apply_folder_flush_outcome(
                        outcome,
                        &album,
                        album_id,
                        &library_id,
                        &mut new_count,
                        &mut tasks,
                        &mut live_photo_affected_names,
                        on_first_batch,
                        &mut first_batch_notified,
                    );
                }
            }
        } else if !is_ignored_scan_sidecar(path) {
            counts.skipped_count += 1;
            counts.skipped_size += entry.metadata().map_or(0, |m| m.len());
        }
    }

    if !pending_new_files.is_empty() {
        let jobs = std::mem::take(&mut pending_new_files);
        let cancelled = process_pending_new_files(
            jobs,
            folder_id,
            &album,
            album_id,
            &library_id,
            &gate,
            scan_time,
            &mut writer,
            &mut new_count,
            &mut failed_file_count,
            &mut counts,
            &mut tasks,
            &mut live_photo_affected_names,
            on_first_batch,
            &mut first_batch_notified,
            interactive,
            &is_cancelled,
        )?;
        if cancelled {
            return Ok(FolderSyncOutcome::default());
        }
    }

    // Flush new files/updated rows before reconciliation and deletion.
    let outcome = gate.with_write(|| writer.flush_batch())?;
    apply_folder_flush_outcome(
        outcome,
        &album,
        album_id,
        &library_id,
        &mut new_count,
        &mut tasks,
        &mut live_photo_affected_names,
        on_first_batch,
        &mut first_batch_notified,
    );

    // Delete DB records that are truly gone (name not on disk AND file_id not seen).
    // Uses the stored inode so rename detection works even when the old path
    // no longer exists on disk.
    if is_cancelled() {
        return Ok(FolderSyncOutcome::default());
    }
    let album = Album::get_album_by_id(album_id).map_err(|e| e.to_string())?;
    if !directory_accessible(&album.path) || !directory_accessible(folder_path) {
        return Err(format!(
            "Folder became inaccessible during sync: {folder_path}"
        ));
    }
    // Keep unmatched metadata throughout Relink protection, including manual refreshes.
    let deleted_count: u32 = if relink_protected { 0 } else {
        for row in snapshot.rows_by_name.values() {
            if !row.album_visible || seen_names.contains(&row.name) {
                continue;
            }
            let still_exists = row
                .inode
                .is_some_and(|ino| ino > 0 && seen_inodes.contains(&(ino as u64)));
            if still_exists {
                continue;
            }
            if is_cancelled() {
                return Ok(FolderSyncOutcome::default());
            }
            if is_live_photo_candidate_name(&row.name) {
                live_photo_affected_names.insert(row.name.clone());
            }
            writer.push(crate::t_sqlite::folder_sync::FolderWrite::Delete { id: row.id });
        }
        let outcome = gate.with_write(|| writer.flush_batch())?;
        u32::try_from(outcome.deleted).unwrap_or(u32::MAX)
    };

    if full_live_photo_reindex {
        for name in snapshot.rows_by_name.keys() {
            if is_live_photo_candidate_name(name) {
                live_photo_affected_names.insert(name.clone());
            }
        }
    }

    gate.with_write(|| {
        let pairing_result = AFile::pair_live_photos_in_folder(
            folder_id,
            &live_photo_affected_names,
            full_live_photo_reindex,
        );
        if full_live_photo_reindex {
            pairing_result.map_err(|error| {
                format!(
                    "Failed to complete Live Photo reindex for folder {folder_path}: {error}"
                )
            })?;
            FolderScanState::mark_completed(
                folder_id,
                FolderScanState::LIVE_PHOTO_PAIRING,
                FolderScanState::LIVE_PHOTO_PAIRING_VERSION,
            )
            .map_err(|error| {
                format!(
                    "Failed to mark Live Photo reindex complete for folder {folder_path}: {error}"
                )
            })?;
        } else if let Err(error) = pairing_result {
            crate::t_log::lap_warn!(
                "Failed to pair Live Photos in folder {folder_path}: {error}"
            );
        }
        Ok(())
    })?;

    if let Some(report) = on_progress { report(current, current); }
    counts.failed_count = failed_file_count as u64;
    let walk_total_ms = u64::try_from(walk_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let folder_label = std::path::Path::new(folder_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(folder_path);
    let tasks_scheduled = tasks.len() as u64;
    crate::t_scan_timing::report_catalog(
        folder_label,
        (new_count + updated_count + rename_count) as u64,
        new_count as u64,
        updated_count as u64,
        rename_count as u64,
        walk_total_ms,
        catalog_us / 1000,
        tasks_scheduled,
    );
    crate::t_scan_timing::report_final(tasks_scheduled);
    Ok(FolderSyncOutcome {
        new_file_count: new_count,
        updated_file_count: updated_count,
        deleted_file_count: deleted_count,
        rename_count,
        unchanged_file_count: unchanged_count,
        failed_file_count,
        counts,
        tasks,
    })
}

fn pair_live_photos_after_album_index(album_id: i64) -> Result<(), String> {
    for folder in AFolder::get_in_album(album_id)? {
        let folder_id = folder
            .id
            .ok_or_else(|| format!("Folder has no id: {}", folder.path))?;

        // A Live Photo always has a MOV companion. Avoid loading every file
        // and constructing pairing candidates for ordinary folders, while
        // still clearing associations whose companion MOV was removed.
        let (has_mov, has_live_photo_pairs) = AFile::live_photo_folder_state(folder_id)?;
        if !has_mov {
            if has_live_photo_pairs {
                AFile::clear_live_photo_pairs_in_folder(folder_id)?;
            }
            continue;
        }

        let files = AFile::get_files_by_folder_id(folder_id)?;
        let affected_names = files
            .into_iter()
            .filter_map(|file| is_live_photo_candidate_name(&file.name).then_some(file.name))
            .collect::<HashSet<_>>();

        let refresh_missing_identifiers = FolderScanState::needs_version(
            folder_id,
            FolderScanState::LIVE_PHOTO_PAIRING,
            FolderScanState::LIVE_PHOTO_PAIRING_VERSION,
        )?;
        AFile::pair_live_photos_in_folder(
            folder_id,
            &affected_names,
            refresh_missing_identifiers,
        )?;
        FolderScanState::mark_completed(
            folder_id,
            FolderScanState::LIVE_PHOTO_PAIRING,
            FolderScanState::LIVE_PHOTO_PAIRING_VERSION,
        )?;
    }
    Ok(())
}

/// RAW+JPEG pairing is derived from the complete folder index, just like Live
/// Photo pairing.  Doing this after an album scan covers files which already
/// existed before grouping was enabled and folders not touched by an
/// incremental mtime sync.
static RAW_PAIR_GROUPING: Mutex<Option<bool>> = Mutex::new(None);

pub(crate) fn reconcile_raw_pair_grouping(enabled: bool) -> Result<(), String> {
    let mut grouping = RAW_PAIR_GROUPING.lock().map_err(|error| error.to_string())?;
    *grouping = Some(enabled);
    AFile::reconcile_raw_jpeg_pairs(enabled)
}

pub(crate) fn reconcile_raw_pairs_in_folder(folder_id: i64, fallback: bool) -> Result<usize, String> {
    let grouping = RAW_PAIR_GROUPING.lock().map_err(|error| error.to_string())?;
    if grouping.unwrap_or(fallback) {
        AFile::pair_raw_jpeg_in_folder(folder_id)
    } else {
        AFile::clear_raw_jpeg_pairs_in_folder(folder_id)
    }
}

fn reconcile_raw_jpeg_pairs_after_album_index(
    album_id: i64,
    group_raw_jpeg_pairs: bool,
) -> Result<(), String> {
    let grouping = RAW_PAIR_GROUPING.lock().map_err(|error| error.to_string())?;
    if !grouping.unwrap_or(group_raw_jpeg_pairs) {
        AFile::clear_raw_jpeg_pairs_in_album(album_id)?;
        return Ok(());
    }
    for folder in AFolder::get_in_album(album_id)? {
        let folder_id = folder
            .id
            .ok_or_else(|| format!("Folder has no id: {}", folder.path))?;
        AFile::pair_raw_jpeg_in_folder(folder_id)?;
    }
    Ok(())
}

fn folder_files_changed(album: &Album, folder_id: i64, folder_path: &str, check_existing: bool) -> Result<bool, String> {
    if album.excludes_path(Path::new(folder_path)) {
        return Ok(false);
    }
    let mut files = AFile::file_stats_in_folder(folder_id)?;
    let check_xmp = crate::metadata::xmp::is_xmp_import_enabled();
    let min_scan_time = files.values().map(|(_, _, scanned)| *scanned).min();
    for entry in WalkDir::new(folder_path)
        .min_depth(1)
        .max_depth(1)
        .into_iter()
        .filter_entry(is_visible_or_root)
    {
        let entry = entry.map_err(|error| error.to_string())?;
        let Some(name) = entry.file_name().to_str() else { continue };
        let indexed_stat = files.remove(name);
        if !entry.file_type().is_file() {
            if check_existing && indexed_stat.is_some() {
                return Ok(true);
            }
            continue;
        }
        if let Some((size, modified, _)) = indexed_stat {
            if check_existing {
                let metadata = entry.metadata().map_err(|error| error.to_string())?;
                if metadata.len() as i64 != size
                    || systemtime_to_timestamp(metadata.modified().ok()) != modified
                {
                    return Ok(true);
                }
            }
            continue;
        }
        if check_xmp
            && entry
                .path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("xmp"))
        {
            if let Some(scanned) = min_scan_time {
                if let Some(modified) = entry.metadata().ok().and_then(|m| m.modified().ok()) {
                    if chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis() > scanned {
                        return Ok(true);
                    }
                }
            }
            continue;
        }
        let Some(path) = entry.path().to_str() else { continue };
        if let Some(file_type) = get_file_type(path) {
            if album.allows_file_type(file_type)
                && excluded_image_dimensions(path, file_type, album.small_image_filter).is_none()
            {
                return Ok(true);
            }
        }
    }
    Ok(check_existing && !files.is_empty())
}

/// Sync the opened folder, including changes that leave its mtime unchanged.
pub fn sync_single_folder(
    app_handle: &tauri::AppHandle,
    expected_library_id: &str,
    album_id: i64,
    folder_id: Option<i64>,
    folder_path: &str,
    group_raw_jpeg_pairs: bool,
    on_first_batch: Option<(u32, &dyn Fn())>,
) -> Result<FolderMtimeSyncResult, String> {
    // A complete album scan owns folder and file reconciliation for this
    // album. Skip foreground refreshes until it finishes to avoid concurrent
    // writes based on different filesystem snapshots.
    let refresh_tree = folder_id.is_none();
    let unavailable = || {
        if refresh_tree {
            Err("Album scan or removal is already in progress.".to_string())
        } else {
            Ok(FolderMtimeSyncResult::default())
        }
    };
    if album_scan_active(album_id) || album_removal_pending(album_id) {
        return unavailable();
    }
    let gate = FolderSyncWriteGate::new(album_id, expected_library_id, 0);
    // Validate the active library with a short read lock; the lock is not held
    // across directory walking or metadata parsing.
    {
        let _library_guard = crate::t_cmds::FILE_REFRESH_LIBRARY_LOCK
            .try_read()
            .map_err(|_| "Library changed".to_string())?;
        if crate::t_config::current_library_id()? != expected_library_id {
            return Err("Library changed".to_string());
        }
    }

    let relink_protected = gate.with_write(|| Album::relink_is_protected(album_id))?;
    if !refresh_tree && relink_protected {
        return Ok(FolderMtimeSyncResult::default());
    }
    let album = gate.with_write(|| Album::get_album_by_id(album_id))?;
    if !directory_accessible(&album.path) {
        return Err(format!("Album folder is not accessible: {}", album.path));
    }

    let folder_ts = match folder_sync_timestamp_for_path(folder_path) {
        Ok(ts) => ts,
        Err(e) => {
            if !refresh_tree && is_path_not_found(&e) {
                // Keep missing folders until an explicit parent refresh can
                // reconcile a rename or remove an intentionally deleted path.
                return Ok(FolderMtimeSyncResult::default());
            }
            return Err(e);
        }
    };
    let folder = gate
        .with_write(|| AFolder::fetch(folder_path))?
        .ok_or_else(|| format!("Folder not found: {folder_path}"))?;

    let resolved_folder_id = folder
        .id
        .ok_or_else(|| format!("Folder has no id: {folder_path}"))?;
    if let Some(folder_id) = folder_id.filter(|id| *id != resolved_folder_id) {
        crate::t_log::lap_warn!(
            "sync_single_folder: using DB folder id {resolved_folder_id} for path {folder_path} instead of stale id {folder_id}"
        );
    }
    if folder.album_id != album_id {
        return Err(format!(
            "Folder album_id mismatch: expected {}, found {}",
            album_id, folder.album_id
        ));
    }

    let library_id = crate::t_config::current_library_id().unwrap_or_default();
    let progress_scope = format!("sync:{album_id}:{folder_path}");
    let report_progress = |current: usize, total: usize| {
        crate::t_progress_coalescer::emit(
            app_handle,
            "folder-scan-progress",
            &progress_scope,
            serde_json::json!({
                "libraryId": library_id, "albumId": album_id, "path": folder_path,
                "current": current, "total": total, "running": true,
            }),
            false,
        );
    };
    let mut result = FolderMtimeSyncResult::default();
    let sync = (|| -> Result<(), String> {
        let child_scan = gate.with_write(|| {
            scan_new_child_folders(
                album_id,
                folder_path,
                refresh_tree && !relink_protected,
                &mut result.folder_path_migrations,
            )
        })?;
        result.new_folder_count = u32::try_from(child_scan.folders.len()).unwrap_or(u32::MAX);
        result.deleted_folder_count = child_scan.deleted_folder_count;
        if refresh_tree {
            let mut pending = child_scan.child_paths;
            let mut subfolder_flags = vec![(folder_path.to_string(), child_scan.has_subfolders)];
            let tree_scan = (|| -> Result<(), String> {
                while let Some(path) = pending.pop() {
                    let scan = gate.with_write(|| {
                        scan_new_child_folders(
                            album_id,
                            &path,
                            !relink_protected,
                            &mut result.folder_path_migrations,
                        )
                    })?;
                    result.new_folder_count = result.new_folder_count.saturating_add(u32::try_from(scan.folders.len()).unwrap_or(u32::MAX));
                    result.deleted_folder_count += scan.deleted_folder_count;
                    subfolder_flags.push((path, scan.has_subfolders));
                    pending.extend(scan.child_paths);
                }
                Ok(())
            })();
            let flag_update = gate.with_write(|| {
                FolderSubfolderState::update_subfolder_flags(album_id, &subfolder_flags)
            });
            tree_scan?;
            flag_update?;
        }
        let folder_layout_changed = result.deleted_folder_count > 0 || !result.folder_path_migrations.is_empty()
            || (!refresh_tree && result.new_folder_count > 0);

        let needs_live_photo_reindex = FolderScanState::needs_version(
            resolved_folder_id,
            FolderScanState::LIVE_PHOTO_PAIRING,
            FolderScanState::LIVE_PHOTO_PAIRING_VERSION,
        )?;
        let (cloud_flags_changed, needs_cloud_indexing) =
            if folder_ts == folder.modified_at && !needs_live_photo_reindex {
                gate.with_write(|| AFile::refresh_cloud_state(resolved_folder_id, folder_path))?
            } else {
                (false, false)
            };
        let scan_failed = FolderScanState::directory_scan_failed(resolved_folder_id)?;
        let needs_file_sync = refresh_tree || scan_failed.is_none() || folder_ts != folder.modified_at
            || needs_live_photo_reindex || needs_cloud_indexing
            || (scan_failed != Some(true) && folder_files_changed(&album, resolved_folder_id, folder_path, false)?);
        let failed_file_count = if needs_file_sync {
            let outcome = sync_folder_direct_files(
                resolved_folder_id,
                album_id,
                folder_path,
                FolderSyncOptions {
                    full_live_photo_reindex: needs_live_photo_reindex, explicit_refresh: refresh_tree,
                    interactive: true,
                    expected_library_id: Some(expected_library_id),
                    on_first_batch, on_progress: Some(&report_progress), ..Default::default()
                },
            )?;
            gate.with_write(|| FolderScanState::save_counts([(resolved_folder_id, &outcome.counts)]))?;
            result.new_file_count = outcome.new_file_count;
            result.updated_file_count = outcome.updated_file_count;
            result.deleted_file_count = outcome.deleted_file_count;
            result.rename_count = outcome.rename_count;
            for task in outcome.tasks {
                schedule_synced_file_processing(app_handle.clone(), task);
            }
            outcome.failed_file_count
        } else {
            0
        };
        let raw_pairing_changed = gate
            .with_write(|| reconcile_raw_pairs_in_folder(resolved_folder_id, group_raw_jpeg_pairs))?
            > 0;
        if refresh_tree && failed_file_count > 0 {
            return Err(format!("Failed to synchronize {failed_file_count} file(s)"));
        }
        if failed_file_count == 0 {
            // Persist the scanned mtime after a clean sync. Otherwise a
            // single-folder foreground refresh leaves modified_at stale, and the
            // startup background mtime sync treats the folder as dirty and
            // scans it again right away, duplicating thumbnail tasks.
            gate.with_write(|| {
                FolderSubfolderState::update_after_scan(album_id, &[FolderSubfolderState {
                    path: folder_path.to_string(),
                    created_at: None,
                    modified_at: folder_ts,
                    inode: None,
                    has_subfolders: child_scan.has_subfolders,
                }])
                .map(|_| ())
            })?;
        }
        result.current_folder_changed = result.new_file_count > 0
            || result.updated_file_count > 0
            || result.deleted_file_count > 0
            || result.rename_count > 0;
        result.dirty_folder_count = u32::from(
            raw_pairing_changed || needs_live_photo_reindex || needs_cloud_indexing || cloud_flags_changed
                || folder_layout_changed || result.new_file_count > 0 || result.updated_file_count > 0
                || result.deleted_file_count > 0 || result.rename_count > 0,
        );
        let _ = app_handle.emit("album-folder-scanned", serde_json::json!({
            "libraryId": crate::t_config::current_library_id().unwrap_or_default(),
            "albumId": album_id,
            "path": folder_path,
            "changed": result.dirty_folder_count > 0,
        }));
        Ok(())
    })();
    crate::t_progress_coalescer::emit(
        app_handle,
        "folder-scan-progress",
        &progress_scope,
        serde_json::json!({
            "libraryId": library_id, "albumId": album_id, "path": folder_path, "running": false,
        }),
        true,
    );
    if let Err(error) = sync {
        if is_folder_sync_abort_error(&error) {
            return Err(error);
        }
        if !refresh_tree {
            return Err(error);
        }
        // A filesystem or DB error can occur after earlier changes were committed.
        // Refresh the affected scope and report the failure in the same response.
        result.dirty_folder_count = 1;
        result.current_folder_changed = result.current_folder_changed
            || result.new_file_count > 0
            || result.updated_file_count > 0
            || result.deleted_file_count > 0
            || result.rename_count > 0;
        result.refresh_error = Some(error);
    }
    Ok(result)
}

fn should_process_synced_file(file: &AFile, file_type: i64, threshold: i64) -> bool {
    if file.cloud_only || !file.album_visible || dimensions_excluded(file_type, file.width.unwrap_or(0), file.height.unwrap_or(0), threshold) { return false; }
    if !file.has_thumbnail.unwrap_or(false) {
        return true;
    }
    matches!(file_type, 1 | 3) && !file.has_embedding.unwrap_or(false)
}

#[cfg(test)]
mod folder_refresh_tests {
    use super::*;
    use crate::t_sqlite::{open_conn, TEST_DB_PATH};

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            TEST_DB_PATH.with(|path| path.replace(None));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn background_sync_yields_to_recent_or_active_foreground_work() {
        let now = Instant::now();
        assert!(background_sync_should_yield(now, now, 0));
        assert!(background_sync_should_yield(
            now - Duration::from_millis(200),
            now,
            0
        ));
        assert!(background_sync_should_yield(
            now - Duration::from_secs(10),
            now,
            1
        ));
        assert!(!background_sync_should_yield(
            now - Duration::from_secs(10),
            now,
            0
        ));
        // Even when yielding, the function is a pure decision: it never
        // cancels the scan (callers merely sleep and continue).
        assert!(background_sync_should_yield(now, now, 3));
    }

    #[test]
    fn first_batch_is_emitted_once_only_for_an_initially_empty_directory() {
        use crate::t_sqlite::scan_test_support::Catalog;
        let fixture = Catalog::new();
        let (album, folder) = fixture.album("photos", false);
        for i in 0..5 {
            image::RgbImage::new(4, 4).save(fixture.0.join(format!("photos/{i}.png"))).unwrap();
        }
        let calls = std::cell::Cell::new(0);
        let notify = || calls.set(calls.get() + 1);
        let first = sync_folder_direct_files(folder.id.unwrap(), album.id.unwrap(), &folder.path,
            FolderSyncOptions { on_first_batch: Some((2, &notify)), ..Default::default() }).unwrap();
        assert_eq!(first.new_file_count, 5);
        assert_eq!(calls.get(), 1);
        let second = sync_folder_direct_files(folder.id.unwrap(), album.id.unwrap(), &folder.path,
            FolderSyncOptions { on_first_batch: Some((1, &notify)), ..Default::default() }).unwrap();
        assert_eq!(second.new_file_count, 0);
        assert_eq!(calls.get(), 1);
    }

    #[tokio::test]
    async fn busy_library_work_retries_after_a_writer_releases_the_lock() {
        let lock = std::sync::Arc::new(std::sync::RwLock::new(()));
        let writer_lock = lock.clone();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let _guard = writer_lock.write().unwrap();
            locked_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        });
        locked_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut attempts = 0;
        let result = tokio::time::timeout(Duration::from_secs(2), retry_busy_library_work(|| {
            attempts += 1;
            let result = match lock.try_read() {
                Ok(_) => Ok(LibraryWork::Ready(42)),
                Err(std::sync::TryLockError::WouldBlock) => {
                    if attempts == 1 { release_tx.send(()).unwrap(); }
                    Ok(LibraryWork::Busy)
                }
                Err(error) => Err(error.to_string()),
            };
            std::future::ready(result)
        })).await.unwrap().unwrap();
        writer.join().unwrap();
        assert_eq!(result, 42);
        assert!(attempts >= 2);
    }

    #[tokio::test]
    async fn actual_processing_errors_are_not_automatically_retried() {
        let mut attempts = 0;
        let result: Result<(), String> = retry_busy_library_work(|| {
            attempts += 1;
            std::future::ready(Err("decode failed".to_string()))
        }).await;
        assert_eq!(result.unwrap_err(), "decode failed");
        assert_eq!(attempts, 1);
    }

    #[test]
    fn relink_browsing_preserves_missing_files_and_metadata_after_reopening_catalog() {
        let root =
            Fixture(std::env::temp_dir().join(format!("lap-relink-browse-{}", uuid::Uuid::new_v4())));
        fs::create_dir(&root.0).unwrap();
        let old = root.0.join("offline");
        let target = root.0.join("new");
        fs::create_dir_all(target.join("child")).unwrap();
        fs::write(target.join("child/added.jpg"), b"new").unwrap();
        TEST_DB_PATH
            .with(|path| path.replace(Some(root.0.join("catalog.db").to_str().unwrap().to_owned())));
        {
            let mut conn = open_conn().unwrap();
            conn.execute_batch("PRAGMA foreign_keys=ON;
                CREATE TABLE albums(id INTEGER PRIMARY KEY,path TEXT);
                CREATE TABLE afolders(id INTEGER PRIMARY KEY,album_id INTEGER,path TEXT,name TEXT,inode INTEGER);
                CREATE TABLE afiles(id INTEGER PRIMARY KEY,folder_id INTEGER,name TEXT,rating INTEGER,comments TEXT,inode INTEGER);
                CREATE TABLE tags(file_id INTEGER REFERENCES afiles(id) ON DELETE CASCADE,tag TEXT);
                CREATE TABLE collections(file_id INTEGER REFERENCES afiles(id) ON DELETE CASCADE,name TEXT);
                INSERT INTO afiles VALUES(100,10,'missing.jpg',5,'keep',123);
                INSERT INTO tags VALUES(100,'important');
                INSERT INTO collections VALUES(100,'favorites');").unwrap();
            conn.execute("INSERT INTO albums VALUES(1,?1)", [old.to_str().unwrap()])
                .unwrap();
            conn.execute(
                "INSERT INTO afolders VALUES(10,1,?1,'child',456)",
                [old.join("child").to_str().unwrap()],
            )
            .unwrap();
            Album::apply_relink(
                &mut conn,
                1,
                old.to_str().unwrap(),
                target.to_str().unwrap(),
                &[],
            )
            .unwrap();
        }
        assert!(Album::relink_is_protected(1).unwrap());
        // Both foreground browsing and background direct-file sync use this guarded path.
        for generation in [0, 1] {
            let outcome = sync_folder_direct_files(
                10,
                1,
                target.join("child").to_str().unwrap(),
                FolderSyncOptions { generation, ..Default::default() },
            )
            .unwrap();
            assert_eq!(outcome.deleted_file_count, 0);
            assert_eq!(outcome.new_file_count, 0);
        }
        let conn = open_conn().unwrap();
        let saved: (i64, String, String, String) = conn.query_row(
            "SELECT a.rating,a.comments,t.tag,c.name FROM afiles a JOIN tags t ON t.file_id=a.id JOIN collections c ON c.file_id=a.id WHERE a.id=100",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        ).unwrap();
        assert_eq!(
            saved,
            (5, "keep".into(), "important".into(), "favorites".into())
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM afiles", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        Album::clear_relink_protection(1).unwrap();
        assert!(!Album::relink_is_protected(1).unwrap());
    }

    #[test]
    fn manual_refresh_detects_a_same_name_edit_when_folder_mtime_is_unchanged() {
        let root = Fixture(std::env::temp_dir().join(format!("lap-folder-refresh-{}", uuid::Uuid::new_v4())));
        fs::create_dir(&root.0).unwrap();
        let folder = root.0.join("photos");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("image.jpg");
        fs::write(&file, b"original").unwrap();
        let folder_path = folder.to_str().unwrap();
        let initial_folder_mtime = FileInfo::new(folder_path).unwrap().modified;
        let modified = systemtime_to_timestamp(fs::metadata(&file).unwrap().modified().ok());
        TEST_DB_PATH.with(|path| path.replace(Some(root.0.join("catalog.db").to_str().unwrap().to_string())));
        let conn = open_conn().unwrap();
        conn.execute_batch("CREATE TABLE afiles (folder_id INTEGER, name TEXT, size INTEGER, modified_at INTEGER, last_scan_time INTEGER);").unwrap();
        conn.execute("INSERT INTO afiles VALUES (1, 'image.jpg', 8, ?1, 0)", [modified]).unwrap();
        let album: Album = serde_json::from_value(serde_json::json!({
            "name": "photos", "path": folder_path, "file_types": 7,
            "small_image_filter": 0, "excluded_folders": [],
        })).unwrap();

        assert!(!folder_files_changed(&album, 1, folder_path, true).unwrap());
        fs::write(&file, b"replacement with a different size").unwrap();
        assert_eq!(FileInfo::new(folder_path).unwrap().modified, initial_folder_mtime);
        assert!(!folder_files_changed(&album, 1, folder_path, false).unwrap());
        assert!(folder_files_changed(&album, 1, folder_path, true).unwrap());

        fs::remove_file(&file).unwrap();
        assert!(folder_files_changed(&album, 1, folder_path, true).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn folder_sync_timestamp_uses_ctime_when_mtime_is_older() {
        use std::os::unix::fs::MetadataExt;
        let root = Fixture(std::env::temp_dir().join(format!(
            "lap-folder-ctime-{}",
            uuid::Uuid::new_v4()
        )));
        fs::create_dir(&root.0).unwrap();
        let folder = root.0.join("2026");
        fs::create_dir(&folder).unwrap();

        // Simulate macOS File Provider (OneDrive) where creating a subfolder
        // leaves the parent directory's st_mtime at an older cloud timestamp
        // while st_ctime reflects the local update.
        let old_mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let dir_handle = fs::File::open(&folder).unwrap();
        dir_handle.set_modified(old_mtime).unwrap();

        let meta = fs::metadata(&folder).unwrap();
        let mtime = systemtime_to_timestamp(meta.modified().ok()).unwrap();
        let ctime = meta.ctime();
        assert_eq!(mtime, 1_700_000_000);
        assert!(ctime > mtime);
        assert_eq!(
            folder_sync_timestamp_for_path(folder.to_str().unwrap()).unwrap(),
            Some(ctime)
        );
    }

    #[test]
    fn excluded_replacement_reports_a_change_only_when_dimensions_change() {
        let root = Fixture(std::env::temp_dir().join(format!("lap-folder-exclusion-{}", uuid::Uuid::new_v4())));
        fs::create_dir(&root.0).unwrap();
        let path = root.0.join("image.png");
        image::RgbImage::new(100, 100).save(&path).unwrap();
        TEST_DB_PATH.with(|db| db.replace(Some(root.0.join("catalog.db").to_str().unwrap().to_string())));
        let conn = open_conn().unwrap();
        conn.execute_batch(
            "CREATE TABLE afolders (id INTEGER, album_id INTEGER, path TEXT);
             CREATE TABLE afiles (folder_id INTEGER, name TEXT, width INTEGER, height INTEGER);
             INSERT INTO afiles VALUES (1, 'image.png', 800, 600);",
        ).unwrap();
        conn.execute("INSERT INTO afolders VALUES (1, 1, ?1)", [root.0.to_str().unwrap()]).unwrap();
        let album: Album = serde_json::from_value(serde_json::json!({
            "id": 1, "name": "photos", "path": root.0, "file_types": 7,
            "small_image_filter": 160, "excluded_folders": [],
        })).unwrap();

        assert_eq!(skip_excluded_image(&album, path.to_str().unwrap(), 1).unwrap(), Some(1));
        assert_eq!(skip_excluded_image(&album, path.to_str().unwrap(), 1).unwrap(), Some(0));
    }
}

#[cfg(test)]
enum LibraryWork<T> {
    Busy,
    Ready(T),
}

// Only lock contention retries. Errors and stale-library tasks finish normally.
#[cfg(test)]
async fn retry_busy_library_work<T, F, Fut>(mut attempt: F) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<LibraryWork<T>, String>>,
{
    loop {
        match attempt().await? {
            LibraryWork::Busy => {
                crate::t_scan_timing::record_busy();
                tokio::time::sleep(Duration::from_millis(100)).await
            }
            LibraryWork::Ready(value) => return Ok(value),
        }
    }
}

fn schedule_synced_file_processing(app_handle: tauri::AppHandle, task: SyncedFileTask) {
    // Dispatch only: this runs once per synced file inside a folder-sync loop,
    // so it must not sleep here. Background pacing for FolderSync jobs is
    // applied by the thumbnail worker right before it does any work.
    let job = crate::t_thumb_queue::ThumbnailJob {
        library_id: task.library_id,
        album_id: task.album_id,
        file_id: task.file_id,
        file_path: task.file_path,
        file_type: task.file_type,
        invalidate: task.invalidate_thumbnail,
        priority: crate::t_thumb_queue::ThumbPriority::FolderSync,
        kind: crate::t_thumb_queue::ThumbnailJobKind::FolderSync {
            orientation: task.orientation,
        },
    };
    if let crate::t_thumb_queue::EnqueueResult::Full(job) =
        crate::t_thumb_queue::enqueue(&app_handle, job)
    {
        if let Err(error) = crate::t_thumb_queue::persist_backlog(&[job]) {
            crate::t_log::lap_warn!("Failed to persist thumbnail backfill job: {error}");
        }
    }
}

fn dimensions_excluded(file_type: i64, width: u32, height: u32, threshold: i64) -> bool {
    let threshold = u32::try_from(threshold).unwrap_or(0);
    matches!(threshold, 160 | 320 | 640) && matches!(file_type, 1 | 3)
        && width > 0 && height > 0 && width < threshold && height < threshold
}

#[derive(Clone)]
struct CachedFilterDimensions {
    size: u64,
    modified: SystemTime,
    dimensions: Option<(u32, u32)>,
}

#[derive(Default)]
struct FilterDimensionsCache {
    entries: HashMap<Arc<str>, CachedFilterDimensions>,
    order: VecDeque<Arc<str>>,
    bytes: usize,
}

static FILTER_DIMENSIONS_CACHE: Lazy<Mutex<FilterDimensionsCache>> =
    Lazy::new(|| Mutex::new(FilterDimensionsCache::default()));

/// Reuse header reads between previews, pre-counting and indexing. File size and
/// modification time invalidate changed files; the FIFO cache has a 32 MiB budget.
fn filter_image_dimensions(path: &str, file_type: i64) -> Option<(u32, u32)> {
    let metadata = fs::metadata(path).ok()?;
    // Measuring an online-only image would download it; the stored dimensions
    // apply instead (index_single_file and should_process_synced_file).
    if is_cloud_only(&metadata) {
        return None;
    }
    let modified = metadata.modified().ok()?;
    if let Ok(cache) = FILTER_DIMENSIONS_CACHE.lock() {
        if let Some(entry) = cache.entries.get(path) {
            if entry.size == metadata.len() && entry.modified == modified {
                return entry.dimensions;
            }
        }
    }
    // Never hold the cache mutex during disk reads or external metadata probes.
    let dimensions = if file_type == 3 {
        crate::t_image::get_raw_dimensions(path)
    } else {
        crate::t_image::get_image_dimensions(path)
    }.ok();
    if let Ok(mut cache) = FILTER_DIMENSIONS_CACHE.lock() {
        let key: Arc<str> = Arc::from(path);
        if !cache.entries.contains_key(path) {
            cache.bytes += path.len() + 192;
            cache.order.push_back(key.clone());
        }
        cache.entries.insert(key, CachedFilterDimensions { size: metadata.len(), modified, dimensions });
        while cache.bytes > 32 * 1024 * 1024 {
            let Some(oldest) = cache.order.pop_front() else { break; };
            cache.entries.remove(&oldest);
            cache.bytes = cache.bytes.saturating_sub(oldest.len() + 192);
        }
    }
    dimensions
}

/// Unknown dimensions fail open, and video is never excluded by image dimensions.
fn excluded_image_dimensions(path: &str, file_type: i64, threshold: i64) -> Option<(u32, u32)> {
    if !matches!(threshold, 160 | 320 | 640) || !matches!(file_type, 1 | 3) {
        return None;
    }
    let dimensions = filter_image_dimensions(path, file_type)?;
    let (width, height) = dimensions;
    dimensions_excluded(file_type, width, height, threshold).then_some(dimensions)
}

fn skip_excluded_image(album: &Album, path: &str, file_type: i64) -> Result<Option<u32>, String> {
    if let Some((width, height)) = excluded_image_dimensions(path, file_type, album.small_image_filter) {
        // Do not insert new excluded files. For previously indexed files, retain
        // ratings/tags and update dimensions so the query exclusion stays accurate.
        let updated = AFile::retain_excluded_image(album.id.ok_or("Album has no id")?, path, width, height)?;
        return Ok(Some(u32::try_from(updated).unwrap_or(u32::MAX)));
    }
    Ok(None)
}

/// Get folder, media, and scan candidate totals (including all sub-folders).
pub fn count_folder_files(path: &str) -> (u64, u64, u64, u64, u64, u64, u64) {
    count_folder_files_filtered(path, 7, &[], 0)
}

pub fn count_folder_files_filtered(path: &str, file_types: i64, excluded_folders: &[String], small_image_filter: i64) -> (u64, u64, u64, u64, u64, u64, u64) {
    count_folder_files_cancellable(path, file_types, excluded_folders, small_image_filter, || false).unwrap_or_default()
}

fn count_folder_files_cancellable(path: &str, file_types: i64, excluded_folders: &[String],
    small_image_filter: i64, is_cancelled: impl Fn() -> bool) -> Option<(u64, u64, u64, u64, u64, u64, u64)> {
    // Opening the album editor asks for the same counts repeatedly, and each call
    // used to re-walk the whole tree (a second or two on a 150k-file library).
    // Cache the answer for a few seconds; the directory mtime is part of the key,
    // so any real change invalidates it immediately.
    let cache_key = (
        path.to_string(),
        file_types,
        excluded_folders.join("\u{1}"),
        small_image_filter,
        std::fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs()),
    );
    if let Some(fresh) = folder_count_cache_get(&cache_key) {
        return Some(fresh);
    }

    let mut folder_count = 0;
    let mut image_file_count = 0;
    let mut total_image_size = 0;
    let mut video_file_count = 0;
    let mut total_video_size = 0;
    let mut scan_file_count = 0;
    let mut total_scan_size = 0;

    // Use WalkDir to iterate over directory entries
    for entry in WalkDir::new(path)
        .into_iter()
        .filter_entry(|entry| is_visible_or_root(entry)
            && !Album::path_is_excluded(Path::new(path), excluded_folders, entry.path()))
        .filter_map(Result::ok)
    {
        if is_cancelled() { return None; }
        let entry_type = entry.file_type();

        if entry_type.is_dir() {
            folder_count += 1;
        } else if entry_type.is_file() {
            // One extension lookup per file: the old code parsed the same path
            // twice and threw the first result away.
            let kind = get_file_type(entry.path().to_str().unwrap_or(""));
            let bit = match kind { Some(1) => 1, Some(2) => 2, Some(3) => 4, _ => 0 };
            if bit != 0 && file_types & bit == 0 { continue; }
            if kind.is_some_and(|kind| excluded_image_dimensions(&entry.path().to_string_lossy(), kind, small_image_filter).is_some()) { continue; }
            let size = entry.metadata().map_or(0, |m| m.len());
            if !is_ignored_scan_sidecar(entry.path()) {
                scan_file_count += 1;
                total_scan_size += size;
            }
            match kind {
                Some(1) | Some(3) => {
                    image_file_count += 1;
                    total_image_size += size;
                }
                Some(2) => {
                    video_file_count += 1;
                    total_video_size += size;
                }
                _ => {}
            }
        }
    }

    if is_cancelled() { return None; }
    let counts = (
        folder_count,
        image_file_count,
        total_image_size,
        video_file_count,
        total_video_size,
        scan_file_count,
        total_scan_size,
    );
    folder_count_cache_put(cache_key, counts);
    Some(counts)
}

type FolderCounts = (u64, u64, u64, u64, u64, u64, u64);
type FolderCountKey = (String, i64, String, i64, u64);

/// Short-lived cache for [`count_folder_files_cancellable`].
static FOLDER_COUNT_CACHE: Lazy<Mutex<std::collections::HashMap<FolderCountKey, (Instant, FolderCounts)>>> =
    Lazy::new(|| Mutex::new(std::collections::HashMap::new()));
const FOLDER_COUNT_TTL: Duration = Duration::from_secs(5);

fn folder_count_cache_get(key: &FolderCountKey) -> Option<FolderCounts> {
    let cache = FOLDER_COUNT_CACHE.lock().ok()?;
    let (stamp, counts) = cache.get(key)?;
    (stamp.elapsed() < FOLDER_COUNT_TTL).then_some(*counts)
}

fn folder_count_cache_put(key: FolderCountKey, counts: FolderCounts) {
    if let Ok(mut cache) = FOLDER_COUNT_CACHE.lock() {
        if cache.len() > 64 {
            cache.clear();
        }
        cache.insert(key, (Instant::now(), counts));
    }
}

fn is_ignored_scan_sidecar(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("xmp" | "aae")
    )
}

/// Get the file extension from a file path
pub fn get_file_extension(file_path: &str) -> Option<String> {
    let path = Path::new(file_path);
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(std::string::ToString::to_string)
}

/// get file type by extension (1: image, 2: video, 3: raw image)
pub fn get_file_type(file_path: &str) -> Option<i64> {
    let ext = Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())?;
    let contains_ext = |exts: &[&str]| exts.iter().any(|item| item.eq_ignore_ascii_case(ext));

    if contains_ext(t_common::NORMAL_IMGS)
        || contains_ext(t_common::FFMPEG_BACKED_IMGS)
        || contains_ext(t_common::AFFINITY_IMGS)
    {
        return Some(1);
    }

    if contains_ext(t_common::VIDEOS) {
        return Some(2);
    }

    if contains_ext(t_common::RAW_IMGS) {
        return Some(3);
    }

    None
}

fn normalize_format_label(label: &str) -> String {
    match label.to_ascii_uppercase().as_str() {
        "JPEG" | "JPE" | "JFIF" => "JPG".to_string(),
        "TIF" => "TIFF".to_string(),
        "MPG" => "MPEG".to_string(),
        "M4V" => "MP4".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn detect_label_from_header(header: &[u8], file_type: i64) -> Option<String> {
    // JPEG
    if header.len() >= 3 && header[0] == 0xFF && header[1] == 0xD8 && header[2] == 0xFF {
        return Some("JPG".to_string());
    }
    // PNG
    if header.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("PNG".to_string());
    }
    // GIF
    if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        return Some("GIF".to_string());
    }
    // BMP
    if header.starts_with(b"BM") {
        return Some("BMP".to_string());
    }
    // RIFF family: WEBP / AVI
    if header.len() >= 12 && &header[0..4] == b"RIFF" {
        if &header[8..12] == b"WEBP" {
            return Some("WEBP".to_string());
        }
        if &header[8..11] == b"AVI" {
            return Some("AVI".to_string());
        }
    }
    // TIFF / DNG
    if header.len() >= 4 {
        let is_tiff = (&header[0..4] == b"II*\0") || (&header[0..4] == b"MM\0*");
        if is_tiff {
            if file_type == 3 {
                return Some("RAW".to_string());
            }
            return Some("TIFF".to_string());
        }
    }
    // JPEG XL codestream
    if header.starts_with(&[0xFF, 0x0A]) {
        return Some("JXL".to_string());
    }
    // JPEG XL container
    if header.len() >= 12
        && header[0..4] == [0x00, 0x00, 0x00, 0x0C]
        && &header[4..8] == b"JXL "
        && header[8..12] == [0x0D, 0x0A, 0x87, 0x0A]
    {
        return Some("JXL".to_string());
    }
    // Matroska / WebM (EBML)
    if header.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some("MKV".to_string());
    }
    // FLV
    if header.starts_with(b"FLV") {
        return Some("FLV".to_string());
    }
    // ASF/WMV
    if header.starts_with(&[
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ]) {
        return Some("ASF".to_string());
    }
    // ISO BMFF family (MP4/MOV/HEIF/AVIF/3GP...)
    if header.len() >= 12 && &header[4..8] == b"ftyp" {
        let brand = String::from_utf8_lossy(&header[8..12]).to_ascii_lowercase();
        if brand.starts_with("3gp") {
            return Some("3GP".to_string());
        }
        if brand == "qt  " || brand == "qt" {
            return Some("MOV".to_string());
        }
        if ["heic", "heix", "hevc", "hevx", "mif1", "msf1", "heif"].contains(&brand.as_str()) {
            return Some("HEIC".to_string());
        }
        if ["avif", "avis"].contains(&brand.as_str()) {
            return Some("AVIF".to_string());
        }
        return Some("MP4".to_string());
    }

    None
}

pub fn detect_file_format_label(file_path: &str, file_type: i64) -> Option<String> {
    if file_type == 3 {
        return Some("RAW".to_string());
    }

    let mut file = fs::File::open(file_path).ok()?;
    let mut header = [0u8; 512];
    let n = file.read(&mut header).ok()?;
    let header = &header[..n];

    if let Some(label) = detect_label_from_header(header, file_type) {
        return Some(normalize_format_label(&label));
    }

    let ext = get_file_extension(file_path)?;
    Some(normalize_format_label(&ext))
}

/// Get the name from a folder or file path
pub fn get_file_name(path: &str) -> String {
    let path = Path::new(path);

    // Extract the file name or last component of the path
    match path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => String::new(), // Return an empty string if there is no valid file name
    }
}

/// Get the full path by joining a folder path and a file name
pub fn get_file_path(path: &str, name: &str) -> String {
    let file_path: PathBuf = Path::new(path).join(name);
    file_path.to_string_lossy().to_string() // Convert PathBuf to String
}

/// Convert to pinyin and zero-pad ALL digit sequences for natural sort order.
/// Every group of digits is padded to 10 digits so "Page_2" < "Page_10".
pub fn natural_sort_key(s: &str) -> String {
    use std::fmt::Write;

    let pinyin: String = s
        .chars()
        .flat_map(|c| match c.to_pinyin() {
            Some(p) => p.plain().chars().collect::<Vec<_>>(),
            None => vec![c],
        })
        .collect();

    let mut result = String::with_capacity(pinyin.len() + 32);
    let mut digits = String::new();

    for c in pinyin.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            if !digits.is_empty() {
                let _ = write!(result, "{digits:0>10}");
                digits.clear();
            }
            result.push(c);
        }
    }
    if !digits.is_empty() {
        let _ = write!(result, "{digits:0>10}");
    }

    result
}

/// Convert a SystemTime to a i64 timestamp (in seconds since UNIX_EPOCH)
pub fn systemtime_to_timestamp(time: Option<SystemTime>) -> Option<i64> {
    match time {
        Some(t) => {
            // Calculate the duration since UNIX_EPOCH
            match t.duration_since(UNIX_EPOCH) {
                Ok(duration) => Some(duration.as_secs() as i64),
                Err(_) => {
                    // pre-1970
                    match UNIX_EPOCH.duration_since(t) {
                        Ok(duration) => Some(-(duration.as_secs() as i64)),
                        Err(_) => None,
                    }
                }
            }
        }
        None => None, // Return None if the input is None
    }
}

/// Convert an EXIF or ISO 8601 date string to a i64 timestamp
pub fn meta_date_to_timestamp(date: &str) -> Option<i64> {
    // Try to parse as ISO 8601 (RFC 3339) first, which video metadata often uses
    if let Ok(datetime) = DateTime::parse_from_rfc3339(date) {
        return Some(datetime.timestamp());
    }

    // QuickTime commonly stores a numeric UTC offset without a colon, such as
    // `2025-12-31T13:36:26+0100`.
    if let Ok(datetime) = DateTime::parse_from_str(date, "%Y-%m-%dT%H:%M:%S%z") {
        return Some(datetime.timestamp());
    }

    // Fallback to EXIF format: YYYY:MM:DD HH:MM:SS
    // Some EXIF dates might use different separators or formats, so we can try to be a bit more robust
    // Standard EXIF is "YYYY:MM:DD HH:MM:SS"
    let parts: Vec<&str> = date.split(' ').collect();
    if parts.len() < 2 {
        return None;
    }

    let date_part = parts[0];
    let time_part = parts[1];

    let date_fields: Vec<&str> = date_part.split(':').collect();
    let time_fields: Vec<&str> = time_part.split(':').collect();

    if date_fields.len() != 3 || time_fields.len() != 3 {
        return None;
    }

    let year = date_fields[0].parse::<i32>().ok()?;
    let month = date_fields[1].parse::<u32>().ok()?;
    let day = date_fields[2].parse::<u32>().ok()?;
    let hour = time_fields[0].parse::<u32>().ok()?;
    let minute = time_fields[1].parse::<u32>().ok()?;
    let second_str = match time_fields[2].split_once('.') {
        Some((sec, frac)) if !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()) => sec,
        Some(_) => return None,
        None => time_fields[2],
    };
    let second = second_str.parse::<u32>().ok()?;

    let dt =
        chrono::NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, second)?;

    // Treat EXIF time as local time (without timezone information),
    // handling DST fall-back (Ambiguous) and spring-forward (None) windows.
    let local_dt = match Local.from_local_datetime(&dt) {
        chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => t,
        chrono::LocalResult::None => Local
            .from_local_datetime(&(dt + chrono::Duration::hours(1)))
            .earliest()?,
    };
    Some(local_dt.timestamp())
}

/// Keep the recording wall clock, matching timezone-free photo EXIF dates.
pub fn metadata_wallclock_date(date: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(date)
        .or_else(|_| DateTime::parse_from_str(date, "%Y-%m-%dT%H:%M:%S%z"))
        .ok()
        .map(|dt| dt.format("%Y:%m:%d %H:%M:%S").to_string())
}

/// EXIF GPS data is often stored in a format that includes degrees, minutes, and seconds (DMS),
/// which requires conversion to decimal format for easier use
#[allow(dead_code)]
pub fn dms_to_decimal(degrees: f64, minutes: f64, seconds: f64, direction: Option<&str>) -> f64 {
    let decimal = degrees + (minutes / 60.0) + (seconds / 3600.0);
    if let Some(dir) = direction {
        if dir == "S" || dir == "W" {
            return -decimal; // Convert to negative if South or West
        }
    }
    decimal
}

#[derive(serde::Serialize, Clone)]
struct ProgressPayload {
    album_id: i64,
    phase: String,
    current: u64,
    discovered: u64,
    processed: u64,
    search_ready: u64,
    total: u64,
    search_total: u64,
    current_size: u64,
    skipped: u64,
    skipped_size: u64,
    failed: u64,
    failed_size: u64,
    scan_total: u64,
    scan_total_size: u64,
}

#[derive(serde::Serialize, Clone)]
struct FinishedPayload {
    album_id: i64,
    phase: String,
    indexed: u64,
    processed: u64,
    search_ready: u64,
    total: u64,
    search_total: u64,
    skipped: u64,
    skipped_size: u64,
    failed: u64,
    failed_size: u64,
    scan_total: u64,
    scan_total_size: u64,
    library_id: String,
    metadata_failed: u64,
}

pub fn file_accessible(path: &str) -> bool {
    // Opening a cloud-only file downloads it; its metadata is enough here.
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && (is_cloud_only(&m) || std::fs::File::open(path).is_ok()))
}

pub fn album_accessible(album_id: i64) -> bool {
    !INACCESSIBLE_ALBUM_IDS.lock().unwrap().ids.contains(&album_id)
}

#[cfg(test)]
pub fn refresh_album_accessibility(album: &mut Album) {
    refresh_album_accessibility_if_current(album, album_accessibility_generation());
}

pub fn refresh_album_accessibility_if_current(album: &mut Album, generation: u64) {
    album.is_accessible = directory_accessible(&album.path);
    if let Some(album_id) = album.id {
        let mut inaccessible = INACCESSIBLE_ALBUM_IDS.lock().unwrap();
        if inaccessible.generation != generation { return; }
        if album.is_accessible {
            inaccessible.ids.remove(&album_id);
        } else {
            inaccessible.ids.insert(album_id);
        }
    }
}

pub fn apply_album_accessibility(album: &mut Album) {
    album.is_accessible = album
        .id
        .is_none_or(|album_id| !INACCESSIBLE_ALBUM_IDS.lock().unwrap().ids.contains(&album_id));
}

pub fn album_accessibility_generation() -> u64 {
    INACCESSIBLE_ALBUM_IDS.lock().unwrap().generation
}

pub fn refresh_all_album_accessibility(albums: &mut [Album]) {
    refresh_all_album_accessibility_if_current(albums, album_accessibility_generation());
}

pub fn refresh_all_album_accessibility_if_current(albums: &mut [Album], generation: u64) {
    let mut inaccessible = HashSet::new();
    for album in albums {
        album.is_accessible = directory_accessible(&album.path);
        if !album.is_accessible {
            if let Some(album_id) = album.id {
                inaccessible.insert(album_id);
            }
        }
    }
    INACCESSIBLE_ALBUM_IDS.lock().unwrap().replace_if_current(generation, inaccessible);
}

pub fn clear_album_accessibility() {
    INACCESSIBLE_ALBUM_IDS.lock().unwrap().clear();
}

pub(crate) fn index_marker_path(library_id: &str, album_id: i64) -> Result<PathBuf, String> {
    let app_dir = crate::t_config::get_app_data_dir()?;
    Ok(app_dir.join(format!("index-recovery-v2-{library_id}-{album_id}")))
}

struct IndexMarker(PathBuf);

static ACTIVE_INDEX_MARKERS: Lazy<Mutex<Option<HashSet<PathBuf>>>> =
    Lazy::new(|| Mutex::new(Some(HashSet::new())));

impl IndexMarker {
    fn start(path: PathBuf) -> std::io::Result<Option<Self>> {
        let mut active = ACTIVE_INDEX_MARKERS.lock().unwrap();
        let Some(paths) = active.as_mut() else { return Ok(None) };
        fs::write(&path, [])?;
        paths.insert(path.clone());
        Ok(Some(Self(path)))
    }

    fn record_file(&self, path: &str) {
        // Opening without create prevents recreating a marker removed by cancel or quit.
        if let Ok(mut file) = fs::OpenOptions::new().write(true).truncate(true).open(&self.0) {
            let _ = std::io::Write::write_all(&mut file, path.as_bytes());
        }
    }
}

impl Drop for IndexMarker {
    fn drop(&mut self) {
        let mut active = ACTIVE_INDEX_MARKERS.lock().unwrap();
        let _ = fs::remove_file(&self.0);
        if let Some(paths) = active.as_mut() {
            paths.remove(&self.0);
        }
    }
}

pub(crate) fn clear_active_index_markers_on_exit() {
    if let Some(paths) = ACTIVE_INDEX_MARKERS.lock().unwrap().take() {
        for path in paths {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Clone, Default)]
struct ProgressSnapshot {
    discovered: u64,
    processed: u64,
    search_ready: u64,
    total: u64,
    search_total: u64,
    current_size: u64,
    skipped: u64,
    skipped_size: u64,
    failed: u64,
    failed_size: u64,
    scan_total: u64,
    scan_total_size: u64,
    /// Streaming scans grow `total` while walking; phase stays "discovering"
    /// until the traversal itself finishes rather than flipping on a partial count.
    scanning: bool,
}

impl ProgressSnapshot {
    fn phase(&self) -> &'static str {
        if self.scanning || self.discovered < self.total {
            "discovering"
        } else {
            "complete"
        }
    }

    fn to_payload(&self, album_id: i64) -> ProgressPayload {
        ProgressPayload {
            album_id,
            phase: self.phase().to_string(),
            current: self.processed,
            discovered: self.discovered,
            processed: self.processed,
            search_ready: self.search_ready,
            total: self.total,
            search_total: self.search_total,
            current_size: self.current_size,
            skipped: self.skipped,
            skipped_size: self.skipped_size,
            failed: self.failed,
            failed_size: self.failed_size,
            scan_total: self.scan_total,
            scan_total_size: self.scan_total_size,
        }
    }
}

struct ProgressTracker {
    album_id: i64,
    app_handle: tauri::AppHandle,
    flush_interval: Duration,
    last_emit_at: Option<Instant>,
    last_phase: String,
    snapshot: ProgressSnapshot,
}

impl ProgressTracker {
    fn new(
        app_handle: &tauri::AppHandle,
        album_id: i64,
        total: u64,
        search_total: u64,
        discovered: u64,
        scan_total: u64,
        scan_total_size: u64,
    ) -> Self {
        let snapshot = ProgressSnapshot {
            discovered,
            processed: 0,
            search_ready: 0,
            total,
            search_total,
            current_size: 0,
            skipped: 0,
            skipped_size: 0,
            failed: 0,
            failed_size: 0,
            scan_total,
            scan_total_size,
            scanning: true,
        };
        Self {
            album_id,
            app_handle: app_handle.clone(),
            flush_interval: Duration::from_millis(150),
            last_emit_at: None,
            last_phase: snapshot.phase().to_string(),
            snapshot,
        }
    }

    fn snapshot(&self) -> ProgressSnapshot {
        self.snapshot.clone()
    }

    fn modify<F>(&mut self, mutator: F)
    where
        F: FnOnce(&mut ProgressSnapshot),
    {
        mutator(&mut self.snapshot);
    }

    fn maybe_emit(&mut self) {
        let now = Instant::now();
        let phase = self.snapshot.phase().to_string();
        let should_emit = self
            .last_emit_at
            .is_none_or(|last| now.duration_since(last) >= self.flush_interval)
            || phase != self.last_phase;

        if should_emit {
            self.emit_now();
        }
    }

    fn emit_now(&mut self) {
        let payload = self.snapshot.to_payload(self.album_id);
        let terminal = self.snapshot.phase() == "complete";
        let value = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
        crate::t_progress_coalescer::emit(
            &self.app_handle,
            "index_progress",
            &format!("index:{}", self.album_id),
            value,
            terminal,
        );
        self.last_emit_at = Some(Instant::now());
        self.last_phase = self.snapshot.phase().to_string();
    }
}

fn with_progress_tracker<T, F>(tracker: &Arc<Mutex<ProgressTracker>>, update: F) -> T
where
    F: FnOnce(&mut ProgressTracker) -> T,
{
    let mut guard = tracker.lock().unwrap();
    update(&mut guard)
}

/// Folder id per (album, parent path) seen during a scan.
///
/// `index_single_file` runs once per file, and every call used to hit the catalog
/// to resolve the same handful of parent folders (one lookup/insert per file).
/// A scan of 150k files therefore issued 150k folder round-trips that always
/// returned the same few dozen ids.
static FOLDER_ID_CACHE: Lazy<Mutex<std::collections::HashMap<(i64, String), i64>>> =
    Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

fn cached_folder_id(album_id: i64, parent_path: &str) -> Option<i64> {
    let key = (album_id, parent_path.to_string());
    if let Some(id) = FOLDER_ID_CACHE
        .lock()
        .ok()
        .and_then(|cache| cache.get(&key).copied())
    {
        return Some(id);
    }
    let folder = crate::t_sqlite::AFolder::add_to_db(album_id, parent_path).ok()?;
    let id = folder.id?;
    if let Ok(mut cache) = FOLDER_ID_CACHE.lock() {
        // Bounded: a library can legitimately have thousands of folders.
        if cache.len() > 8192 {
            cache.clear();
        }
        cache.insert(key, id);
    }
    Some(id)
}

/// Persist the durable resume cursor once per completed directory (and on
/// cancellation/error), avoiding O(files * directories) sidecar rewrites.
fn persist_scan_resume(
    resume_state: &mut crate::t_scan_resume::ScanResumeState,
    resume_path: Option<&PathBuf>,
    completed_dirs: &HashMap<String, i64>,
    pending_dirs: &[(PathBuf, Option<usize>)],
    directory_counts: &HashMap<String, crate::t_sqlite::FolderScanCounts>,
    folder_subfolder_states: &[FolderSubfolderState],
    traversal_errors: bool,
    sync_counts: bool,
    processed_files: u64,
) {
    let Some(path) = resume_path else { return };
    resume_state.processed_files_total = resume_state.processed_files_total.max(processed_files);
    resume_state.completed_dirs = completed_dirs.clone();
    resume_state.pending_dirs = pending_dirs
        .iter()
        .map(|(dir, _)| dir.to_string_lossy().to_string())
        .collect();
    resume_state.traversal_errors = traversal_errors;
    if sync_counts {
        resume_state.directory_counts = directory_counts.clone();
        resume_state.folder_subfolder_states = folder_subfolder_states.to_vec();
    }
    if let Err(error) = resume_state.save_to(path) {
        crate::t_log::lap_warn!("Failed to save scan resume state: {error}");
    }
}

pub async fn index_album_worker(
    app_handle: &tauri::AppHandle,
    cancellation_token: Arc<Mutex<HashMap<i64, bool>>>,
    scan_library_id: String,
    album_id: i64,
    thumbnail_size: u32,
    prefer_embedded_raw_thumbnail: RawDisplayOptions,
    skip_file_path: Option<String>,
    group_raw_jpeg_pairs: bool,
) -> Result<(), String> {
    let _album_scan_guard = tauri::async_runtime::spawn_blocking(move || AlbumScanGuard::acquire(album_id))
        .await.map_err(|error| error.to_string())??;
    let (album, metadata_failures) = crate::t_cmds::with_current_library(&scan_library_id, || {
        let album = Album::get_album_by_id(album_id)?;
        let conn = crate::t_sqlite::open_conn()?;
        Ok((album, crate::metadata::import_count::ScanFailures::start(&conn, album_id)))
    })?;
    let index_marker = {
        let flags = cancellation_token.lock().unwrap();
        if flags.get(&album_id) == Some(&true) {
            None
        } else {
            let path = index_marker_path(&scan_library_id, album_id)?;
            IndexMarker::start(path).unwrap_or_else(|error| {
                crate::t_log::lap_warn!("Failed to record active album scan: {error}");
                None
            })
        }
    };
    let scan_start = std::time::Instant::now();
    // Generate a unique scan time for this session (current timestamp)
    let current_scan_time = Utc::now().timestamp_millis();
    let previous_indexed = album.indexed.unwrap_or(0);
    let previous_total = album.total.unwrap_or(0);
    let resume_state = crate::t_scan_resume::load(&scan_library_id, album_id)
        .filter(|state| state.is_valid_for(&scan_library_id, album_id, &album.path));
    let resume_path = crate::t_scan_resume::state_path(&scan_library_id, album_id).ok();
    let initial_done = resume_state.as_ref().map(|state| {
        let per_file = state.dir_resume.values().map(|dir| dir.processed_files.len() as u64).sum::<u64>();
        per_file.max(state.processed_files_total)
    }).unwrap_or(0);
    if !directory_accessible(&album.path) {
        app_handle
            .emit(
                "index_finished",
                FinishedPayload {
                    library_id: scan_library_id.clone(),
                    metadata_failed: metadata_failures.count(),
                    album_id,
                    phase: "complete".to_string(),
                    indexed: previous_indexed,
                    processed: previous_indexed,
                    search_ready: previous_indexed,
                    total: previous_total,
                    search_total: previous_total,
                    skipped: 0,
                    skipped_size: 0,
                    failed: 1,
                    failed_size: 0,
                    scan_total: previous_total,
                    scan_total_size: 0,
                },
            )
            .map_err(|e| e.to_string())?;
        return Ok(());
    }

    // Unified streaming scan: no separate full-tree pre-count pass. Totals start
    // from the durable resume sidecar (or the previous catalog stats) and grow
    // monotonically as the single directory walk discovers files.
    let (total_files, search_total, scan_total, scan_total_size) = if let Some(state) = &resume_state {
        (state.total_files, state.search_total, state.scan_total, state.scan_total_size)
    } else {
        (
            previous_total.max(initial_done),
            previous_total.max(initial_done),
            previous_total.max(initial_done),
            0,
        )
    };

    // 3. Emit start progress
    let tracker = Arc::new(Mutex::new(ProgressTracker::new(
        app_handle,
        album_id,
        total_files,
        search_total,
        initial_done,
        scan_total,
        scan_total_size,
    )));
    with_progress_tracker(&tracker, |tracker| {
        tracker.modify(|snapshot| {
            snapshot.processed = initial_done;
        });
    });
    with_progress_tracker(&tracker, ProgressTracker::emit_now);

    // Accurate total count is computed on a background thread so the UI shows
    // "added / total" like the original scan, while the main walk starts
    // immediately instead of waiting for the full-tree pre-count.
    let (total_tx, total_rx) = std::sync::mpsc::channel::<(u64, u64)>();
    {
        let count_path = album.path.clone();
        let count_types = album.file_types;
        let count_excludes = album.excluded_folders.clone();
        let count_small = album.small_image_filter;
        let count_cancel = cancellation_token.clone();
        std::thread::Builder::new()
            .name("lap-scan-total".to_string())
            .spawn(move || {
                let counts = count_folder_files_cancellable(
                    &count_path,
                    count_types,
                    &count_excludes,
                    count_small,
                    || count_cancel.lock().map_or(true, |flags| flags.get(&album_id) == Some(&true)),
                );
                if let Some(counts) = counts {
                    let _ = total_tx.send((counts.5, counts.6));
                }
            })
            .ok();
    }
    let mut estimated_total: Option<(u64, u64)> = None;

    // 4. Traverse and index. Each finished directory is checkpointed so an
    // interrupted scan resumes instead of walking the album from the root.
    let mut is_cancelled = false;
    let library_active = || {
        crate::t_config::current_library_id().ok().as_deref() == Some(scan_library_id.as_str())
    };
    let mut traversal_errors = false;
    let mut folder_subfolder_states: Vec<FolderSubfolderState> = resume_state.as_ref()
        .map(|state| state.folder_subfolder_states.clone())
        .unwrap_or_default();
    let mut directory_counts = resume_state.as_ref()
        .map(|state| state.directory_counts.clone())
        .unwrap_or_default();
    let mut completed_dirs = crate::t_sqlite::AlbumScanCheckpoint::load(album_id).unwrap_or_default();
    // The DB checkpoint table is the primary record; the sidecar carries the
    // same map. Only v2+ sidecars may contribute "completed" directories:
    // v1 sidecars were written by the pipeline that dropped videos while
    // still marking folders done, so those directories must be re-enumerated
    // (the incremental snapshot path keeps that cheap). The directory mtime
    // recorded with each entry is re-validated against disk before a skip.
    if let Some(state) = resume_state.as_ref().filter(|state| state.completed_dirs_trusted()) {
        for (path, dir_modified) in &state.completed_dirs {
            completed_dirs.entry(path.clone()).or_insert(*dir_modified);
        }
    }
    let mut pending_dirs: Vec<(PathBuf, Option<usize>)> = if let Some(state) = &resume_state {
        state.pending_dirs.iter().map(|path| {
            let parent = Path::new(path).parent().and_then(|parent| {
                folder_subfolder_states
                    .iter()
                    .position(|item| item.path == parent.to_string_lossy().as_ref())
            });
            (PathBuf::from(path), parent)
        }).collect()
    } else {
        vec![(PathBuf::from(&album.path), None)]
    };
    let mut resume_state = resume_state.unwrap_or_else(|| {
        crate::t_scan_resume::ScanResumeState::new(
            &scan_library_id,
            album_id,
            &album.path,
            total_files,
            search_total,
            scan_total,
            scan_total_size,
            completed_dirs.clone(),
            current_scan_time,
        )
    });
    resume_state.completed_dirs = completed_dirs.clone();
    resume_state.traversal_errors = traversal_errors;
    let mut backlog_jobs: Vec<crate::t_thumb_queue::ThumbnailJob> = Vec::new();
    while let Some((directory, parent_index)) = pending_dirs.pop() {
        if estimated_total.is_none() {
            if let Ok((count, bytes)) = total_rx.try_recv() {
                estimated_total = Some((count, bytes));
                with_progress_tracker(&tracker, |tracker| {
                    tracker.modify(|snapshot| {
                        snapshot.total = snapshot.total.max(count);
                        snapshot.search_total = snapshot.search_total.max(count);
                        snapshot.scan_total = snapshot.scan_total.max(count);
                        snapshot.scan_total_size = snapshot.scan_total_size.max(bytes);
                    });
                });
                resume_state.total_files = resume_state.total_files.max(count);
                resume_state.search_total = resume_state.search_total.max(count);
                resume_state.scan_total = resume_state.scan_total.max(count);
                resume_state.scan_total_size = resume_state.scan_total_size.max(bytes);
            }
        }
        if cancellation_token.lock().map_or(true, |flags| flags.get(&album_id) == Some(&true))
            || !library_active()
        {
            println!("Indexing cancelled for album {album_id}");
            is_cancelled = true;
            break;
        }
        let directory_path = directory.to_string_lossy().to_string();
        let metadata = fs::metadata(&directory).ok();
        let modified_at = metadata
            .as_ref()
            .and_then(|metadata| systemtime_to_timestamp(metadata.modified().ok()));
        let created_at = metadata
            .as_ref()
            .and_then(|metadata| systemtime_to_timestamp(metadata.created().ok()));
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            metadata
                .as_ref()
                .map(|metadata| metadata.ino() as i64)
                .filter(|inode| *inode != 0)
        };
        #[cfg(windows)]
        let inode = FileInfo::new(&directory_path)
            .ok()
            .map(|info| info.inode as i64)
            .filter(|inode| *inode != 0);
        if let Err(error) = crate::t_cmds::with_current_library(&scan_library_id, || {
            AFolder::migrate_path_by_inode(album_id, &directory_path, inode)
        }) {
            crate::t_log::lap_warn!("Failed to migrate folder path for album {album_id}: {error}");
        }
        let directory_index = folder_subfolder_states.len();
        if let Some(parent) = parent_index.and_then(|index| folder_subfolder_states.get_mut(index)) {
            parent.has_subfolders = true;
        }
        folder_subfolder_states.push(FolderSubfolderState {
            path: directory_path.clone(),
            created_at,
            modified_at,
            inode,
            has_subfolders: false,
        });
        let dir_modified = modified_at.unwrap_or(0);
        let already_completed = completed_dirs
            .get(&directory_path)
            .is_some_and(|saved| *saved == dir_modified);
        directory_counts.entry(directory_path.clone()).or_default();
        if already_completed {
            if let Err(error) = crate::t_sqlite::AlbumScanCheckpoint::touch_folder_files(
                album_id,
                &directory_path,
                current_scan_time,
            ) {
                crate::t_log::lap_warn!("Failed to keep scanned files in album {album_id}: {error}");
            }
            // Completed directories are not re-enumerated; recover their stored
            // catalog totals with one folder-level aggregate so scan progress
            // and total size stay accurate on incremental scans.
            if let Ok((file_count, size_sum)) =
                crate::t_cmds::with_current_library(&scan_library_id, || {
                    let conn = crate::t_sqlite::open_conn()?;
                    let folder_id = cached_folder_id(album_id, &directory_path);
                    match folder_id {
                        Some(fid) => conn.query_row(
                            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM afiles WHERE folder_id = ?1",
                            [fid],
                            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                        ).map_err(|e| e.to_string()),
                        None => Ok((0, 0)),
                    }
                })
            {
                let saved = directory_counts.get(&directory_path).cloned().unwrap_or_default();
                with_progress_tracker(&tracker, |tracker| {
                    tracker.modify(|snapshot| {
                        let files = u64::try_from(file_count.max(0)).unwrap_or(u64::MAX);
                        snapshot.discovered += files;
                        snapshot.processed += files;
                        snapshot.current_size += u64::try_from(size_sum.max(0)).unwrap_or(u64::MAX)
                            + saved.skipped_size
                            + saved.failed_size;
                        snapshot.skipped += saved.skipped_count;
                        snapshot.skipped_size += saved.skipped_size;
                        snapshot.failed += saved.failed_count;
                        snapshot.failed_size += saved.failed_size;
                    });
                    tracker.maybe_emit();
                });
            }
        }
        // A completed directory is never enumerated again: its child
        // directories come from the durable sidecar (or from checkpoints for
        // legacy sidecars), so incremental scans only read new/changed folders.
        let mut child_dirs: Vec<PathBuf> = Vec::new();
        if already_completed {
            let mut children = resume_state
                .subdirs(&directory_path)
                .iter()
                .map(PathBuf::from)
                .collect::<Vec<_>>();
            if children.is_empty() {
                // Legacy directory-level checkpoints have no persisted subdir
                // list. Rediscover only child directories that already carry
                // their own checkpoint so their files stay marked seen.
                if let Ok(legacy_entries) = fs::read_dir(&directory) {
                    for legacy_entry in legacy_entries.flatten() {
                        let path = legacy_entry.path();
                        if legacy_entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
                            && !is_fs_entry_hidden(&legacy_entry)
                            && !is_own_cache_directory(&path)
                            && !album.excludes_path(&path)
                            && completed_dirs.contains_key(&path.to_string_lossy().to_string())
                        {
                            children.push(path);
                        }
                    }
                }
            }
            child_dirs = children;
        }
        // Unified directory pipeline: one WalkDir pass discovers child folders,
        // reuses one snapshot query, parses new files in a bounded worker pool,
        // and commits catalog rows in 250-row transactions. No separate full-tree
        // pre-count and no per-file autocommit writes.
        let observed_children = std::cell::RefCell::new(Vec::<PathBuf>::new());
        if !already_completed {
            let base_processed = with_progress_tracker(&tracker, |tracker| tracker.snapshot().processed);
            let cancel_flag = || {
                cancellation_token
                    .lock()
                    .map_or(true, |flags| flags.get(&album_id) == Some(&true))
                    || !library_active()
            };
            let on_progress = |current: usize, _: usize| {
                with_progress_tracker(&tracker, |tracker| {
                    tracker.modify(|snapshot| {
                        // `current` is the enumeration cursor, not committed files;
                        // only advance discovered so progress never moves backwards.
                        let seen = base_processed.saturating_add(current as u64);
                        snapshot.discovered = snapshot.discovered.max(seen);
                        snapshot.total = snapshot.total.max(snapshot.discovered);
                    });
                    tracker.maybe_emit();
                });
            };
            let observe_child = |child: PathBuf| observed_children.borrow_mut().push(child);
            let marker_last = std::cell::Cell::new(Instant::now() - Duration::from_millis(100));
            let observe_file = |path: &str| {
                if let Some(marker) = &index_marker
                    && marker_last.get().elapsed() >= Duration::from_millis(50)
                {
                    marker.record_file(path);
                    marker_last.set(Instant::now());
                }
            };
            let folder_id = crate::t_cmds::with_current_library(&scan_library_id, || {
                Ok(cached_folder_id(album_id, &directory_path))
            })
            .ok()
            .flatten();
            let Some(folder_id) = folder_id else {
                traversal_errors = true;
                let counts = directory_counts.entry(directory_path.clone()).or_default();
                counts.failed_count += 1;
                with_progress_tracker(&tracker, |tracker| {
                    tracker.modify(|snapshot| { snapshot.failed += 1; });
                    tracker.maybe_emit();
                });
                continue;
            };
            let outcome = crate::t_cmds::with_current_library(&scan_library_id, || {
                sync_folder_direct_files(
                    folder_id,
                    album_id,
                    &directory_path,
                    FolderSyncOptions {
                        generation: 0,
                        explicit_refresh: true,
                        interactive: true,
                        expected_library_id: Some(&scan_library_id),
                        on_progress: Some(&on_progress),
                        cancel: Some(&cancel_flag),
                        skip_file_path: skip_file_path.as_deref(),
                        on_child_dir: Some(&observe_child),
                        on_file_attempt: Some(&observe_file),
                        ..Default::default()
                    },
                )
            });
            match outcome {
                Ok(outcome) => {
                    let counts = directory_counts.entry(directory_path.clone()).or_default();
                    counts.skipped_count += outcome.counts.skipped_count;
                    counts.skipped_size += outcome.counts.skipped_size;
                    counts.failed_count += outcome.counts.failed_count;
                    counts.failed_size += outcome.counts.failed_size;
                    let processed_here = u64::from(
                        outcome.new_file_count
                            + outcome.updated_file_count
                            + outcome.rename_count
                            + outcome.unchanged_file_count,
                    );
                    with_progress_tracker(&tracker, |tracker| {
                        tracker.modify(|snapshot| {
                            snapshot.discovered += processed_here;
                            snapshot.processed = base_processed.saturating_add(processed_here);
                            snapshot.skipped += outcome.counts.skipped_count;
                            snapshot.skipped_size += outcome.counts.skipped_size;
                            snapshot.failed += outcome.counts.failed_count;
                            snapshot.failed_size += outcome.counts.failed_size;
                            snapshot.total = snapshot.total.max(
                                snapshot.processed + snapshot.skipped + snapshot.failed,
                            );
                            snapshot.search_total = snapshot.search_total.max(snapshot.total);
                            snapshot.scan_total = snapshot.scan_total.max(
                                snapshot.discovered + snapshot.skipped + snapshot.failed,
                            );
                            snapshot.scan_total_size = snapshot.scan_total_size.max(
                                snapshot.current_size + snapshot.skipped_size + snapshot.failed_size,
                            );
                        });
                        tracker.maybe_emit();
                    });
                    for task in outcome.tasks {
                        let job = crate::t_thumb_queue::ThumbnailJob {
                            library_id: task.library_id,
                            album_id: task.album_id,
                            file_id: task.file_id,
                            file_path: task.file_path,
                            file_type: task.file_type,
                            invalidate: task.invalidate_thumbnail,
                            priority: crate::t_thumb_queue::ThumbPriority::FolderSync,
                            kind: crate::t_thumb_queue::ThumbnailJobKind::ScanThumbnail {
                                thumbnail_size,
                                options: prefer_embedded_raw_thumbnail,
                            },
                        };
                        if let crate::t_thumb_queue::EnqueueResult::Full(job) =
                            crate::t_thumb_queue::enqueue(app_handle, job)
                        {
                            backlog_jobs.push(job);
                            if backlog_jobs.len() >= 512 {
                                if let Err(error) =
                                    crate::t_thumb_queue::persist_backlog(&backlog_jobs)
                                {
                                    crate::t_log::lap_warn!(
                                        "Failed to persist thumbnail backfill queue: {error}"
                                    );
                                }
                                backlog_jobs.clear();
                            }
                        }
                    }
                    if cancel_flag() {
                        println!("Indexing cancelled for album {album_id}");
                        is_cancelled = true;
                    }
                }
                Err(error) => {
                    if is_folder_sync_abort_error(&error) {
                        println!("Indexing cancelled for album {album_id}: {error}");
                        is_cancelled = true;
                    } else {
                        traversal_errors = true;
                        let counts = directory_counts.entry(directory_path.clone()).or_default();
                        counts.failed_count += 1;
                        with_progress_tracker(&tracker, |tracker| {
                            tracker.modify(|snapshot| { snapshot.failed += 1; });
                            tracker.maybe_emit();
                        });
                        crate::t_log::lap_warn!(
                            "Album directory sync failed for {directory_path}: {error}"
                        );
                    }
                }
            }
            if is_cancelled {
                break;
            }
        }
        if is_cancelled {
            break;
        }
        child_dirs.extend(observed_children.into_inner());
        let child_paths = child_dirs
            .iter()
            .map(|dir| dir.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        for child in child_dirs {
            pending_dirs.push((child, Some(directory_index)));
        }
        if !already_completed {
            resume_state.mark_subdirs(&directory_path, child_paths);
            match crate::t_sqlite::AlbumScanCheckpoint::mark(album_id, &directory_path, dir_modified) {
                Ok(()) => {
                    completed_dirs.insert(directory_path, dir_modified);
                }
                Err(error) => {
                    crate::t_log::lap_warn!("Failed to save scan checkpoint for album {album_id}: {error}");
                }
            }
        }
        let processed_so_far = with_progress_tracker(&tracker, |tracker| tracker.snapshot().processed);
        persist_scan_resume(
            &mut resume_state,
            resume_path.as_ref(),
            &completed_dirs,
            &pending_dirs,
            &directory_counts,
            &folder_subfolder_states,
            traversal_errors,
            true,
            processed_so_far,
        );
    }

    if !backlog_jobs.is_empty() {
        if let Err(error) = crate::t_thumb_queue::persist_backlog(&backlog_jobs) {
            crate::t_log::lap_warn!("Failed to persist thumbnail backfill queue: {error}");
        }
        backlog_jobs.clear();
    }

    with_progress_tracker(&tracker, |tracker| {
        tracker.modify(|snapshot| {
            snapshot.scanning = false;
            snapshot.total = snapshot.processed + snapshot.skipped + snapshot.failed;
            snapshot.discovered = snapshot.total;
            snapshot.search_total = snapshot.total;
            snapshot.scan_total = snapshot.total;
            snapshot.scan_total_size =
                snapshot.current_size + snapshot.skipped_size + snapshot.failed_size;
        });
    });
    with_progress_tracker(&tracker, ProgressTracker::emit_now);
    let mut final_snapshot = with_progress_tracker(&tracker, |tracker| tracker.snapshot());
    resume_state.total_files = final_snapshot.total;
    resume_state.search_total = final_snapshot.search_total;
    resume_state.scan_total = final_snapshot.scan_total;
    resume_state.scan_total_size = final_snapshot.scan_total_size;
    let scan_failed = !directory_accessible(&album.path);
    is_cancelled |= cancellation_token
        .lock()
        .map_or(true, |flags| flags.get(&album_id) == Some(&true));
    let scan_complete = !is_cancelled && !scan_failed;
    // Keep both checkpoints on cancellation or partial traversal errors so the
    // next explicit scan resumes from the exact next file instead of restarting.
    if !scan_complete || traversal_errors {
        resume_state.phase = final_snapshot.phase().to_string();
        persist_scan_resume(
            &mut resume_state,
            resume_path.as_ref(),
            &completed_dirs,
            &pending_dirs,
            &directory_counts,
            &folder_subfolder_states,
            traversal_errors,
            true,
            final_snapshot.processed,
        );
    }
    let (merged_count, _merged_size) = crate::t_cmds::with_current_library(
        &scan_library_id,
        || -> Result<(u64, u64), String> {
            if scan_complete {
                let _ = Album::update_progress(album_id, final_snapshot.processed, final_snapshot.total);
            } else if scan_failed {
                final_snapshot.failed += 1;
                let _ = Album::update_progress(album_id, previous_indexed, previous_total);
            }

            // Delete files that are in DB but not in file system (Mark-and-Sweep)
            if scan_complete {
                if !traversal_errors {
                    if let Err(error) = crate::t_sqlite::AlbumScanCheckpoint::clear(album_id) {
                        crate::t_log::lap_warn!("Failed to clear scan checkpoint for album {album_id}: {error}");
                    }
                    crate::t_scan_resume::clear(&scan_library_id, album_id);
                }
                if let Err(error) = AFolder::ensure_subfolder_states(album_id, &folder_subfolder_states) {
                    crate::t_log::lap_warn!(
                        "Failed to persist folder subfolder states for album {album_id}: {error}"
                    );
                }
                if traversal_errors {
                    // An unreadable directory was not traversed: keep its folders/files
                    // so a transient permission or I/O error cannot delete catalog rows.
                    println!("Skipping stale-record cleanup for album {album_id}: traversal errors");
                } else if let Err(error) = AFolder::delete_unseen_in_album(
                    album_id,
                    &folder_subfolder_states,
                ) {
                    crate::t_log::lap_warn!("Failed to remove stale folders from album {album_id}: {error}");
                }

                let folders = AFolder::get_in_album(album_id)?;
                if let Err(error) = FolderScanState::save_counts(folders.iter()
                    .filter_map(|folder| Some((folder.id?, directory_counts.get(&folder.path)?)))) {
                    crate::t_log::lap_warn!("Failed to save directory scan counts for album {album_id}: {error}");
                }

                if !traversal_errors {
                    println!("Cleaning up removed files from DB for album {album_id}");
                    let deleted_count = AFile::delete_unseen_in_album(album_id, current_scan_time).unwrap_or(0);
                    if deleted_count > 0 {
                        println!("Deleted {deleted_count} stale records from DB.");
                    }
                }

                if let Err(error) = pair_live_photos_after_album_index(album_id) {
                    crate::t_log::lap_warn!(
                        "Failed to pair Live Photos after indexing album {album_id}: {error}"
                    );
                }
                if let Err(error) = reconcile_raw_jpeg_pairs_after_album_index(
                    album_id,
                    group_raw_jpeg_pairs,
                ) {
                    crate::t_log::lap_warn!(
                        "Failed to pair RAW+JPEG files after indexing album {album_id}: {error}"
                    );
                }
            }

            let (merged_count, merged_size) = if scan_complete {
                Album::merged_file_stats_in_album(album_id).unwrap_or((0, 0))
            } else {
                (0, 0)
            };

            if scan_complete {
                // Only a successful explicit full scan restores automatic reconciliation.
                if final_snapshot.failed == 0 && metadata_failures.count() == 0 {
                    if let Err(error) = Album::clear_relink_protection(album_id) {
                        crate::t_log::lap_warn!("Failed to clear Relink protection for album {album_id}: {error}");
                    }
                }
                // Update last scan time only after a complete filesystem traversal.
                let _ = Album::update_last_scan_time(album_id, current_scan_time);
                let _ = Album::update_last_scan_results(
                    album_id,
                    final_snapshot.skipped,
                    final_snapshot.skipped_size,
                    final_snapshot.failed,
                    final_snapshot.failed_size,
                    merged_count,
                    merged_size,
                );

                // Recount only after a complete traversal so an offline disk cannot
                // replace the existing album totals with a partial result.
                let _ = Album::recount_album(album_id);
            }

            // Record the final indexed count after recounting the visible files.
            if scan_complete {
                if let Ok(album) = Album::get_album_by_id(album_id) {
                    let total = album.total.unwrap_or(0);
                    let _ = Album::update_progress(album_id, total, total);
                }
            }

            // 5. Set album cover if needed (must happen before index_finished event)
            // so frontend refresh gets the latest cover_file_id immediately.
            if scan_complete {
                let _ = Album::auto_set_cover(album_id);
            }
            Ok((merged_count, merged_size))
        },
    )
    .unwrap_or((0, 0));

    // Summary log
    let elapsed = scan_start.elapsed().as_secs_f64();
    println!(
        "[scan] album={} folder='{}' files={} skipped={} merged={} failed={} time={:.1}s",
        album_id,
        album.path,
        final_snapshot.processed,
        final_snapshot.skipped,
        merged_count,
        final_snapshot.failed,
        elapsed
    );

    // 6. Emit finished
    app_handle
        .emit(
            "index_finished",
            FinishedPayload {
                library_id: scan_library_id,
                metadata_failed: metadata_failures.count(),
                album_id,
                phase: if scan_complete {
                    "complete".to_string()
                } else {
                    final_snapshot.phase().to_string()
                },
                indexed: if scan_failed {
                    previous_indexed
                } else {
                    final_snapshot.processed
                },
                processed: if scan_failed {
                    previous_indexed
                } else {
                    final_snapshot.processed
                },
                search_ready: final_snapshot.search_ready,
                total: if scan_failed {
                    previous_total
                } else {
                    final_snapshot.total
                },
                search_total: final_snapshot.search_total,
                skipped: final_snapshot.skipped,
                skipped_size: final_snapshot.skipped_size,
                failed: final_snapshot.failed,
                failed_size: final_snapshot.failed_size,
                scan_total: final_snapshot.scan_total,
                scan_total_size: final_snapshot.scan_total_size,
            },
        )
        .map_err(|e| e.to_string())?;

    Ok(())
}

// --- Explicit numeric conversions -------------------------------------------
// The image pipelines turn floats into pixels and counters into SQLite integers
// in many places. These helpers spell the saturation rule out once, so a call
// site reads as an intent instead of a bare cast.

/// `f32` → `u32` for pixel geometry: NaN/±inf/negatives saturate to 0, values
/// above `u32::MAX` saturate to `u32::MAX`, the rest truncate like `as u32`.
pub(crate) fn px_u32(value: f32) -> u32 {
    // Clamped to the representable pixel range first, so the cast saturates.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pixels = value.clamp(0.0, u32::MAX as f32) as u32;
    pixels
}

/// `f64` variant of [`px_u32`], for geometry computed in double precision.
pub(crate) fn px_u32_f64(value: f64) -> u32 {
    // Clamped to the representable pixel range first, so the cast saturates.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pixels = value.clamp(0.0, u32::MAX as f64) as u32;
    pixels
}

/// `f32` → `u8` channel value: NaN/negatives saturate to 0, values above 255
/// saturate to 255, the rest truncate like `as u8`.
pub(crate) fn px_u8(value: f32) -> u8 {
    // Clamped to the representable channel range first, so the cast saturates.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let channel = value.clamp(0.0, 255.0) as u8;
    channel
}

/// `f32` → `i64` for canvas offsets (a photo may be drawn partly off the page):
/// callers pass whole pixels, out-of-range inputs saturate like `as i64`.
pub(crate) fn px_i64(value: f32) -> i64 {
    // Whole pixels already; the cast only truncates what the caller rounded.
    #[allow(clippy::cast_possible_truncation)]
    let offset = value as i64;
    offset
}

/// `u64` → `i64` for SQLite INTEGER columns (byte counts, timestamps).
pub(crate) fn sql_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// `usize` → `i64` for SQLite INTEGER columns (sizes, offsets).
pub(crate) fn sql_i64_usize(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// `usize` → `u32` for lengths and dimensions: saturates instead of truncating.
pub(crate) fn sql_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// `u128` → `u64` for nanosecond timings: saturates instead of truncating.
pub(crate) fn nanos_u64(value: u128) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod album_scan_filter_tests {
    use super::*;

    #[test]
    fn album_filters_probe_pixels_before_indexing_and_counting() {
        let root = std::env::temp_dir().join(format!("lap-pixel-exclusions-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        image::RgbImage::new(159, 159).save(root.join("small.png")).unwrap();
        image::RgbImage::new(160, 100).save(root.join("boundary.png")).unwrap();
        fs::write(root.join("unknown.jpg"), b"unknown dimensions").unwrap();
        fs::write(root.join("video.mp4"), b"video").unwrap();
        let small = root.join("small.png").to_string_lossy().to_string();
        assert_eq!(excluded_image_dimensions(&small, 1, 160), Some((159,159)));
        assert_eq!(excluded_image_dimensions(&small, 2, 160), None);
        assert_eq!(excluded_image_dimensions(&small, 1, 0), None);
        assert_eq!(excluded_image_dimensions(&root.join("boundary.png").to_string_lossy(), 1, 160), None);
        assert_eq!(excluded_image_dimensions(&root.join("unknown.jpg").to_string_lossy(), 1, 160), None);
        let counts = count_folder_files_filtered(root.to_str().unwrap(), 7, &[], 160);
        assert_eq!((counts.1, counts.3, counts.5), (2,1,3));
        let counts = count_folder_files_filtered(root.to_str().unwrap(), 7, &[], 0);
        assert_eq!((counts.1, counts.3, counts.5), (3,1,4));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pixel_preview_cache_invalidates_when_file_changes() {
        let root = std::env::temp_dir().join(format!("lap-pixel-cache-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("image.png");
        image::RgbImage::new(100, 100).save(&path).unwrap();
        assert_eq!(filter_image_dimensions(&path.to_string_lossy(), 1), Some((100, 100)));
        image::RgbImage::new(800, 600).save(&path).unwrap();
        assert_eq!(filter_image_dimensions(&path.to_string_lossy(), 1), Some((800, 600)));
        assert_eq!(excluded_image_dimensions(&path.to_string_lossy(), 1, 160), None);
        assert_eq!(count_folder_files_cancellable(root.to_str().unwrap(), 7, &[], 160, || true), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_precount_does_not_return_partial_totals() {
        let root = std::env::temp_dir().join(format!("lap-cancel-count-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        for i in 0..5 { fs::write(root.join(format!("{i}.jpg")), b"123").unwrap(); }
        let visited = std::cell::Cell::new(0);
        let counts = count_folder_files_cancellable(root.to_str().unwrap(), 7, &[], 0, || {
            visited.set(visited.get() + 1);
            visited.get() > 3
        });
        assert_eq!(counts, None);
        assert_eq!(count_folder_files(root.to_str().unwrap()).5, 5);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn album_filters_count_only_selected_media_and_prune_subtrees() {
        let root = std::env::temp_dir().join(format!("lap-album-filters-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("Exports/nested")).unwrap();
        fs::create_dir_all(root.join("Other/Exports")).unwrap();
        for name in ["image.jpg", "raw.cr2", "video.mp4", "Exports/nested/excluded.jpg", "Other/Exports/included.jpg"] {
            fs::write(root.join(name), b"123").unwrap();
        }
        let counts = count_folder_files_filtered(root.to_str().unwrap(), 1, &["Exports".into()], 0);
        assert_eq!((counts.1,counts.3,counts.5,counts.6),(2,0,2,6));
        let counts = count_folder_files_filtered(root.to_str().unwrap(), 4, &[], 0);
        assert_eq!((counts.1,counts.3,counts.5),(1,0,1));
        let counts = count_folder_files_filtered(root.to_str().unwrap(), 2, &[], 0);
        assert_eq!((counts.1,counts.3,counts.5),(0,1,1));
        let counts = count_folder_files(root.to_str().unwrap());
        assert_eq!((counts.1,counts.3,counts.5),(4,1,5));
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod cloud_only_tests {
    #[test]
    fn windows_cloud_only_attributes_cover_offline_and_recall() {
        for attributes in [0x1000, 0x4_0000, 0x40_0000] {
            assert!(super::windows_content_is_offline(attributes | 0x400));
        }
        assert!(!super::windows_content_is_offline(0x10_0000 | 0x400));
    }

    use super::*;

    #[test]
    fn local_file_is_not_cloud_only() {
        let path = std::env::temp_dir().join(format!("lap-cloud-only-{}", uuid::Uuid::new_v4()));
        fs::write(&path, b"local").unwrap();
        assert!(!is_cloud_only(&fs::metadata(&path).unwrap()));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn content_readable_needs_an_existing_local_file() {
        let path = std::env::temp_dir().join(format!("lap-readable-{}", uuid::Uuid::new_v4()));
        let path_str = path.to_str().unwrap().to_string();
        assert!(!content_readable(&path_str));
        fs::write(&path, b"local").unwrap();
        assert!(content_readable(&path_str));
        assert!(!is_cloud_only_path(&path_str));
        fs::remove_file(path).unwrap();
    }

    /// Set LAP_CLOUD_ONLY_FILE to a Windows/macOS cloud-only file to run this check.
    #[test]
    fn cloud_only_sample_is_detected() {
        let Ok(path) = std::env::var("LAP_CLOUD_ONLY_FILE") else { return };
        assert!(is_cloud_only(&fs::metadata(&path).unwrap()));
        assert!(file_accessible(&path));
        assert!(!content_readable(&path));
        assert!(is_cloud_only_path(&path));
        FileInfo::new(&path).unwrap();
        assert_eq!(filter_image_dimensions(&path, 1), None);
        assert!(is_cloud_only(&fs::metadata(&path).unwrap()), "an accessibility or metadata check downloaded the file");
    }

}

#[cfg(test)]
mod meta_date_tests {
    use super::*;

    #[test]
    fn video_wallclock_matches_photo_date() {
        let photo = "2025:12:31 13:36:26";
        for video in ["2025-12-31T13:36:26+01:00", "2025-12-31T13:36:26+0100", "2025-12-31T13:36:26Z"] {
            let date = metadata_wallclock_date(video).unwrap();
            assert_eq!(date, photo);
            assert_eq!(meta_date_to_timestamp(&date), meta_date_to_timestamp(photo));
        }
        assert_eq!(metadata_wallclock_date("invalid"), None);
    }
}

#[cfg(test)]
mod album_accessibility_cache_tests {
    use super::*;
    #[test]
    fn stale_probe_cannot_overwrite_new_library_cache() {
        let mut cache = AlbumAccessibilityCache::default();
        let old_generation = cache.generation;
        cache.clear();
        cache.replace_if_current(cache.generation, HashSet::from([2]));
        cache.replace_if_current(old_generation, HashSet::from([1]));
        assert_eq!(cache.ids, HashSet::from([2]));
    }
}

#[cfg(test)]
mod import_file_concurrency_tests {
    use super::{import_file, import_structure_folder};
    use std::{ffi::OsStr, fs, path::Path, sync::{Arc, Barrier}, thread};

    #[test]
    #[ignore = "changes the global database profile; run in an isolated test process"]
    fn trash_failure_preserves_originals_sidecars_and_catalog() {
        use crate::{t_config, t_sqlite::{self, AFile}};
        let root = std::env::temp_dir().join(format!("lap-trash-failure-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let _runtime = runtime.enter();
        t_config::set_app_identifier(root.join("profile").to_str().unwrap());
        t_sqlite::create_db().unwrap();
        let conn = t_sqlite::open_conn().unwrap();
        conn.execute("INSERT INTO albums(id,name,path) VALUES(1,'fixture',?1)", [root.to_str().unwrap()]).unwrap();
        conn.execute("INSERT INTO afolders(id,album_id,name,path) VALUES(1,1,'fixture',?1)", [root.to_str().unwrap()]).unwrap();
        for (id, name) in [(1, "photo.jpg"), (2, "photo.mov")] {
            fs::write(root.join(name), b"original").unwrap();
            fs::write(root.join(format!("{name}.xmp")), b"metadata").unwrap();
            conn.execute("INSERT INTO afiles(id,folder_id,name,size,rating,file_type) VALUES(?1,1,?2,8,5,1)", rusqlite::params![id, name]).unwrap();
            conn.execute("INSERT INTO athumbs(file_id,error_code,thumb_data) VALUES(?1,0,?2)", rusqlite::params![id, b"thumbnail".as_slice()]).unwrap();
        }
        conn.execute("UPDATE afiles SET media_subtype='live_photo',live_photo_video_id=2 WHERE id=1", []).unwrap();
        let path = root.join("photo.jpg");
        let result = crate::t_cmds::delete_file_group_with(1, path.to_str().unwrap(), false, true, |_| Err("simulated trash failure".into())).unwrap();
        assert_eq!(result.failed_count, 1);
        assert_eq!(result.trash_failed_file_ids, [1]);
        assert!(result.deleted_file_ids.is_empty());
        for (id, name) in [(1, "photo.jpg"), (2, "photo.mov")] {
            assert_eq!(fs::read(root.join(name)).unwrap(), b"original");
            assert_eq!(fs::read(root.join(format!("{name}.xmp"))).unwrap(), b"metadata");
            assert_eq!(AFile::get_file_info(id).unwrap().unwrap().rating, Some(5));
            let thumb: Vec<u8> = conn.query_row("SELECT thumb_data FROM athumbs WHERE file_id=?1", [id], |row| row.get(0)).unwrap();
            assert_eq!(thumb, b"thumbnail");
        }
        drop(conn);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "requires real media samples and an isolated test process"]
    fn external_folder_import_pairs() {
        use super::{ImportOrganizeProgress, import_and_organize};
        use crate::{t_config, t_sqlite::{self, AFile}};
        use std::{cell::Cell, collections::HashSet, path::PathBuf};

        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
        }

        let fixture = Fixture(std::env::temp_dir().join(format!("lap-folder-pairs-{}", uuid::Uuid::new_v4())));
        let root = &fixture.0;
        let samples = PathBuf::from(std::env::var_os("LAP_MEDIA_PAIR_SAMPLES").unwrap());
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let _runtime = runtime.enter();
        t_config::set_app_identifier(root.join("profile").to_str().unwrap());
        assert!(t_config::get_app_data_dir().unwrap().starts_with(root));

        let source = root.join("source");
        let album = root.join("album");
        let target = album.join("source");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&target).unwrap();
        t_sqlite::create_db().unwrap();
        let conn = t_sqlite::open_conn().unwrap();
        conn.execute("INSERT INTO albums(name,path) VALUES('fixture',?1)", [album.to_str().unwrap()]).unwrap();
        let album_id = conn.last_insert_rowid();
        drop(conn);

        let names = ["IMG_0841.HEIC", "IMG_0841.mov"];
        for name in names {
            fs::copy(samples.join(name), source.join(name)).unwrap();
        }
        fs::copy(source.join(names[0]), target.join(names[0])).unwrap();
        fs::copy(source.join(names[1]), target.join("IMG_0841_HEVC.MOV")).unwrap();
        let run = |completed, progress: &mut dyn FnMut(ImportOrganizeProgress), cancelled: &dyn Fn() -> bool| {
            import_and_organize(
                album_id, source.to_str().unwrap(), album.to_str().unwrap(),
                "structure", completed, true, progress, cancelled,
            ).unwrap()
        };
        let duplicate = run(HashSet::new(), &mut |_| {}, &|| false);
        assert_eq!((duplicate.total, duplicate.skipped, duplicate.failed), (1, 1, 0));
        assert_eq!(duplicate.completed_paths.len(), 2);
        assert_eq!(fs::read_dir(&target).unwrap().count(), 2);

        let raw_source = source.join("raw");
        let live_source = source.join("live");
        fs::create_dir(&raw_source).unwrap();
        fs::create_dir(&live_source).unwrap();
        for name in ["Photodesk 39.NEF", "Photodesk 39.jpg"] {
            fs::copy(samples.join(name), raw_source.join(name)).unwrap();
        }
        for name in names {
            fs::copy(samples.join(name), live_source.join(name)).unwrap();
        }

        let cancel = Cell::new(false);
        let interrupted = run(duplicate.completed_paths.into_iter().collect(), &mut |progress| {
            if progress.imported == 1 { cancel.set(true); }
        }, &|| cancel.get());
        assert!(interrupted.cancelled);
        assert_eq!((interrupted.total, interrupted.imported, interrupted.failed), (2, 1, 0));
        assert_eq!(interrupted.completed_paths.len(), 4);

        let resumed = run(interrupted.completed_paths.into_iter().collect(), &mut |_| {}, &|| false);
        assert!(!resumed.cancelled);
        assert_eq!((resumed.total, resumed.imported, resumed.failed), (1, 1, 0));
        let repeated = run(resumed.completed_paths.into_iter().collect(), &mut |_| {}, &|| false);
        assert_eq!(repeated.total, 0);

        // Exercise the file-list paste path with both pairs in one clipboard payload.
        let raw_xmp = raw_source.join("Photodesk 39.NEF.xmp");
        fs::write(&raw_xmp, b"RAW sidecar").unwrap();
        let clipboard_paths = [
            raw_xmp,
            raw_source.join("Photodesk 39.NEF"),
            raw_source.join("Photodesk 39.jpg"),
            live_source.join(names[0]),
            live_source.join(names[1]),
        ];
        for enabled in [false, true] {
            let folder = album.join(if enabled { "paste-enabled" } else { "paste-disabled" });
            fs::create_dir(&folder).unwrap();
            let folder = folder.canonicalize().unwrap();
            let folder_path = folder.to_str().unwrap();
            let folder_id = crate::t_sqlite::AFolder::add_to_db(album_id, folder_path).unwrap().id.unwrap();
            fs::write(folder.join(names[0]), b"existing").unwrap();
            let imported = crate::t_cmds::import_clipboard_paths(
                &clipboard_paths, folder_id, folder_path, enabled,
            ).unwrap();
            assert_eq!(imported.len(), 4);
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 6);
            assert_eq!(fs::read(folder.join("Photodesk 39.NEF.xmp")).unwrap(), b"RAW sidecar");
            assert_eq!(fs::read(folder.join(names[0])).unwrap(), b"existing");
            let files = AFile::get_files_by_folder_id(folder_id).unwrap();
            let live = files.iter().find(|file| file.media_subtype.as_deref() == Some("live_photo")).unwrap();
            assert_eq!(live.name, "IMG_0841(1).HEIC");
            let movie = files.iter().find(|file| file.id == live.live_photo_video_id).unwrap();
            assert_eq!(movie.name, "IMG_0841(1).mov");
            assert_eq!(live.companion_size, movie.size);
            assert_eq!(
                files.iter().filter(|file| file.media_subtype.as_deref() == Some("raw_jpeg_pair")).count(),
                usize::from(enabled),
            );
        }

        for (folder, subtype) in [(target.join("raw"), "raw_jpeg_pair"), (target.join("live"), "live_photo")] {
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
            let conn = t_sqlite::open_conn().unwrap();
            let id = conn.query_row(
                "SELECT a.id FROM afiles a JOIN afolders f ON a.folder_id=f.id
                 WHERE f.path=?1 AND a.media_subtype=?2",
                [folder.canonicalize().unwrap().to_str().unwrap(), subtype], |row| row.get(0),
            ).unwrap_or_else(|error| panic!("Missing {subtype} in {}: {error}", folder.display()));
            let primary = AFile::get_file_info(id).unwrap().unwrap();
            let companion = AFile::get_file_info(primary.live_photo_video_id.unwrap()).unwrap().unwrap();
            assert_eq!(primary.companion_size, companion.size);
            assert!(companion.size > 0);
            if subtype == "live_photo" {
                let primary_path = primary.file_path.as_deref().unwrap();
                let companion_path = companion.file_path.as_deref().unwrap();
                let companion_xmp = format!("{companion_path}.xmp");
                fs::write(&companion_xmp, b"companion metadata").unwrap();
                let first_failure = crate::t_cmds::delete_file_group_with(
                    id, primary_path, false, true, |path| {
                        assert_eq!(path, primary_path);
                        Err("simulated trash failure".into())
                    },
                ).unwrap();
                assert_eq!(first_failure.failed_count, 1);
                assert_eq!(first_failure.trash_failed_file_ids, [id]);
                assert!(first_failure.deleted_file_ids.is_empty());
                assert!(Path::new(primary_path).exists());
                assert!(Path::new(companion_path).exists());
                let result = crate::t_cmds::delete_file_group_with(id, primary_path, true, true, |path| {
                    if path == companion_path {
                        Err("simulated companion delete failure".into())
                    } else {
                        fs::remove_file(path).map_err(|error| error.to_string())
                    }
                }).unwrap();
                assert_eq!(result.failed_count, 1);
                assert_eq!(result.deleted_file_ids, [id]);
                assert!(!Path::new(primary_path).exists());
                assert!(Path::new(companion_path).exists());
                assert_eq!(fs::read(&companion_xmp).unwrap(), b"companion metadata");
                assert!(AFile::get_file_info(companion.id.unwrap()).unwrap().is_some());
                let companion_id = companion.id.unwrap();
                let retried = crate::t_cmds::delete_file_permanently_task(companion_id, companion_path, true).unwrap();
                assert_eq!(retried.failed_count, 0);
                assert_eq!(retried.deleted_file_ids, [companion_id]);
                assert!(!Path::new(companion_path).exists());
                assert!(!Path::new(&companion_xmp).exists());
                assert!(AFile::get_file_info(companion_id).unwrap().is_none());
            }
        }
    }

    #[test]
    fn import_structure_keeps_source_name_and_nested_folders() {
        let source = Path::new("source").join("Trip");
        let root_name = OsStr::new("Trip");
        assert_eq!(
            import_structure_folder(&source, root_name, &source.join("cover.jpg")).unwrap(),
            Path::new("Trip")
        );
        assert_eq!(
            import_structure_folder(&source, root_name, &source.join("Day 1").join("photo.jpg")).unwrap(),
            Path::new("Trip").join("Day 1")
        );
        assert!(import_structure_folder(&source, root_name, Path::new("other/photo.jpg")).is_err());
    }

    #[test]
    fn concurrent_imports_preserve_every_file_and_existing_destination() {
        let root = std::env::temp_dir().join(format!("lap-import-test-{}", uuid::Uuid::new_v4()));
        let destination = root.join("destination");
        fs::create_dir_all(&destination).unwrap();
        fs::write(destination.join("photo.jpg"), b"existing").unwrap();
        let barrier = Arc::new(Barrier::new(16));
        let mut workers = Vec::new();
        for index in 0..16 {
            let source = root.join(format!("source-{index}"));
            fs::create_dir_all(&source).unwrap();
            let path = source.join("photo.jpg");
            let content = format!("photo-{index}").repeat(8192);
            fs::write(&path, &content).unwrap();
            let destination = destination.clone();
            let barrier = barrier.clone();
            workers.push(thread::spawn(move || {
                barrier.wait();
                let imported = import_file(path.to_str().unwrap(), destination.to_str().unwrap()).unwrap();
                assert_eq!(fs::read_to_string(&imported).unwrap(), content);
                imported
            }));
        }
        let mut paths = std::collections::HashSet::new();
        for worker in workers { assert!(paths.insert(worker.join().unwrap())); }
        assert_eq!(paths.len(), 16);
        assert_eq!(fs::read(destination.join("photo.jpg")).unwrap(), b"existing");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 17);
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn finder_path_validation_rejects_unsafe_names_and_accepts_safe_names() {
    let root = std::env::temp_dir().join(format!("lap-finder-path-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let safe = root.join("safe.jpg");
    let unsafe_name = root.join("unsafe\"name.jpg");
    std::fs::write(&safe, b"x").unwrap();
    std::fs::write(&unsafe_name, b"x").unwrap();

    assert!(finder_trash_path(&safe).is_some());
    assert!(finder_trash_path(&unsafe_name).is_none());
    let _ = std::fs::remove_dir_all(root);
}


#[cfg(test)]
mod relink_comparison_tests {
    use super::*;
    use crate::t_sqlite::RelinkCatalog;
    use std::sync::atomic::AtomicBool;
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    impl Fixture {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("lap-relink-compare-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(dir.join("child")).unwrap();
            fs::create_dir_all(dir.join("excluded")).unwrap();
            fs::write(dir.join("same.jpg"), b"123").unwrap();
            fs::write(dir.join("changed.jpg"), b"12345").unwrap();
            fs::write(dir.join("child/new.jpg"), b"new").unwrap();
            fs::write(dir.join("new.jpg"), b"new").unwrap();
            fs::write(dir.join("new.xmp"), b"sidecar").unwrap();
            fs::write(dir.join("excluded/ignored.jpg"), b"excluded").unwrap();
            Self(dir)
        }
        fn album(&self) -> Album {
            serde_json::from_value(serde_json::json!({"id":1,"name":"test","path":self.0,"file_types":7,"small_image_filter":0,"excluded_folders":["excluded"]})).unwrap()
        }
        fn catalog(&self) -> RelinkCatalog {
            RelinkCatalog {
                files: 4,
                folders: 1,
                size: 10,
                unmatched: 1,
                entries: HashMap::from([
                    (PathBuf::from("same.jpg"), vec![3]),
                    (PathBuf::from("changed.jpg"), vec![3]),
                    (PathBuf::from("missing.jpg"), vec![4]),
                ]),
            }
        }
    }
    #[test]
    fn relink_stream_counts_all_four_categories_without_importing_files() {
        let fixture = Fixture::new();
        let progress = Mutex::new(Vec::new());
        let result = compare_relink_directory(
            fixture.catalog(),
            &fixture.album(),
            &fixture.0,
            &AtomicBool::new(false),
            &|value| {
                progress.lock().unwrap().push(value);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            (result.matched, result.changed, result.missing, result.added),
            (1, 1, 2, 2)
        );
        assert_eq!(result.checked, 4);
        assert_eq!(progress.lock().unwrap().last().unwrap().checked, 4);
    }
    #[test]
    fn relink_stream_handles_duplicate_records_and_renamed_files() {
        let fixture = Fixture::new();
        fs::rename(fixture.0.join("same.jpg"), fixture.0.join("renamed.jpg")).unwrap();
        let mut catalog = fixture.catalog();
        catalog
            .entries
            .get_mut(Path::new("changed.jpg"))
            .unwrap()
            .push(5);
        let result = compare_relink_directory(
            catalog,
            &fixture.album(),
            &fixture.0,
            &AtomicBool::new(false),
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            (result.matched, result.changed, result.missing, result.added),
            (1, 1, 3, 3)
        );
    }
    #[test]
    fn relink_stream_cancellation_and_read_errors_are_not_successful_comparisons() {
        let fixture = Fixture::new();
        assert!(compare_relink_directory(
            fixture.catalog(),
            &fixture.album(),
            &fixture.0,
            &AtomicBool::new(true),
            &|_| Ok(())
        )
        .err()
        .unwrap()
        .ends_with("cancelled"));
        assert!(compare_relink_directory(
            fixture.catalog(),
            &fixture.album(),
            &fixture.0.join("unavailable"),
            &AtomicBool::new(false),
            &|_| Ok(())
        )
        .err()
        .unwrap()
        .ends_with("unavailable"));
    }
    #[test]
    fn relink_stream_compares_a_100_000_entry_catalog_without_a_second_list() {
        let fixture = Fixture::new();
        let mut catalog = fixture.catalog();
        for id in 0..100_000 {
            catalog
                .entries
                .insert(PathBuf::from(format!("archive/{id}.jpg")), vec![1]);
        }
        let result = compare_relink_directory(
            catalog,
            &fixture.album(),
            &fixture.0,
            &AtomicBool::new(false),
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(result.missing, 100_002);
        assert_eq!(result.added, 2);
    }

    #[test]
    fn geocoder_search_by_name_ranks_exact_and_multi_token_matches() {
        let geocoder = ReverseGeocoder {
            records: vec![
                GeoRecord { lat: 35.68, lon: 139.77, name: "Tokyo".into(), admin1: "Tokyo".into(), admin2: "".into(), cc: "JP".into() },
                GeoRecord { lat: 35.01, lon: 135.76, name: "Kyoto".into(), admin1: "Kyoto".into(), admin2: "".into(), cc: "JP".into() },
                GeoRecord { lat: 35.70, lon: 139.80, name: "Tokyo Bay".into(), admin1: "Tokyo".into(), admin2: "".into(), cc: "JP".into() },
                GeoRecord { lat: 48.85, lon: 2.35, name: "Paris".into(), admin1: "Île-de-France".into(), admin2: "".into(), cc: "FR".into() },
                GeoRecord { lat: 33.66, lon: -95.55, name: "Paris".into(), admin1: "Texas".into(), admin2: "".into(), cc: "US".into() },
            ],
            tree: RTree::new(),
        };
        assert!(geocoder.search_by_name("   ", 5).is_empty());
        let tokyo = geocoder.search_by_name("tokyo", 5);
        assert_eq!(tokyo.len(), 2);
        assert_eq!(tokyo[0].name, "Tokyo");
        assert_eq!(tokyo[1].name, "Tokyo Bay");
        let paris_fr = geocoder.search_by_name("Paris, FR", 5);
        assert_eq!(paris_fr.len(), 1);
        assert_eq!(paris_fr[0].cc, "FR");
        let paris_tx = geocoder.search_by_name("paris texas", 5);
        assert_eq!(paris_tx.len(), 1);
        assert_eq!(paris_tx[0].cc, "US");
    }
}

#[cfg(test)]
mod path_guard_tests {
    use super::{guard_command, validate_destructive_target};

    #[test]
    fn rejects_empty_relative_and_root_paths() {
        assert!(validate_destructive_target("").is_err());
        assert!(validate_destructive_target("relative/a.jpg").is_err());
        #[cfg(windows)]
        {
            assert!(validate_destructive_target("C:\\").is_err());
            assert!(validate_destructive_target("C:\\Windows\\System32").is_err());
            assert!(validate_destructive_target("C:\\Program Files\\Lap").is_err());
        }
    }

    #[test]
    fn resolves_traversal_before_accepting_a_protected_directory() {
        #[cfg(windows)]
        if std::path::Path::new("C:\\Users").is_dir() {
            // Lexically this is not under c:\windows; canonically it is.
            assert!(validate_destructive_target("C:\\Users\\..\\Windows\\System32\\a.dll").is_err());
        }
    }

    #[test]
    fn command_guard_turns_a_panic_into_an_error() {
        let failed = guard_command::<()>("panic_case", || panic!("boom"));
        assert!(failed.unwrap_err().contains("boom"));
        let returned = guard_command::<()>("plain_error", || Err("kept".to_string()));
        assert_eq!(returned.unwrap_err(), "kept");
        assert_eq!(guard_command("ok_case", || Ok(7)).unwrap(), 7);
    }

    #[test]
    fn accepts_ordinary_user_paths() {
        #[cfg(windows)]
        {
            assert!(validate_destructive_target("D:\\photos\\2024\\a.jpg").is_ok());
            assert!(validate_destructive_target("C:\\Users\\Admin\\Pictures\\a.jpg").is_ok());
        }
        #[cfg(not(windows))]
        {
            assert!(validate_destructive_target("/home/user/photos/a.jpg").is_ok());
        }
    }
}

#[cfg(test)]
mod real_scan_pipeline_benchmark {
    use super::*;
    use crate::t_sqlite::scan_test_support::Catalog;
    use std::time::Instant;

    fn sample_jpeg() -> Vec<u8> {
        let mut buffer = std::io::Cursor::new(Vec::new());
        let image = image::RgbImage::from_pixel(1600, 1200, image::Rgb([120, 140, 160]));
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut buffer, image::ImageFormat::Jpeg)
            .unwrap();
        buffer.into_inner()
    }

    fn write_sample_tree(dir: &std::path::Path, count: usize, jpeg: &[u8]) {
        fs::create_dir_all(dir).unwrap();
        for index in 0..count {
            fs::write(dir.join(format!("photo_{index:05}.jpg")), jpeg).unwrap();
        }
    }

    /// Real end-to-end throughput comparison on the same generated JPEG tree:
    /// legacy per-file `AFile::add_to_db` (the old album-import path) vs the
    /// unified `sync_folder_direct_files` pipeline used by album scans now.
    /// Run explicitly with `cargo test real_scan_pipeline_benchmark -- --ignored --test-threads=1 --nocapture`.
    #[test]
    #[ignore = "real filesystem benchmark; run explicitly with --ignored"]
    fn unified_directory_beats_legacy_per_file_catalog() {
        const FILE_COUNT: usize = 1200;
        let jpeg = sample_jpeg();

        let legacy_catalog = Catalog::new();
        let legacy_lib = crate::t_config::current_library_id().unwrap();
        let (legacy_album, legacy_folder) = legacy_catalog.album("legacy", false);
        let legacy_dir = std::path::PathBuf::from(legacy_album.path.clone());
        write_sample_tree(&legacy_dir, FILE_COUNT, &jpeg);
        let legacy_folder_id = legacy_folder.id.unwrap();
        let legacy_scan_time = Utc::now().timestamp_millis();

        let legacy_start = Instant::now();
        let mut legacy_ok = 0usize;
        for index in 0..FILE_COUNT {
            let path = legacy_dir
                .join(format!("photo_{index:05}.jpg"))
                .to_string_lossy()
                .to_string();
            if AFile::add_to_db(legacy_folder_id, &path, 1, legacy_scan_time).is_ok() {
                legacy_ok += 1;
            }
        }
        let legacy_ms = legacy_start.elapsed().as_millis();
        drop(legacy_catalog);

        let unified_catalog = Catalog::new();
        let unified_lib = crate::t_config::current_library_id().unwrap();
        let (unified_album, unified_folder) = unified_catalog.album("unified", false);
        let unified_dir = std::path::PathBuf::from(unified_album.path.clone());
        write_sample_tree(&unified_dir, FILE_COUNT, &jpeg);
        let unified_folder_id = unified_folder.id.unwrap();
        let unified_album_id = unified_album.id.unwrap();

        let unified_start = Instant::now();
        let outcome = sync_folder_direct_files(
            unified_folder_id,
            unified_album_id,
            unified_dir.to_str().unwrap(),
            FolderSyncOptions {
                generation: 0,
                interactive: true,
                expected_library_id: Some(&unified_lib),
                ..Default::default()
            },
        )
        .unwrap();
        let unified_ms = unified_start.elapsed().as_millis();

        println!(
            "[bench-scan] files={FILE_COUNT} legacy={legacy_ms}ms ({:.1}/s) unified={unified_ms}ms ({:.1}/s) speedup={:.2}x",
            FILE_COUNT as f64 * 1000.0 / legacy_ms.max(1) as f64,
            FILE_COUNT as f64 * 1000.0 / unified_ms.max(1) as f64,
            legacy_ms.max(1) as f64 / unified_ms.max(1) as f64,
        );
        assert_eq!(legacy_ok, FILE_COUNT);
        assert_eq!(usize::try_from(outcome.new_file_count).unwrap(), FILE_COUNT);
        assert!(
            unified_ms < legacy_ms,
            "unified pipeline must be faster than legacy per-file writes (legacy={legacy_ms}ms, unified={unified_ms}ms)"
        );
        assert!(legacy_lib != unified_lib);
    }
}
