/**
 * Database storage, backup, and restore operations.
 * Handles custom DB storage directory, migration, backup/restore of library databases.
 * project: Lap
 * author:  julyx10
 * date:    2026-01-15
 */
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;
use zip::ZipWriter;
use zip::read::ZipArchive;
use zip::write::SimpleFileOptions;

use crate::t_config::{self, AppConfig, Library, LibraryState};

static DB_MIGRATION_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

// Admission and draining share one lock so a connection cannot slip past migration.
static ACTIVE_CONNECTIONS: Mutex<usize> = Mutex::new(0);
static CONNECTIONS_RETURNED: Condvar = Condvar::new();

pub(crate) struct DbConnectionLease;

impl DbConnectionLease {
    pub(crate) fn acquire() -> Result<Self, String> {
        let mut active = ACTIVE_CONNECTIONS.lock().map_err(|e| e.to_string())?;
        if is_db_migration_in_progress() {
            return Err("Database storage migration is in progress.".into());
        }
        *active += 1;
        Ok(Self)
    }
}

impl Drop for DbConnectionLease {
    fn drop(&mut self) {
        let mut active = ACTIVE_CONNECTIONS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *active -= 1;
        CONNECTIONS_RETURNED.notify_all();
    }
}

struct DbMigrationGuard;

impl DbMigrationGuard {
    fn acquire() -> Result<Self, String> {
        DB_MIGRATION_IN_PROGRESS
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "Database storage migration is already in progress.".to_string())?;
        let guard = Self;
        let active = ACTIVE_CONNECTIONS.lock().map_err(|e| e.to_string())?;
        let (active, _) = CONNECTIONS_RETURNED
            .wait_timeout_while(active, Duration::from_secs(5), |count| *count > 0)
            .map_err(|e| e.to_string())?;
        if *active > 0 {
            return Err("Database is busy. Please retry after current operations finish.".into());
        }
        crate::t_sqlite::clear_conn_pool();
        Ok(guard)
    }
}

impl Drop for DbMigrationGuard {
    fn drop(&mut self) {
        DB_MIGRATION_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

fn get_db_storage_dir_from_config(config: &AppConfig) -> Result<PathBuf, String> {
    if let Some(dir) = config.db_storage_dir.as_deref() {
        let path = PathBuf::from(dir);
        fs::create_dir_all(&path)
            .map_err(|e| format!("Failed to create database storage directory: {e}"))?;
        Ok(path)
    } else {
        t_config::get_libraries_dir()
    }
}

pub(crate) fn get_library_db_path_from_config(config: &AppConfig, library_id: &str) -> Result<String, String> {
    let db_dir = get_db_storage_dir_from_config(config)?;
    Ok(db_dir
        .join(format!("{library_id}.db"))
        .to_string_lossy()
        .into_owned())
}

pub fn get_db_storage_dir() -> Result<String, String> {
    let config = t_config::load_app_config()?;
    get_db_storage_dir_from_config(&config).map(|p| p.to_string_lossy().into_owned())
}

pub fn is_using_custom_db_storage() -> Result<bool, String> {
    let config = t_config::load_app_config()?;
    Ok(config.db_storage_dir.is_some())
}

pub fn is_db_migration_in_progress() -> bool {
    DB_MIGRATION_IN_PROGRESS.load(Ordering::SeqCst)
}

/// Get the database file path for a library
pub fn get_library_db_path(library_id: &str) -> Result<String, String> {
    if is_db_migration_in_progress() {
        return Err("Database storage migration is in progress.".to_string());
    }
    let config = t_config::load_app_config()?;
    get_library_db_path_from_config(&config, library_id)
}

/// Get the current library's database file path
pub fn get_current_db_path() -> Result<String, String> {
    if is_db_migration_in_progress() {
        return Err("Database storage migration is in progress.".to_string());
    }
    let config = t_config::load_app_config()?;
    get_library_db_path_from_config(&config, &config.current_library_id)
}

fn checkpoint_db(path: &Path) -> Result<(), String> {
    if !path
        .try_exists()
        .map_err(|e| format!("Failed to inspect database '{}': {}", path.display(), e))?
    {
        // "Missing" and "unreachable" are different: a path below a regular file
        // reports NotFound on Windows, but silently treating it as absent would
        // hide a real metadata error from the caller.
        let mut ancestor = path.parent();
        while let Some(candidate) = ancestor {
            if candidate.exists() {
                if !candidate.is_dir() {
                    return Err(format!(
                        "Failed to inspect database '{}': {} is not a directory",
                        path.display(),
                        candidate.display()
                    ));
                }
                break;
            }
            ancestor = candidate.parent();
        }
        return Ok(());
    }

    let conn = rusqlite::Connection::open(path)
        .map_err(|e| format!("Failed to open database for checkpoint: {e}"))?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("Failed to set SQLite busy timeout: {e}"))?;

    let run_checkpoint = |mode: &str| -> Result<(), String> {
        let pragma = format!("PRAGMA wal_checkpoint({mode})");
        conn.query_row(&pragma, [], |row| row.get::<_, i64>(0))
            .map_err(|e| format!("Failed to checkpoint database with mode {mode}: {e}"))
            .and_then(|busy| {
                if busy == 0 {
                    Ok(())
                } else {
                    Err("Database checkpoint is busy. Please retry later.".into())
                }
            })
    };

    if let Err(truncate_err) = run_checkpoint("TRUNCATE") {
        crate::t_log::lap_warn!("{truncate_err}");
        run_checkpoint("RESTART")?;
    }

    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbStorageChangeResult {
    pub path: String,
    pub cleanup_warnings: Vec<String>,
}

pub fn change_db_storage_dir(new_dir: &str) -> Result<DbStorageChangeResult, String> {
    migrate_db_storage(Some(new_dir))
}

pub fn reset_db_storage_dir() -> Result<DbStorageChangeResult, String> {
    migrate_db_storage(None)
}

fn migrate_db_storage(new_dir: Option<&str>) -> Result<DbStorageChangeResult, String> {
    let _migration_guard = DbMigrationGuard::acquire()?;
    let config = t_config::load_app_config()?;
    let target_dir = match new_dir {
        Some(dir) => PathBuf::from(dir),
        None => t_config::get_libraries_dir()?,
    };
    fs::create_dir_all(&target_dir)
        .map_err(|e| format!("Failed to create target database directory: {e}"))?;
    let current_dir = get_db_storage_dir_from_config(&config)?;
    let current_dir = crate::t_utils::strip_windows_verbatim_prefix(
        fs::canonicalize(&current_dir).map_err(|e| e.to_string())?,
    );
    let target_dir = crate::t_utils::strip_windows_verbatim_prefix(
        fs::canonicalize(&target_dir).map_err(|e| e.to_string())?,
    );
    let path = target_dir.to_string_lossy().into_owned();

    let mut migrated_libraries = Vec::new();
    if current_dir != target_dir {
        for library in &config.libraries {
            let source = current_dir.join(format!("{}.db", library.id));
            if !source
                .try_exists()
                .map_err(|e| format!("Failed to inspect database '{}': {}", source.display(), e))?
            {
                continue;
            }
            checkpoint_db(&source)?;
            copy_library_database(&source, &target_dir, &library.id)?;
            migrated_libraries.push(library.clone());
        }
    }
    t_config::update_app_config(|config| {
        config.db_storage_dir = new_dir.map(|_| path.clone());
        Ok(())
    })?;

    let cleanup_warnings = if current_dir != target_dir {
        cleanup_old_databases(&current_dir, &migrated_libraries)
    } else {
        Vec::new()
    };
    Ok(DbStorageChangeResult {
        path,
        cleanup_warnings,
    })
}

fn copy_library_database(source: &Path, target_dir: &Path, library_id: &str) -> Result<(), String> {
    let target = target_dir.join(format!("{library_id}.db"));
    let previous = target_dir.join(format!(".{library_id}.bak"));
    // Finish copying before replacing the destination; keep the source on every failure.
    let staged = target_dir.join(format!(".{}-{}.tmp", library_id, Uuid::new_v4()));
    let result = (|| {
        fs::copy(source, &staged)
            .map_err(|e| format!("Failed to copy database '{}': {}", source.display(), e))?;
        fs::OpenOptions::new()
            .write(true)
            .open(&staged)
            .and_then(|file| file.sync_all())
            .map_err(|e| format!("Failed to flush database copy: {e}"))?;
        // A WAL/shm pair belongs to the file it was written for; leaving one
        // behind next to a fresh database would make SQLite replay it.
        for suffix in [".db-wal", ".db-shm"] {
            let stale = target_dir.join(format!("{library_id}{suffix}"));
            match fs::remove_file(&stale) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("Failed to replace '{}': {}", stale.display(), e)),
            }
        }
        // Move the existing copy aside instead of deleting it: if publishing the
        // staged file fails, the previous copy is still there to restore.
        if previous.exists() {
            fs::remove_file(&previous)
                .map_err(|e| format!("Failed to replace '{}': {}", previous.display(), e))?;
        }
        if target.exists() {
            fs::rename(&target, &previous)
                .map_err(|e| format!("Failed to replace '{}': {}", target.display(), e))?;
        }
        match fs::rename(&staged, &target) {
            Ok(()) => {
                let _ = fs::remove_file(&previous);
                Ok(())
            }
            Err(error) => {
                let _ = fs::rename(&previous, &target);
                Err(format!("Failed to install database '{}': {error}", target.display()))
            }
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

fn cleanup_old_databases(directory: &Path, libraries: &[Library]) -> Vec<String> {
    let mut warnings = Vec::new();
    for library in libraries {
        for suffix in [".db", ".db-wal", ".db-shm"] {
            let source = directory.join(format!("{}{}", library.id, suffix));
            if let Err(e) = fs::remove_file(&source) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    let warning = format!("{}: {}", source.display(), e);
                    crate::t_log::lap_warn!(
                        "Database migrated, but old file cleanup failed: {warning}"
                    );
                    warnings.push(warning);
                }
            }
        }
    }
    warnings
}

// ============================================================================
// Backup / Restore
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbStorageInfo {
    pub library_id: String,
    pub library_name: String,
    pub db_file_size: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupResult {
    pub file_path: String,
    pub file_size: i64,
    pub library_count: usize,
    pub library_names: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupMetaLibrary {
    pub name: String,
    pub db_size: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_name: Option<String>,
}

const MAX_BACKUP_METADATA_BYTES: u64 = 1024 * 1024;
const MAX_RESTORE_ENTRY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_RESTORE_TOTAL_BYTES: u64 = 16 * 1024 * 1024 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupMetaData {
    pub created_at: i64,
    pub libraries: Vec<BackupMetaLibrary>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreSelection {
    pub library_name: String,
    pub should_rename: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreResult {
    pub restored_count: usize,
    pub restored_names: Vec<String>,
}

pub fn get_db_storage_info() -> Result<Vec<DbStorageInfo>, String> {
    let config = t_config::load_app_config()?;

    let mut results = Vec::new();
    for lib in &config.libraries {
        let db_path = get_library_db_path_from_config(&config, &lib.id)?;
        let db_file_size = {
            let p = Path::new(&db_path);
            if p.exists() {
                fs::metadata(p).ok().map_or(0, |m| m.len() as i64)
            } else {
                0
            }
        };

        results.push(DbStorageInfo {
            library_id: lib.id.clone(),
            library_name: lib.name.clone(),
            db_file_size,
        });
    }

    Ok(results)
}

fn normalized_absolute_path(path: &Path) -> Result<PathBuf, String> {
    if let Ok(canonical) = fs::canonicalize(path) {
        return Ok(canonical);
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent_canonical = fs::canonicalize(parent)
        .map_err(|e| format!("Failed to resolve backup destination directory: {e}"))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| "Backup destination must be a file path.".to_string())?;
    Ok(parent_canonical.join(file_name))
}

fn ensure_backup_destination_is_safe(
    dest_path: &str,
    protected_paths: &[PathBuf],
) -> Result<(), String> {
    let dest = Path::new(dest_path);
    if dest.as_os_str().is_empty() {
        return Err("Backup destination path is empty.".to_string());
    }
    if dest.is_dir() {
        return Err("Backup destination must be a file, not a directory.".to_string());
    }
    let dest_normalized = normalized_absolute_path(dest)?;
    for protected in protected_paths {
        if let Ok(protected_normalized) = normalized_absolute_path(protected) {
            if dest_normalized == protected_normalized {
                return Err(format!(
                    "Backup destination cannot overwrite an existing library database or config file: {}",
                    protected.display()
                ));
            }
        }
    }
    Ok(())
}

fn backup_entry_name(name: &str, used: &mut std::collections::HashSet<String>) -> String {
    let sanitized = sanitize_filename(name);
    let base = if sanitized.is_empty() {
        "library".to_string()
    } else {
        sanitized
    };
    let mut candidate = format!("{base}.db");
    if used.insert(candidate.clone()) {
        return candidate;
    }
    for i in 2..=9999 {
        candidate = format!("{base} ({i}).db");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    loop {
        candidate = format!("{base} ({}).db", Uuid::new_v4());
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
}

fn legacy_backup_entry_name(name: &str) -> String {
    format!("{}.db", sanitize_filename(name))
}

fn is_database_entry_name(entry: &str) -> bool {
    entry.ends_with(".db") && entry.len() > 3 && !entry.contains('/') && !entry.contains('\\')
}

fn backup_entry_for_library(meta: &BackupMetaData, library_name: &str) -> String {
    if let Some(entry) = meta
        .libraries
        .iter()
        .find(|library| library.name == library_name)
        .and_then(|library| {
            library
                .entry
                .as_deref()
                .or(library.entry_name.as_deref())
        })
    {
        if is_database_entry_name(entry) {
            return entry.to_string();
        }
    }
    legacy_backup_entry_name(library_name)
}

fn read_backup_metadata_from_archive(
    archive: &mut ZipArchive<fs::File>,
) -> Result<BackupMetaData, String> {
    let info_index = archive
        .index_for_name("backup-info.json")
        .ok_or_else(|| "Invalid backup file: missing backup-info.json".to_string())?;
    let info_file = archive
        .by_index(info_index)
        .map_err(|e| format!("Failed to read backup-info.json: {e}"))?;
    let mut info_bytes = Vec::new();
    info_file
        .take(MAX_BACKUP_METADATA_BYTES + 1)
        .read_to_end(&mut info_bytes)
        .map_err(|e| format!("Failed to read backup-info.json: {e}"))?;
    if info_bytes.len() as u64 > MAX_BACKUP_METADATA_BYTES {
        return Err("Invalid backup file: backup-info.json is too large".to_string());
    }
    let info_content = String::from_utf8(info_bytes)
        .map_err(|e| format!("Failed to parse backup-info.json: {e}"))?;
    serde_json::from_str(&info_content)
        .map_err(|e| format!("Failed to parse backup-info.json: {e}"))
}

fn copy_stream_limited<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    limit: u64,
) -> Result<u64, String> {
    let mut limited = reader.take(limit.saturating_add(1));
    let copied = std::io::copy(&mut limited, writer)
        .map_err(|e| format!("Failed to read backup database: {e}"))?;
    if copied > limit {
        return Err("Backup database exceeds the restore size limit.".to_string());
    }
    Ok(copied)
}

pub fn backup_databases(library_ids: &[String], dest_path: &str) -> Result<BackupResult, String> {
    let _migration_guard = DbMigrationGuard::acquire()?;
    let config = t_config::load_app_config()?;

    let selected: Vec<&Library> = library_ids
        .iter()
        .filter_map(|id| config.libraries.iter().find(|l| l.id == *id))
        .collect();

    if selected.is_empty() {
        return Err("No libraries selected for backup.".to_string());
    }

    let app_config_path = t_config::get_config_file_path()?;
    let mut protected_paths = vec![app_config_path.clone()];
    for lib in &config.libraries {
        if let Ok(db_path) = get_library_db_path_from_config(&config, &lib.id) {
            protected_paths.push(PathBuf::from(db_path));
        }
    }
    ensure_backup_destination_is_safe(dest_path, &protected_paths)?;

    for lib in &selected {
        let db_path = get_library_db_path_from_config(&config, &lib.id)?;
        checkpoint_db(Path::new(&db_path))?;
    }

    let mut used_entries = std::collections::HashSet::new();
    let mut backup_entries: Vec<(String, &Library)> = Vec::with_capacity(selected.len());
    for lib in &selected {
        let entry = backup_entry_name(&lib.name, &mut used_entries);
        backup_entries.push((entry, *lib));
    }

    let dest = Path::new(dest_path);
    let staged_dest = dest.with_file_name(format!(
        ".{}.lap-backup-{}.tmp",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("backup"),
        Uuid::new_v4()
    ));

    let write_result = (|| -> Result<(i64, Vec<String>), String> {
        let file = fs::File::create(&staged_dest)
            .map_err(|e| format!("Failed to create backup file: {e}"))?;
        let mut zip = ZipWriter::new(file);

        let backup_info = serde_json::json!({
            "createdAt": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64),
            "libraries": backup_entries.iter().map(|(entry, lib)| {
                let db_path = get_library_db_path_from_config(&config, &lib.id).ok();
                let size = db_path.as_ref()
                    .and_then(|p| fs::metadata(p).ok())
                    .map_or(0, |m| m.len() as i64);
                serde_json::json!({
                    "name": lib.name,
                    "dbSize": size,
                    "entry": entry,
                    "entryName": entry,
                })
            }).collect::<Vec<_>>()
        });

        let info_json = serde_json::to_string_pretty(&backup_info)
            .map_err(|e| format!("Failed to serialize backup info: {e}"))?;

        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("backup-info.json", options)
            .map_err(|e| format!("Failed to write backup-info.json to zip: {e}"))?;
        zip.write_all(info_json.as_bytes())
            .map_err(|e| format!("Failed to write backup-info.json content: {e}"))?;

        if app_config_path.exists() {
            let mut config_content = String::new();
            fs::File::open(&app_config_path)
                .map_err(|e| format!("Failed to read config file: {e}"))?
                .read_to_string(&mut config_content)
                .map_err(|e| format!("Failed to read config file: {e}"))?;

            let options =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("app-config.json", options)
                .map_err(|e| format!("Failed to write app-config.json to zip: {e}"))?;
            zip.write_all(config_content.as_bytes())
                .map_err(|e| format!("Failed to write app-config.json content: {e}"))?;
        }

        let mut library_names = Vec::new();
        for (zip_path, lib) in &backup_entries {
            let db_path = get_library_db_path_from_config(&config, &lib.id)?;
            let path = Path::new(&db_path);
            if !path.exists() {
                continue;
            }

            let mut db_file = fs::File::open(path)
                .map_err(|e| format!("Failed to read database '{}': {e}", lib.name))?;
            let options =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zip.start_file(zip_path, options)
                .map_err(|e| format!("Failed to write {zip_path} to zip: {e}"))?;
            std::io::copy(&mut db_file, &mut zip)
                .map_err(|e| format!("Failed to write {zip_path} content: {e}"))?;

            library_names.push(lib.name.clone());
        }

        let file = zip
            .finish()
            .map_err(|e| format!("Failed to finalize backup zip: {e}"))?;
        let _ = file.sync_all();
        let final_size = file.metadata().map_or(0, |m| m.len() as i64);
        Ok((final_size, library_names))
    })();

    let (final_size, library_names) = match write_result {
        Ok(result) => result,
        Err(err) => {
            let _ = fs::remove_file(&staged_dest);
            return Err(err);
        }
    };

    #[cfg(unix)]
    if let Err(err) = fs::rename(&staged_dest, dest) {
        let _ = fs::remove_file(&staged_dest);
        return Err(format!("Failed to finalize backup file: {err}"));
    }

    #[cfg(windows)]
    {
        let backup = if dest.exists() {
            let backup_path = dest.with_file_name(format!(
                ".{}.lap-bak-{}",
                dest.file_name().and_then(|n| n.to_str()).unwrap_or("backup"),
                Uuid::new_v4()
            ));
            if let Err(err) = fs::rename(dest, &backup_path) {
                let _ = fs::remove_file(&staged_dest);
                return Err(format!("Failed to backup existing destination file: {err}"));
            }
            Some(backup_path)
        } else {
            None
        };
        if let Err(err) = fs::rename(&staged_dest, dest) {
            if let Some(backup_path) = backup {
                let _ = fs::rename(&backup_path, dest);
            }
            let _ = fs::remove_file(&staged_dest);
            return Err(format!("Failed to finalize backup file: {err}"));
        }
        if let Some(backup_path) = backup {
            let _ = fs::remove_file(&backup_path);
        }
    }

    Ok(BackupResult {
        file_path: dest_path.to_string(),
        file_size: final_size,
        library_count: library_names.len(),
        library_names,
    })
}

pub fn parse_backup_file(path: &str) -> Result<BackupMetaData, String> {
    let file = fs::File::open(path).map_err(|e| format!("Failed to open backup file: {e}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("Failed to read backup zip: {e}"))?;
    read_backup_metadata_from_archive(&mut archive)
}

pub fn restore_databases(
    backup_path: &str,
    selections: &[RestoreSelection],
) -> Result<RestoreResult, String> {
    let _migration_guard = DbMigrationGuard::acquire()?;
    let config = t_config::load_app_config()?;

    let file =
        fs::File::open(backup_path).map_err(|e| format!("Failed to open backup file: {e}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("Failed to read backup zip: {e}"))?;
    let metadata = read_backup_metadata_from_archive(&mut archive)?;

    let mut restored_names = Vec::new();
    let mut restored_libraries = Vec::new();
    let mut written_db_paths: Vec<PathBuf> = Vec::new();
    let mut existing_names: std::collections::HashSet<String> =
        config.libraries.iter().map(|l| l.name.clone()).collect();
    let mut total_restored: u64 = 0;

    let restore_res: Result<(), String> = (|| {
        for selection in selections {
            let entry_name = backup_entry_for_library(&metadata, &selection.library_name);
            if !is_database_entry_name(&entry_name) {
                continue;
            }
            let Some(entry_index) = archive.index_for_name(&entry_name) else {
                continue;
            };
            let mut entry = archive
                .by_index(entry_index)
                .map_err(|e| format!("Failed to read zip entry '{entry_name}': {e}"))?;

            let remaining = MAX_RESTORE_TOTAL_BYTES.saturating_sub(total_restored);
            if remaining == 0 {
                return Err("Backup restore exceeds the total size limit.".to_string());
            }
            let allowed = MAX_RESTORE_ENTRY_BYTES.min(remaining);
            if entry.size() > allowed {
                return Err(format!(
                    "Backup database '{}' exceeds the restore size limit.",
                    selection.library_name
                ));
            }

            let final_lib_name = if selection.should_rename {
                resolve_unique_name(&selection.library_name, &existing_names)
            } else {
                selection.library_name.clone()
            };

            let lib_id = Uuid::new_v4().to_string();
            let now = chrono::Utc::now().timestamp();
            let new_lib = Library {
                id: lib_id.clone(),
                name: final_lib_name.clone(),
                created_at: now,
                state: LibraryState::default(),
                hidden: false,
            };

            let db_path = get_library_db_path_from_config(&config, &lib_id)?;
            let db_path_obj = Path::new(&db_path);
            if let Some(parent) = db_path_obj.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create directory for library: {e}"))?;
            }
            let temp_path = db_path_obj.with_file_name(format!(".{lib_id}.restore.tmp"));
            let write_result = (|| -> Result<u64, String> {
                let mut out = fs::File::create(&temp_path).map_err(|e| {
                    format!("Failed to write database file for '{final_lib_name}': {e}")
                })?;
                let mut header = [0u8; 16];
                entry.read_exact(&mut header).map_err(|_| {
                    format!("Backup entry '{entry_name}' is not a valid SQLite database")
                })?;
                if &header != b"SQLite format 3\0" {
                    return Err(format!(
                        "Backup entry '{entry_name}' is not a valid SQLite database"
                    ));
                }
                out.write_all(&header).map_err(|e| {
                    format!("Failed to write database file for '{final_lib_name}': {e}")
                })?;
                let copied = copy_stream_limited(&mut entry, &mut out, allowed.saturating_sub(16))?;
                out.flush().map_err(|e| {
                    format!("Failed to write database file for '{final_lib_name}': {e}")
                })?;
                Ok(copied.saturating_add(16))
            })();
            let copied = match write_result {
                Ok(copied) => copied,
                Err(error) => {
                    let _ = fs::remove_file(&temp_path);
                    return Err(error);
                }
            };
            if let Err(error) = fs::rename(&temp_path, db_path_obj) {
                let _ = fs::remove_file(&temp_path);
                return Err(format!(
                    "Failed to write database file for '{final_lib_name}': {error}"
                ));
            }
            total_restored = total_restored.saturating_add(copied);
            written_db_paths.push(db_path_obj.to_path_buf());
            restored_libraries.push(new_lib);
            existing_names.insert(final_lib_name.clone());
            restored_names.push(final_lib_name);
        }

        t_config::update_app_config(|config| {
            config.libraries.extend(restored_libraries);
            Ok(())
        })
    })();

    if let Err(err) = restore_res {
        for path in written_db_paths {
            let _ = fs::remove_file(path);
        }
        return Err(err);
    }

    Ok(RestoreResult {
        restored_count: restored_names.len(),
        restored_names,
    })
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn resolve_unique_name(name: &str, existing: &std::collections::HashSet<String>) -> String {
    if !existing.contains(name) {
        return name.to_string();
    }
    for i in 1..=999 {
        let candidate = format!("{name} ({i})");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    format!("{} ({})", name, rand::random::<u16>())
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("lap-storage-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn migration_waits_for_connections_and_reopens_admission() {
        let lease = DbConnectionLease::acquire().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _guard = DbMigrationGuard::acquire().unwrap();
            ready_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !is_db_migration_in_progress() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(DbConnectionLease::acquire().is_err());
        assert!(ready_rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(lease);
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(DbConnectionLease::acquire().is_err());
        finish_tx.send(()).unwrap();
        worker.join().unwrap();
        let lease = DbConnectionLease::acquire().unwrap();
        // A timed-out migration must also reopen admission without touching storage.
        assert!(DbMigrationGuard::acquire().is_err());
        assert!(!is_db_migration_in_progress());
        drop(lease);
        assert!(DbConnectionLease::acquire().is_ok());
    }

    #[test]
    fn checkpoint_rejects_busy_database_then_copies_committed_data() {
        let source_dir = TestDir::new();
        let target_dir = TestDir::new();
        let source = source_dir.0.join("default.db");
        let writer = rusqlite::Connection::open(&source).unwrap();
        // `PRAGMA journal_mode` and a bare `SELECT` both produce rows, which
        // execute_batch/pragma_update reject; issue them through query_row.
        let _: String = writer
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
            .unwrap();
        writer
            .execute_batch("CREATE TABLE test(value); INSERT INTO test VALUES (1);")
            .unwrap();
        let reader = rusqlite::Connection::open(&source).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM test", [], |row| row.get(0))
            .unwrap();
        writer.execute("INSERT INTO test VALUES (2)", []).unwrap();
        assert!(checkpoint_db(&source).is_err());
        reader.execute_batch("ROLLBACK").unwrap();
        checkpoint_db(&source).unwrap();
        fs::write(target_dir.0.join("default.db-wal"), "stale").unwrap();
        copy_library_database(&source, &target_dir.0, "default").unwrap();
        assert!(source.exists());
        assert!(!target_dir.0.join("default.db-wal").exists());
        let copy = rusqlite::Connection::open(target_dir.0.join("default.db")).unwrap();
        assert_eq!(
            copy.query_row("SELECT COUNT(*) FROM test", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn copy_failure_keeps_source_and_cleanup_failure_is_reported() {
        let source_dir = TestDir::new();
        let target_dir = TestDir::new();
        let source = source_dir.0.join("default.db");
        fs::write(&source, "source data").unwrap();
        // A metadata error (a file used as a directory) must not mean "missing".
        assert!(checkpoint_db(&source.join("default.db")).is_err());
        fs::create_dir(target_dir.0.join("default.db-wal")).unwrap();
        assert!(copy_library_database(&source, &target_dir.0, "default").is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "source data");
        assert_eq!(fs::read_dir(&target_dir.0).unwrap().count(), 1);
        let libraries = AppConfig::default().libraries;
        let warnings = cleanup_old_databases(&target_dir.0, &libraries);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("default.db-wal"));
        assert!(cleanup_old_databases(&source_dir.0, &libraries).is_empty());
        assert!(!source.exists());
    }
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("lap-backup-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Mirrors `backup_databases`: same entry names, same deflate options.
    fn write_backup(path: &Path, libraries: &[(&str, &[u8])], created_at: i64) {
        let file = fs::File::create(path).unwrap();
        let mut zip = ZipWriter::new(file);
        let mut used = std::collections::HashSet::new();
        let entries: Vec<(String, &str, &[u8])> = libraries
            .iter()
            .map(|(name, content)| (backup_entry_name(name, &mut used), *name, *content))
            .collect();
        let info = serde_json::json!({
            "createdAt": created_at,
            "libraries": entries
                .iter()
                .map(|(entry, name, content)| serde_json::json!({
                    "name": name,
                    "dbSize": content.len() as i64,
                    "entry": entry,
                }))
                .collect::<Vec<_>>(),
        });
        zip.start_file("backup-info.json", deflated())
            .unwrap();
        zip.write_all(serde_json::to_string_pretty(&info).unwrap().as_bytes())
            .unwrap();
        for (entry, _, content) in &entries {
            zip.start_file(entry.as_str(), deflated()).unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap();
    }

    fn read_entry(path: &Path, name: &str) -> Vec<u8> {
        let file = fs::File::open(path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        let index = archive.index_for_name(name).unwrap();
        let mut entry = archive.by_index(index).unwrap();
        let mut content = Vec::new();
        entry.read_to_end(&mut content).unwrap();
        content
    }

    fn deflated() -> SimpleFileOptions {
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)
    }

    #[test]
    fn backup_archive_round_trips_metadata_and_databases() {
        let dir = TempDir::new();
        let path = dir.0.join("backup.zip");
        let first = b"SQLite format 3\0first library".to_vec();
        let second = vec![7u8; 64 * 1024];
        write_backup(
            &path,
            &[("Trip 2024", &first), ("Raw/Archive", &second)],
            1_700_000_000,
        );

        let meta = parse_backup_file(path.to_str().unwrap()).unwrap();
        assert_eq!(meta.created_at, 1_700_000_000);
        assert_eq!(meta.libraries.len(), 2);
        assert_eq!(meta.libraries[0].name, "Trip 2024");
        assert_eq!(meta.libraries[0].db_size, first.len() as i64);
        assert_eq!(meta.libraries[1].name, "Raw/Archive");
        assert_eq!(meta.libraries[1].db_size, second.len() as i64);

        let first_entry = meta.libraries[0].entry.clone().unwrap();
        let second_entry = meta.libraries[1].entry.clone().unwrap();
        assert_eq!(read_entry(&path, &first_entry), first);
        assert_eq!(read_entry(&path, &second_entry), second);
    }

    #[test]
    fn backup_entry_names_do_not_collide_after_sanitizing() {
        let dir = TempDir::new();
        let path = dir.0.join("collision.zip");
        let first = b"first".to_vec();
        let second = b"second".to_vec();
        write_backup(
            &path,
            &[("Raw/Archive", &first), ("Raw?Archive", &second)],
            1,
        );
        let meta = parse_backup_file(path.to_str().unwrap()).unwrap();
        assert_eq!(meta.libraries.len(), 2);
        let first_entry = meta.libraries[0].entry.clone().unwrap();
        let second_entry = meta.libraries[1].entry.clone().unwrap();
        assert_ne!(first_entry, second_entry);
        assert_eq!(backup_entry_for_library(&meta, "Raw/Archive"), first_entry);
        assert_eq!(backup_entry_for_library(&meta, "Raw?Archive"), second_entry);
        assert_eq!(read_entry(&path, &first_entry), first);
        assert_eq!(read_entry(&path, &second_entry), second);
    }

    #[test]
    fn legacy_backup_metadata_without_entry_uses_sanitized_name() {
        let meta = BackupMetaData {
            created_at: 0,
            libraries: vec![BackupMetaLibrary {
                name: "Raw/Archive".to_string(),
                db_size: 0,
                entry: None,
                entry_name: None,
            }],
        };
        assert_eq!(
            backup_entry_for_library(&meta, "Raw/Archive"),
            "Raw_Archive.db"
        );
    }

    #[test]
    fn backup_destination_cannot_overwrite_sources() {
        let dir = TempDir::new();
        let source = dir.0.join("default.db");
        let config = dir.0.join("app-config.json");
        fs::write(&source, "db").unwrap();
        fs::write(&config, "{}").unwrap();
        let protected = vec![source.clone(), config.clone()];
        assert!(ensure_backup_destination_is_safe(source.to_str().unwrap(), &protected).is_err());
        assert!(ensure_backup_destination_is_safe(config.to_str().unwrap(), &protected).is_err());
        assert!(ensure_backup_destination_is_safe(dir.0.to_str().unwrap(), &protected).is_err());
        let dest = dir.0.join("backup.zip");
        assert!(ensure_backup_destination_is_safe(dest.to_str().unwrap(), &protected).is_ok());
    }

    #[test]
    fn restore_stream_limit_rejects_oversized_entries() {
        let mut reader = std::io::Cursor::new(vec![1u8; 5]);
        let mut writer = Vec::new();
        assert!(copy_stream_limited(&mut reader, &mut writer, 4).is_err());
        let mut reader = std::io::Cursor::new(vec![1u8; 4]);
        let mut writer = Vec::new();
        assert_eq!(copy_stream_limited(&mut reader, &mut writer, 4).unwrap(), 4);
        assert_eq!(writer.len(), 4);
    }
}
