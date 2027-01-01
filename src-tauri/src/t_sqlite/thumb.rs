use super::*;

/// Max bound parameters per `IN (...)` statement. SQLite's default
/// `SQLITE_MAX_VARIABLE_NUMBER` is 32766; 900 leaves ample headroom for
/// additional query parameters and matches the catalog's other batched `IN`
/// queries so arbitrarily large id sets can never hit "too many SQL variables".
const SQL_IN_CHUNK: usize = 900;

impl AThumb {
    const CACHE_EXTENSIONS: [&'static str; 6] = ["jpg", "png", "gif", "webp", "bmp", "avif"];
    // Cache files are written before their database row is updated. Keep recent
    // unreferenced files so maintenance cannot race thumbnail generation.
    const CLEANUP_MIN_FILE_AGE: Duration = Duration::from_secs(5 * 60);

    pub(super) fn cache_extension(data: &[u8]) -> Option<&'static str> {
        match crate::t_protocol::detect_image_mime(data) {
            "image/jpeg" if data.ends_with(&[0xFF, 0xD9]) => Some("jpg"),
            "image/png" => Some("png"),
            "image/gif" => Some("gif"),
            "image/webp" => Some("webp"),
            "image/bmp" => Some("bmp"),
            "image/avif" if !cfg!(target_os = "linux") => Some("avif"),
            _ => None,
        }
    }

    pub(super) fn small_original_thumbnail(file_path: &str, orientation: i32, thumbnail_size: u32) -> Option<Vec<u8>> {
        // Backend consumers expect cached pixels to have the source orientation applied.
        if matches!(orientation, 2..=8) {
            return None;
        }
        // Avoid reading unsupported originals twice before decoding them.
        let extension = Path::new(file_path).extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(extension.as_str(), "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "gif" | "webp" | "bmp" | "avif")
            || (cfg!(target_os = "linux") && extension == "avif")
        {
            return None;
        }
        let (width, height) = t_image::get_image_dimensions(file_path).ok()?;
        if !(1..=thumbnail_size).contains(&width) || !(1..=thumbnail_size).contains(&height) {
            return None;
        }
        let data = fs::read(file_path).ok()?;
        Self::cache_extension(&data).map(|_| data)
    }

    pub(super) fn generation_lock_key(file_id: i64, _thumbnail_size: u32) -> String {
        // A file has one active thumbnail record. Serializing every size for a
        // file prevents an older in-flight request from overwriting a newer
        // thumbnail-size selection.
        file_id.to_string()
    }

    pub(crate) fn with_generation_guard<T>(
        id: i64,
        size: u32,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _guard = Self::acquire_generation_guard(id, size);
        action()
    }

    pub(super) fn acquire_generation_guard(file_id: i64, thumbnail_size: u32) -> ThumbGenerationGuard {
        let key = Self::generation_lock_key(file_id, thumbnail_size);
        let locks = thumb_generation_locks();
        let mut active = locks.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        loop {
            if !active.contains(&key) {
                active.insert(key.clone());
                return ThumbGenerationGuard { key };
            }

            active = locks
                .available
                .wait(active)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub(crate) fn try_begin_background_task(file_id: i64, thumbnail_size: u32) -> bool {
        let key = Self::generation_lock_key(file_id, thumbnail_size);
        let Ok(mut tasks) = thumb_background_tasks().lock() else {
            return false;
        };
        if tasks.contains(&key) {
            return false;
        }
        tasks.insert(key);
        true
    }

    pub(crate) fn finish_background_task(file_id: i64, thumbnail_size: u32) {
        let key = Self::generation_lock_key(file_id, thumbnail_size);
        if let Ok(mut tasks) = thumb_background_tasks().lock() {
            tasks.remove(&key);
        }
    }

    pub(super) fn now_ts() -> i64 {
        chrono::Utc::now().timestamp()
    }

    pub(super) fn get_source_mtime(file_path: &str) -> Option<i64> {
        fs::metadata(file_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }

    pub(super) fn get_current_library_id() -> String {
        t_config::current_library_id().unwrap_or_else(|_| "default".to_string())
    }

    pub(super) fn build_thumb_key(
        library_id: &str,
        file_id: i64,
        thumbnail_size: u32,
        source_mtime: Option<i64>,
        orientation: i32,
        raw_thumbnail_source: Option<RawDisplayOptions>,
    ) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"lap-thumb-v3");
        hasher.update(library_id.as_bytes());
        // `file_id` keeps distinct files apart. The former content fingerprint
        // alone hashed (size, mtime seconds, tier, orientation), so two different
        // photos copied in the same second with equal byte sizes shared one
        // shard key (athumbs had 1000 keys but the shard only 999 rows, and one
        // file could display the other's thumbnail). `file_id` is stable across
        // renames/moves inside a library while the source is re-read on edits.
        hasher.update(&file_id.to_le_bytes());
        let source_size = open_conn()
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT size FROM afiles WHERE id = ?1",
                    params![file_id],
                    |row| row.get::<_, i64>(0),
                )
                .ok()
            })
            .unwrap_or_default();
        hasher.update(&source_size.to_le_bytes());
        hasher.update(&thumbnail_size.to_le_bytes());
        let orientation = if raw_thumbnail_source.is_some() && orientation == 0 { 1 } else { orientation };
        hasher.update(&orientation.to_le_bytes());
        hasher.update(&source_mtime.unwrap_or_default().to_le_bytes());
        if let Some(prefer_embedded) = raw_thumbnail_source {
            hasher.update(prefer_embedded.cache_tag().as_bytes());
            if let Some(companion) = crate::t_raw_display::paired_file(file_id, prefer_embedded) {
                hasher.update(&companion.id.unwrap_or_default().to_le_bytes());
                if let Some(path) = companion.file_path.as_deref() {
                    hasher.update(path.as_bytes());
                    if let Ok(metadata) = fs::metadata(path) {
                        hasher.update(&metadata.len().to_le_bytes());
                        let modified = metadata.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
                        hasher.update(&modified.map_or_default(|time| time.as_nanos()).to_le_bytes());
                    }
                }
            }
        }
        let hash = hasher.finalize().to_hex().to_string();
        match raw_thumbnail_source {
            Some(options) => format!("{}{}", if options.embedded() { if options.auto_bright { 'b' } else { 'e' } } else if options.auto_bright { 'a' } else { 'r' }, hash),
            None => hash,
        }
    }

    pub(super) fn get_file_album_id(file_id: i64) -> Result<Option<i64>, String> {
        AFile::get_file_info(file_id)
            .map(|file| file.and_then(|f| f.album_id))
            .map_err(|e| e.to_string())
    }

    pub(super) fn get_thumb_cache_path_for_key(
        library_id: &str,
        album_id: i64,
        thumb_key: &str,
        extension: &str,
    ) -> Result<PathBuf, String> {
        if thumb_key.len() < 2 {
            return Err("Invalid thumbnail cache key".to_string());
        }

        let cache_root = crate::t_cache_storage::root()?
            .join(library_id)
            .join(album_id.to_string());
        Ok(cache_root
            .join(&thumb_key[0..2])
            .join(format!("{thumb_key}.{extension}")))
    }

    pub(super) fn read_thumb_cache_bytes(
        library_id: &str,
        album_id: i64,
        thumb_key: &str,
        preferred_extension: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        let _cache_access = crate::t_cache_storage::access()?;
        for extension in std::iter::once(preferred_extension)
            .chain(Self::CACHE_EXTENSIONS.into_iter().filter(|ext| *ext != preferred_extension))
        {
            let path =
                Self::get_thumb_cache_path_for_key(library_id, album_id, thumb_key, extension)?;
            let data = match fs::read(path) {
                Ok(data) => data,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.to_string()),
            };
            if Self::cache_extension(&data) == Some(extension) {
                return Ok(Some(data));
            }
        }
        Ok(None)
    }

    pub(super) fn delete_thumb_cache_for_key(
        library_id: &str,
        album_id: i64,
        thumb_key: &str,
    ) {
        let Ok(_cache_access) = crate::t_cache_storage::access() else { return; };
        for extension in Self::CACHE_EXTENSIONS {
            if let Ok(path) =
                Self::get_thumb_cache_path_for_key(library_id, album_id, thumb_key, extension)
            {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// Remove cache files no longer referenced by the target library's `athumbs`
    /// table. When `library_id` is None (or empty), falls back to the current
    /// library. Only thumbnail files under that library's cache directory and
    /// older than `CLEANUP_MIN_FILE_AGE` are considered.
    pub fn clean_unused_cache(library_id: Option<&str>) -> Result<ThumbnailCacheCleanupResult, String> {
        // Resolve target library: explicit id (any library) or current (legacy behavior).
        let target_library_id = match library_id {
            Some(id) if !id.is_empty() => {
                crate::t_config::validate_registered_library_id(id)?;
                id.to_string()
            }
            _ => Self::get_current_library_id(),
        };

        // Read referenced thumb_keys from the target library's DB. When it's the
        // current library, reuse the pooled connection; otherwise open a transient
        // connection to that library's DB file (same pattern as get_library_info).
        let referenced_keys: HashSet<String> = if target_library_id == Self::get_current_library_id() {
            let conn = open_conn()?;
            let mut stmt = conn
                .prepare("SELECT thumb_key FROM athumbs WHERE thumb_key IS NOT NULL")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            rows.map(|row| row.map_err(|e| e.to_string()))
                .collect::<Result<HashSet<String>, String>>()?
        } else {
            let _lease = t_storage::DbConnectionLease::acquire()?;
            let db_path = crate::t_storage::get_library_db_path(&target_library_id)?;
            let conn = rusqlite::Connection::open(&db_path)
                .map_err(|e| format!("Failed to open library DB: {e}"))?;
            let mut stmt = conn
                .prepare("SELECT thumb_key FROM athumbs WHERE thumb_key IS NOT NULL")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            rows.map(|row| row.map_err(|e| e.to_string()))
                .collect::<Result<HashSet<String>, String>>()?
        };

        let _cache_access = crate::t_cache_storage::access()?;
        let cache_root = crate::t_cache_storage::root()?.join(&target_library_id);
        if !cache_root.is_dir() {
            return Ok(ThumbnailCacheCleanupResult {
                files_removed: 0,
                bytes_freed: 0,
            });
        }

        let mut result = ThumbnailCacheCleanupResult {
            files_removed: 0,
            bytes_freed: 0,
        };
        for entry in WalkDir::new(cache_root).into_iter().filter_map(std::result::Result::ok) {
            if !entry.file_type().is_file()
                || !entry.path().extension().and_then(|ext| ext.to_str())
                    .is_some_and(|ext| Self::CACHE_EXTENSIONS.contains(&ext))
            {
                continue;
            }

            let Some(thumb_key) = entry.path().file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if referenced_keys.contains(thumb_key) {
                continue;
            }

            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let is_old_enough = metadata
                .modified()
                .ok()
                .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                .is_some_and(|age| age >= Self::CLEANUP_MIN_FILE_AGE);
            if !is_old_enough {
                continue;
            }

            let byte_count = metadata.len();
            if fs::remove_file(entry.path()).is_ok() {
                result.files_removed += 1;
                result.bytes_freed += byte_count;
            }
        }

        Ok(result)
    }

    pub(super) fn relocate_thumb_cache_for_key(
        library_id: &str,
        thumb_key: &str,
        old_album_id: i64,
        new_album_id: i64,
    ) -> Result<(), String> {
        let _cache_access = crate::t_cache_storage::access()?;
        for extension in Self::CACHE_EXTENSIONS {
            let old_path = Self::get_thumb_cache_path_for_key(
                library_id,
                old_album_id,
                thumb_key,
                extension,
            )?;
            if !old_path.exists() {
                continue;
            }

            let new_path = Self::get_thumb_cache_path_for_key(
                library_id,
                new_album_id,
                thumb_key,
                extension,
            )?;
            if let Some(parent) = new_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }

            if fs::rename(&old_path, &new_path).is_err() {
                fs::copy(&old_path, &new_path).map_err(|e| e.to_string())?;
                let _ = fs::remove_file(old_path);
            }
        }
        Ok(())
    }

    pub fn get_thumb_keys_in_subtree(folder_path: &str) -> Result<Vec<String>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT t.thumb_key FROM athumbs t
                 JOIN afiles a ON t.file_id = a.id
                 JOIN afolders b ON a.folder_id = b.id
                 WHERE t.thumb_key IS NOT NULL AND (b.path = ?1 OR b.path LIKE ?2 ESCAPE '\\')",
            )
            .map_err(|e| e.to_string())?;
        let pattern = subtree_like_pattern(folder_path);
        let rows = stmt
            .query_map(params![folder_path, pattern], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        rows.map(|row| row.map_err(|e| e.to_string())).collect()
    }

    pub fn relocate_for_thumb_keys(thumb_keys: &[String], old_album_id: i64, new_album_id: i64) {
        if old_album_id == new_album_id {
            return;
        }

        let library_id = Self::get_current_library_id();
        for thumb_key in thumb_keys {
            if let Err(error) =
                Self::relocate_thumb_cache_for_key(&library_id, thumb_key, old_album_id, new_album_id)
            {
                crate::t_log::lap_warn!("Error while relocating folder thumbnail cache: {error}");
            }
        }
    }

    pub fn relocate_for_file(
        file_id: i64,
        old_album_id: i64,
        new_album_id: i64,
    ) -> Result<(), String> {
        if old_album_id == new_album_id {
            return Ok(());
        }

        let Some(thumb_key) = Self::fetch_thumb_key(file_id)? else {
            return Ok(());
        };
        let library_id = Self::get_current_library_id();
        Self::relocate_thumb_cache_for_key(&library_id, &thumb_key, old_album_id, new_album_id)
    }

    /// Create a new thumbnail struct
    pub(super) fn new_for_library(
        file_id: i64,
        file_path: &str,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        prefer_embedded_raw_thumbnail: RawDisplayOptions,
        library_id: &str,
        known_duration: Option<u64>,
        seek_percent: Option<u8>,
        force_jpeg: bool,
    ) -> Result<Option<Self>, String> {
        if !t_utils::content_readable(file_path) {
            return Self::fetch_for_library(file_id, library_id);
        }
        if file_type == 3 {
            if let Some(companion) = crate::t_raw_display::paired_file(file_id, prefer_embedded_raw_thumbnail) {
                if let (Some(companion_id), Some(path)) = (companion.id, companion.file_path.as_deref()) {
                    if let Ok(Some(mut thumb)) = Self::new_for_library(
                        companion_id, path, 1, i32::try_from(companion.e_orientation.unwrap_or(1)).unwrap_or(1),
                        thumbnail_size, RawDisplayOptions::default(), library_id, None, None, force_jpeg,
                    ) {
                        if thumb.error_code == 0 && thumb.thumb_data.is_some() {
                            thumb.file_id = file_id;
                            thumb.thumb_mtime = Self::get_source_mtime(file_path);
                            thumb.thumb_key = Some(Self::build_thumb_key(library_id, file_id, thumbnail_size,
                                thumb.thumb_mtime, orientation, Some(prefer_embedded_raw_thumbnail)));
                            return Ok(Some(thumb));
                        }
                    }
                }
            }
        }
        let (thumb_data, error_code) = match file_type {
            1 => {
                // image
                let original = (!force_jpeg)
                    .then(|| Self::small_original_thumbnail(file_path, orientation, thumbnail_size))
                    .flatten();
                if let Some(data) = original {
                    (Some(data), 0)
                } else if let Some(ext) = t_utils::get_file_extension(file_path) {
                    match ext.to_lowercase().as_str() {
                        "heic" | "heif" | "hif" => {
                            // heic/heif/hif
                            
                            match crate::t_heif::get_heif_thumbnail(
                                file_path,
                                orientation,
                                thumbnail_size,
                            ) {
                                Ok(Some(data)) => (Some(data), 0),
                                Ok(None) => (None, 1), // empty thumb
                                Err(_) => (None, 1),   // error
                            }
                        }
                        _ => {
                            // other images
                            match t_image::get_image_thumbnail_with_encoding(
                                file_path,
                                orientation,
                                thumbnail_size,
                                force_jpeg,
                            ) {
                                Ok(Some(data)) => (Some(data), 0),
                                Ok(None) => (None, 1),
                                Err(_) => (None, 1),
                            }
                        }
                    }
                } else {
                    (None, 1)
                }
            }
            2 => {
                // video
                match t_video::get_video_thumbnail_sync(
                    file_path,
                    thumbnail_size,
                    known_duration,
                    seek_percent,
                ) {
                    Ok(Some(data)) => (Some(data), 0),
                    Ok(None) => (None, 1),
                    Err(_) => (None, 1),
                }
            }
            3 => {
                // raw image
                match t_image::get_raw_thumbnail(
                    file_path,
                    orientation,
                    thumbnail_size,
                    prefer_embedded_raw_thumbnail,
                ) {
                    Ok(Some(data)) => (Some(data), 0),
                    Ok(None) => (None, 1),
                    Err(_) => (None, 1),
                }
            }
            _ => (None, 1),
        };

        let thumb_mtime = Self::get_source_mtime(file_path);
        // Retain the policy key on RAW failures too, so another policy retries
        // while repeated requests for the same broken source remain cached.
        let thumb_key = (file_type == 3 || thumb_data.is_some()).then(|| {
            Self::build_thumb_key(
                library_id,
                file_id,
                thumbnail_size,
                thumb_mtime,
                orientation,
                (file_type == 3).then_some(prefer_embedded_raw_thumbnail),
            )
        });

        Ok(Some(Self {
            id: None,
            file_id,
            error_code,
            thumb_data,
            thumb_key,
            thumb_mtime,
            thumb_size: Some(thumbnail_size as i64),
            updated_at: Some(Self::now_ts()),
            avg_color: None,
            thumb_data_base64: None,
        }))
    }

    // pub fn new(
    //     file_id: i64,
    //     file_path: &str,
    //     file_type: i64,
    //     orientation: i32,
    //     thumbnail_size: u32,
    // ) -> Result<Option<Self>, String> {
    //     let library_id = Self::get_current_library_id();
    //     Self::new_for_library(
    //         file_id,
    //         file_path,
    //         file_type,
    //         orientation,
    //         thumbnail_size,
    //         &library_id,
    //     )
    // }

    /// Move pixels to the sharded store when the row carries both a key and
    /// data; returns `true` when the caller must clear `thumb_data` before
    /// writing the metadata row. The pixels live outside the catalog so list
    /// queries stay fast and dropping the cache never changes catalog state.
    pub(super) fn store_thumb_pixels(library_id: &str, thumb: &Self) -> Result<bool, String> {
        if let (Some(key), Some(data)) = (thumb.thumb_key.as_deref(), thumb.thumb_data.as_deref()) {
            let tier = thumb_tier(thumb.thumb_size.unwrap_or(0));
            crate::t_thumb_store::put(library_id, key, tier, data).map_err(|error| {
                format!("Failed to store thumbnail in sharded store: {error}")
            })?;
            return Ok(true);
        }
        Ok(false)
    }

    /// insert a thumbnail into db immediately (synchronous paths / tests)
    #[cfg(test)]
    pub(super) fn insert(&self) -> Result<usize, String> {
        let library_id = Self::get_current_library_id();
        let mut row = self.clone();
        if Self::store_thumb_pixels(&library_id, self)? {
            row.thumb_data = None;
        }
        let conn = open_conn()?;
        insert_thumb_with_conn(&conn, &row).map_err(|e| e.to_string())
    }

    fn encode_output_bytes(mut thumb: Self) -> Self {
        thumb.thumb_data_base64 = thumb
            .thumb_data
            .as_ref()
            // Other cache formats use the thumbnail protocol, which sends their MIME type.
            .filter(|data| matches!(Self::cache_extension(data), Some("jpg" | "png")))
            .map(|data| general_purpose::STANDARD.encode(data));
        thumb
    }

    fn hydrate_with_catalog_entry(
        mut thumb: Self,
        catalog_entry: Option<(&Option<i64>, Option<&str>)>,
        library_id: &str,
    ) -> Result<Self, String> {
        if thumb.thumb_data.is_none() {
            if let (Some(key), Some((Some(album_id), file_path))) = (thumb.thumb_key.as_ref(), catalog_entry) {
                let extension = if file_path.is_some_and(t_image::should_use_png_thumbnail) { "png" } else { "jpg" };
                thumb.thumb_data =
                    Self::read_thumb_cache_bytes(library_id, *album_id, key, extension)?;
            }
        }
        Ok(Self::encode_output_bytes(thumb))
    }

    pub(super) fn hydrate_output_bytes_for_library(thumb: Self, library_id: &str) -> Result<Self, String> {
        if thumb.thumb_data.is_some() {
            return Ok(Self::encode_output_bytes(thumb));
        }
        let catalog = if thumb.thumb_key.is_some() {
            AFile::get_file_info(thumb.file_id)?
        } else {
            None
        };
        let entry = catalog
            .as_ref()
            .map(|file| (&file.album_id, file.file_path.as_deref()));
        Self::hydrate_with_catalog_entry(thumb, entry, library_id)
    }

    pub(crate) fn cached_montage_bytes(file_id: i64, path: &str, orientation: i32, options: RawDisplayOptions) -> Option<Vec<u8>> {
        let thumb = Self::fetch(file_id).ok()??;
        if thumb.error_code != 0 || thumb.is_stale(path) || thumb.raw_display_is_stale(path, orientation, options) {
            return None;
        }
        thumb.thumb_data
    }

    /// fetch a thumbnail from db by file_id
    pub(crate) fn fetch_record(file_id: i64) -> Result<Option<(Self, bool)>, String> {
        if let Err(error) = flush_pending_thumb_upserts() {
            crate::t_log::lap_warn!("thumb upsert flush before record read failed: {error}");
        }
        Self::fetch_record_on(&*open_conn()?, file_id)
    }

    pub(super) fn fetch_record_on(conn: &Connection, file_id: i64) -> Result<Option<(Self, bool)>, String> {
        conn.query_row(
            "SELECT id,file_id,error_code,thumb_key,thumb_mtime,thumb_size,updated_at,
            COALESCE(length(thumb_data),0)>0, avg_color FROM athumbs WHERE file_id=?1",
            [file_id],
            |row| {
                Ok((
                    Self {
                        id: row.get(0)?,
                        file_id: row.get(1)?,
                        error_code: row.get(2)?,
                        thumb_key: row.get(3)?,
                        thumb_mtime: row.get(4)?,
                        thumb_size: row.get(5)?,
                        updated_at: row.get(6)?,
                        avg_color: row.get(8)?,
                        thumb_data: None,
                        thumb_data_base64: None,
                    },
                    row.get(7)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub(crate) fn mark_stale(file_id: i64) -> Result<(), String> {
        Self::mark_stale_on(&*open_conn()?, file_id)
    }

    pub(super) fn mark_stale_on(conn: &Connection, file_id: i64) -> Result<(), String> {
        conn.execute(
            "UPDATE athumbs SET thumb_mtime=NULL WHERE file_id=?1",
            [file_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(super) fn cache_path_present(path: &Path) -> Result<bool, String> {
        match fs::metadata(path) {
            Ok(info) => Ok(info.is_file() && info.len() > 0),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }

    pub(crate) fn auto_repair_allowed(file: &AFile, size: u32, options: RawDisplayOptions) -> bool {
        let (Some(id), Some(path)) = (file.id, file.file_path.as_deref()) else {
            return false;
        };
        let key = refresh_failure_key("thumbnail", id);
        let exists = REFRESH_FAILURES
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .is_ok_and(|failures| failures.contains_key(&key));
        !exists
            || recent_refresh_failure(
                &key,
                &Self::failure_version(
                    id,
                    path,
                    size,
                    i32::try_from(file.e_orientation.unwrap_or(1)).unwrap_or(1),
                    options,
                ),
            )
            .is_none()
    }

    pub(super) fn cache_file_present(
        &self,
        file: &AFile,
        library_id: &str,
        has_blob: bool,
    ) -> Result<bool, String> {
        if has_blob {
            return Ok(true);
        }
        let (Some(album), Some(key)) = (file.album_id, self.thumb_key.as_deref()) else {
            return Ok(false);
        };
        // New thumbnails live only in the sharded store (thumb_data stays NULL in
        // athumbs). Check the shard before the legacy per-file cache, otherwise
        // every rescan treats every shard-backed thumbnail as missing.
        if let Some(size) = self.thumb_size {
            if crate::t_thumb_store::contains(library_id, key, thumb_tier(size)) {
                return Ok(true);
            }
        }
        let _access = crate::t_cache_storage::access()?;
        for ext in Self::CACHE_EXTENSIONS {
            let path = Self::get_thumb_cache_path_for_key(library_id, album, key, ext)?;
            if Self::cache_path_present(&path)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn failure_version(
        file_id: i64,
        path: &str,
        size: u32,
        orientation: i32,
        options: RawDisplayOptions,
    ) -> String {
        format!(
            "{}:{}",
            source_version(path),
            Self::build_thumb_key(
                &t_config::current_library_id().unwrap_or_default(),
                file_id,
                size,
                Self::get_source_mtime(path),
                orientation,
                (t_utils::get_file_type(path) == Some(3)).then_some(options)
            )
        )
    }

    pub(crate) fn needs_refresh(
        file: &AFile,
        size: u32,
        options: RawDisplayOptions,
    ) -> Result<bool, String> {
        let Some(path) = file.file_path.as_deref() else {
            return Ok(false);
        };
        if !file.album_accessible || !t_utils::content_readable(path) {
            return Ok(false);
        }
        let id = file.id.ok_or("File id missing")?;
        let Some((thumb, has_blob)) = Self::fetch_record(id)? else {
            return Ok(true);
        };
        if thumb.error_code != 0 {
            return Ok(true);
        }
        if thumb.is_stale(path) {
            return Ok(true);
        }
        if thumb.thumb_size != Some(size as i64) {
            return Ok(true);
        }
        if thumb.raw_display_is_stale(path, i32::try_from(file.e_orientation.unwrap_or(1)).unwrap_or(1), options) {
            return Ok(true);
        }
        Ok(!thumb.cache_file_present(file, &Self::get_current_library_id(), has_blob)?)
    }

    pub fn fetch(file_id: i64) -> Result<Option<Self>, String> {
        let library_id = Self::get_current_library_id();
        Self::fetch_for_library(file_id, &library_id)
    }

    pub fn fetch_for_library(file_id: i64, library_id: &str) -> Result<Option<Self>, String> {
        // Read-your-writes: batched metadata upserts must land before a read.
        if let Err(error) = flush_pending_thumb_upserts() {
            crate::t_log::lap_warn!("thumb upsert flush before read failed: {error}");
        }
        let conn = open_conn()?;
        let result = conn
            .query_row(
                "SELECT id, file_id, error_code, thumb_data, thumb_key, thumb_mtime, thumb_size, updated_at, avg_color
                FROM athumbs WHERE file_id = ?1",
                params![file_id],
                |row| {
                    Ok(Self {
                        id: Some(row.get(0)?),
                        file_id: row.get(1)?,
                        error_code: row.get(2)?,
                        thumb_data: row.get(3)?,
                        thumb_key: row.get(4)?,
                        thumb_mtime: row.get(5)?,
                        thumb_size: row.get(6)?,
                        updated_at: row.get(7)?,
                        avg_color: row.get(8)?,
                        thumb_data_base64: None,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        result
            .map(|mut thumb| {
                // Pixels live in the sharded store now; only rows written by an
                // older build still carry them inline in `athumbs.thumb_data`.
                if thumb.thumb_data.is_none() && thumb.error_code == 0 {
                    if let (Some(key), Some(size)) = (thumb.thumb_key.clone(), thumb.thumb_size) {
                        thumb.thumb_data =
                            crate::t_thumb_store::get(library_id, &key, u32::try_from(size.max(0)).unwrap_or(u32::MAX));
                    }
                }
                Self::hydrate_output_bytes_for_library(thumb, library_id)
            })
            .transpose()
    }

    pub fn fetch_many(file_ids: &[i64]) -> Result<HashMap<i64, Self>, String> {
        let library_id = Self::get_current_library_id();
        Self::fetch_many_for_library(file_ids, &library_id)
    }

    pub fn fetch_many_for_library(
        file_ids: &[i64],
        library_id: &str,
    ) -> Result<HashMap<i64, Self>, String> {
        if file_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let conn = open_conn()?;
        let mut records: Vec<Self> = Vec::with_capacity(file_ids.len());
        for ids in file_ids.chunks(SQL_IN_CHUNK) {
            let placeholders = std::iter::repeat_n("?", ids.len())
                .collect::<Vec<_>>()
                .join(",");
            let query = format!(
                "SELECT id, file_id, error_code, thumb_data, thumb_key, thumb_mtime, thumb_size, updated_at, avg_color
                FROM athumbs WHERE file_id IN ({placeholders})"
            );
            let mut stmt = conn.prepare_cached(&query).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params_from_iter(ids.iter()), |row| {
                    Ok(Self {
                        id: Some(row.get(0)?),
                        file_id: row.get(1)?,
                        error_code: row.get(2)?,
                        thumb_data: row.get(3)?,
                        thumb_key: row.get(4)?,
                        thumb_mtime: row.get(5)?,
                        thumb_size: row.get(6)?,
                        updated_at: row.get(7)?,
                        avg_color: row.get(8)?,
                        thumb_data_base64: None,
                    })
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                records.push(row.map_err(|e| e.to_string())?);
            }
        }
        // Same split as the single-row path: pixels come from the sharded
        // store when the catalog row no longer carries them inline. Shard
        // reads are independent file reads, so larger batches read them in
        // parallel instead of serialising on one worker's disk latency.
        let shard_misses: Vec<usize> = records
            .iter()
            .enumerate()
            .filter(|(_, thumb)| thumb.thumb_data.is_none() && thumb.error_code == 0 && thumb.thumb_key.is_some())
            .map(|(index, _)| index)
            .collect();
        if shard_misses.len() > 1 {
            let read_one = |thumb: &Self| -> Option<Vec<u8>> {
                let key = thumb.thumb_key.as_ref()?;
                let size = thumb.thumb_size?;
                crate::t_thumb_store::get(
                    library_id,
                    key,
                    u32::try_from(size.max(0)).unwrap_or(u32::MAX),
                )
            };
            const SHARD_READ_PARALLELISM: usize = 8;
            let mut results: Vec<Option<Vec<u8>>> = Vec::with_capacity(shard_misses.len());
            for chunk in shard_misses.chunks(SHARD_READ_PARALLELISM) {
                let chunk_results: Vec<Option<Vec<u8>>> = std::thread::scope(|scope| {
                    let records = &records;
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|&index| scope.spawn(move || read_one(&records[index])))
                        .collect();
                    handles
                        .into_iter()
                        .map(|handle| handle.join().ok().flatten())
                        .collect()
                });
                results.extend(chunk_results);
            }
            for (slot, index) in results.into_iter().zip(shard_misses.iter()) {
                if let Some(data) = slot {
                    records[*index].thumb_data = Some(data);
                }
            }
        } else {
            for index in shard_misses {
                let thumb = &records[index];
                if let (Some(key), Some(size)) = (thumb.thumb_key.clone(), thumb.thumb_size) {
                    records[index].thumb_data = crate::t_thumb_store::get(
                        library_id,
                        &key,
                        u32::try_from(size.max(0)).unwrap_or(u32::MAX),
                    );
                }
            }
        }
        // Hydrating a shard-backed thumbnail needs the file's album id and path
        // to locate the legacy per-file cache. Batch that lookup instead of one
        // `get_file_info` per row (N+1 on every visible grid page).
        let needs_catalog: Vec<i64> = records
            .iter()
            .filter(|thumb| thumb.thumb_data.is_none() && thumb.thumb_key.is_some())
            .map(|thumb| thumb.file_id)
            .collect();
        let mut catalog: HashMap<i64, (Option<i64>, Option<String>)> = HashMap::new();
        if !needs_catalog.is_empty() {
            // `afiles` stores `name` + `folder_id`; the full path and album come
            // from the joined folder row, matching `AFile::build_base_query`.
            for ids in needs_catalog.chunks(SQL_IN_CHUNK) {
                let placeholders = std::iter::repeat_n("?", ids.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let query = format!(
                    "SELECT a.id, b.album_id, b.path, a.name
                     FROM afiles a
                     LEFT JOIN afolders b ON a.folder_id = b.id
                     WHERE a.id IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(params_from_iter(ids.iter()), |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Option<i64>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    let (id, album_id, folder, name) = row.map_err(|e| e.to_string())?;
                    let file_path = folder
                        .as_deref()
                        .zip(name.as_deref())
                        .map(|(folder, name)| t_utils::get_file_path(folder, name));
                    catalog.insert(id, (album_id, file_path));
                }
            }
        }
        let mut thumbs = HashMap::with_capacity(records.len());
        for thumb in records {
            let file_id = thumb.file_id;
            let entry = catalog
                .get(&file_id)
                .map(|(album_id, file_path)| (album_id, file_path.as_deref()));
            let thumb = Self::hydrate_with_catalog_entry(thumb, entry, library_id)?;
            thumbs.insert(thumb.file_id, thumb);
        }
        Ok(thumbs)
    }

    pub(super) fn raw_display_is_stale(&self, file_path: &str, orientation: i32, options: RawDisplayOptions) -> bool {
        if t_utils::get_file_type(file_path) != Some(3) {
            return false;
        }
        // Preserve offline-library thumbnails; regenerate once the source returns.
        if !std::path::Path::new(file_path).is_file() { return false; }
        let key = Self::build_thumb_key(&Self::get_current_library_id(), self.file_id,
            u32::try_from(self.thumb_size.unwrap_or(512).max(1)).unwrap_or(u32::MAX), Self::get_source_mtime(file_path),
            orientation, Some(options));
        self.thumb_key.as_deref() != Some(key.as_str())
    }

    pub(super) fn is_stale(&self, file_path: &str) -> bool {
        // Scan/refresh checks the requested thumbnail size separately.
        let current_mtime = Self::get_source_mtime(file_path);
        match (self.thumb_mtime, current_mtime) {
            (Some(cached_mtime), Some(source_mtime)) => cached_mtime != source_mtime,
            (None, Some(_)) => true,
            // The album root may have been temporarily renamed outside Lap.
            // Keep existing thumbnails so they work again when the path returns.
            (_, None) => false,
        }
    }

    pub(super) fn fetch_thumb_key(file_id: i64) -> Result<Option<String>, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT thumb_key FROM athumbs WHERE file_id = ?1",
            params![file_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub(super) fn create_cache_backed_thumb_for_library(
        file_id: i64,
        file_path: &str,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        prefer_embedded_raw_thumbnail: RawDisplayOptions,
        library_id: &str,
        known_duration: Option<u64>,
        seek_percent: Option<u8>,
        force_jpeg: bool,
    ) -> Result<Option<Self>, String> {
        // Reading an online-only original would download it; keep whatever is cached.
        if t_utils::is_cloud_only_path(file_path) {
            return Self::fetch_for_library(file_id, library_id);
        }
        let source_version = Self::failure_version(file_id, file_path, thumbnail_size, orientation, prefer_embedded_raw_thumbnail);
        let decode_start = Instant::now();
        let mut athumb = match Self::new_for_library(
            file_id,
            file_path,
            file_type,
            orientation,
            thumbnail_size,
            prefer_embedded_raw_thumbnail,
            library_id,
            known_duration,
            seek_percent,
            force_jpeg,
        ) {
            Ok(Some(athumb)) => athumb,
            _ => Self {
                id: None,
                file_id,
                error_code: 1,
                thumb_data: None,
                thumb_key: None,
                thumb_mtime: Self::get_source_mtime(file_path),
                thumb_size: Some(thumbnail_size as i64),
                updated_at: Some(Self::now_ts()),
                avg_color: None,
                thumb_data_base64: None,
            },
        };
        crate::t_scan_timing::add_thumb_phase_us(
            crate::t_scan_timing::ThumbPhase::Decode,
            u64::try_from(decode_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );

        if source_version != Self::failure_version(file_id, file_path, thumbnail_size, orientation, prefer_embedded_raw_thumbnail) {
            return Err("Source changed during thumbnail generation".into());
        }
        if athumb.error_code == 1 {
            remember_refresh_failure(refresh_failure_key("thumbnail", file_id),
                Self::failure_version(file_id, file_path, thumbnail_size, orientation, prefer_embedded_raw_thumbnail),
                "Thumbnail generation failed".into(), false);
            if Self::fetch_record(file_id)?.is_some_and(|(old, _)| old.error_code == 0) {
                return Ok(Some(athumb));
            }
        }
        if athumb.error_code == 0 {
            if let Ok(mut failures) = REFRESH_FAILURES.get_or_init(|| Mutex::new(HashMap::new())).lock() {
                failures.remove(&refresh_failure_key("thumbnail", file_id));
            }
            // Derive the average-color placeholder while the encoded bytes are
            // in hand: the grid paints it instantly, before the image loads.
            if athumb.avg_color.is_none() {
                if let Some(data) = athumb.thumb_data.as_deref() {
                    let avg_color_start = Instant::now();
                    athumb.avg_color = compute_avg_color(data);
                    crate::t_scan_timing::add_thumb_phase_us(
                        crate::t_scan_timing::ThumbPhase::AvgColor,
                        u64::try_from(avg_color_start.elapsed().as_micros()).unwrap_or(u64::MAX),
                    );
                }
            }
            // Pixels now go straight to the sharded store via insert()
            // (thumbstore::put); a failed shard write is reported instead of
            // falling back to an inline catalog BLOB, so the legacy per-file
            // disk cache is no longer written. Existing fragments are read
            // through the hydrate fallback and moved into shards by startup
            // maintenance.
        }

        // Pixels go to the sharded store; the metadata row is queued for a
        // batched UPSERT. The in-memory thumbnail is returned directly — no
        // read-after-write round trip is needed to answer this request, and any
        // later read flushes the queue first (read-your-writes).
        let mut pending = athumb.clone();
        let shard_start = Instant::now();
        if Self::store_thumb_pixels(library_id, &athumb)? {
            pending.thumb_data = None;
        }
        crate::t_scan_timing::add_thumb_phase_us(
            crate::t_scan_timing::ThumbPhase::ShardPut,
            u64::try_from(shard_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        let queue_start = Instant::now();
        queue_thumb_upsert(library_id, pending);
        crate::t_scan_timing::add_thumb_phase_us(
            crate::t_scan_timing::ThumbPhase::UpsertQueue,
            u64::try_from(queue_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        Ok(Some(Self::encode_output_bytes(athumb)))
    }

    /// Browsing only fills missing cache entries. Source changes and explicit
    /// invalidation markers are consumed by scan/refresh, never by cache reads.
    pub fn get_thumb_if_available(
        file_id: i64,
        file_path: &str,
        force_regenerate: bool,
        album_accessible: bool,
    ) -> Result<Option<Self>, String> {
        Self::fetch(file_id)?
            .map(|thumb| Self::resolve_fetched_thumb_if_available(
                thumb, file_path, force_regenerate, album_accessible,
            ))
            .transpose()
            .map(Option::flatten)
    }

    pub fn resolve_fetched_thumb_if_available(
        thumbnail: Self,
        file_path: &str,
        force_regenerate: bool,
        album_accessible: bool,
    ) -> Result<Option<Self>, String> {
        // Legacy rows have no cache bytes. Let browsing refill them when the original is readable.
        if thumbnail.error_code == 2 {
            return Ok(None);
        }
        if !album_accessible {
            return Ok(Some(thumbnail));
        }
        if t_utils::is_cloud_only_path(file_path) {
            return Ok(Some(thumbnail));
        }
        if force_regenerate {
            return Ok(if t_utils::content_readable(file_path) { None } else { Some(thumbnail) });
        }
        Ok((thumbnail.error_code != 0
            || thumbnail.thumb_data.as_ref().is_some_and(|data| !data.is_empty()))
            .then_some(thumbnail))
    }

    pub fn schedule_background_generation_for_library(
        app_handle: tauri::AppHandle,
        file_id: i64,
        file_path: String,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        prefer_embedded_raw_thumbnail: RawDisplayOptions,
        album_id: i64,
        force_regenerate: bool,
        seek_percent: Option<u8>,
    ) {
        if !t_utils::album_accessible(album_id) {
            return;
        }
        if !Self::try_begin_background_task(file_id, thumbnail_size) {
            return;
        }

        let library_id = Self::get_current_library_id();
        tauri::async_runtime::spawn(async move {
            let Ok(_generation_permit) =
                thumb_background_generation_permits().acquire_owned().await
            else {
                Self::finish_background_task(file_id, thumbnail_size);
                return;
            };
            let event_library = library_id.clone();
            let generated = tauri::async_runtime::spawn_blocking(move || {
                crate::t_cmds::with_current_library(&library_id, || {
                    let had_cache = Self::fetch_record(file_id)?.is_some();
                    let result = Self::get_or_create_thumb(
                        file_id,
                        &file_path,
                        file_type,
                        orientation,
                        thumbnail_size,
                        prefer_embedded_raw_thumbnail,
                        force_regenerate,
                        None,
                        seek_percent,
                        false,
                    )?;
                    Ok((result, had_cache))
                })
            })
            .await;
            if let Ok(Ok((_, had_cache))) = generated {
                if album_id > 0 {
                    let _ = app_handle.emit("thumbnail_ready", serde_json::json!({
                        "library_id": event_library, "album_id": album_id, "file_ids": [file_id], "invalidate": force_regenerate || had_cache, "metadata_changed": false,
                    }));
                }
            }
            Self::finish_background_task(file_id, thumbnail_size);
        });
    }

    /// get or create a thumbnail
    pub(crate) fn refresh_file_and_thumbnail(
        file_id: i64,
        size: u32,
        options: RawDisplayOptions,
        force_metadata: bool,
    ) -> Result<(MetadataRefresh, Option<String>), String> {
        Self::with_generation_guard(file_id, size, || {
            let mut refresh = AFile::refresh_metadata(file_id, force_metadata)?;
            if refresh.skipped {
                return Ok((refresh, None));
            }
            let needed = match Self::needs_refresh(&refresh.file, size, options) {
                Ok(needed) => needed,
                Err(error) => return Ok((refresh, Some(error))),
            };
            let error = if needed {
                let file = &refresh.file;
                match Self::get_or_create_thumb_locked(
                    file_id,
                    file.file_path.as_deref().unwrap_or_default(),
                    file.file_type.unwrap_or(0),
                    i32::try_from(file.e_orientation.unwrap_or(1)).unwrap_or(1),
                    size,
                    options,
                    true,
                    file.duration.map(|d| d as u64),
                    None,
                    false,
                ) {
                    Ok(Some(thumb)) if thumb.error_code != 1 => {
                        refresh.file.has_thumbnail = Some(true);
                        None
                    }
                    Ok(_) => Some("Thumbnail generation failed".into()),
                    Err(error) => Some(error),
                }
            } else {
                None
            };
            Ok((refresh, error))
        })
    }

    pub fn get_or_create_thumb(
        file_id: i64,
        file_path: &str,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        prefer_embedded_raw_thumbnail: RawDisplayOptions,
        force_regenerate: bool,
        known_duration: Option<u64>,
        seek_percent: Option<u8>,
        force_jpeg: bool,
    ) -> Result<Option<Self>, String> {
        let before = Self::fetch_record(file_id)?.and_then(|(t, _)| t.id);
        Self::with_generation_guard(file_id, thumbnail_size, || {
            let file = AFile::get_file_info(file_id)?.ok_or("File not found")?;
            let current = Self::fetch_record(file_id)?.and_then(|(t, _)| t.id);
            Self::get_or_create_thumb_locked(
                file_id,
                file.file_path.as_deref().unwrap_or(file_path),
                file.file_type.unwrap_or(file_type),
                i32::try_from(file.e_orientation.unwrap_or(orientation.max(1) as u32)).unwrap_or(1),
                thumbnail_size,
                prefer_embedded_raw_thumbnail,
                force_regenerate && before == current,
                file.duration.map(|d| d as u64).or(known_duration),
                seek_percent,
                force_jpeg,
            )
        })
    }

    pub(super) fn get_or_create_thumb_locked(
        file_id: i64,
        file_path: &str,
        file_type: i64,
        orientation: i32,
        thumbnail_size: u32,
        options: RawDisplayOptions,
        force: bool,
        duration: Option<u64>,
        seek: Option<u8>,
        force_jpeg: bool,
    ) -> Result<Option<Self>, String> {
        let accessible = Self::get_file_album_id(file_id)?.is_none_or(t_utils::album_accessible);
        if !accessible || !t_utils::content_readable(file_path) {
            return Self::fetch(file_id);
        }
        if !force
            && recent_refresh_failure(
                &refresh_failure_key("thumbnail", file_id),
                &Self::failure_version(file_id, file_path, thumbnail_size, orientation, options),
            )
            .is_some()
        {
            return Self::fetch(file_id);
        }
        if !force {
            if let Some(thumb) = Self::get_thumb_if_available(
                file_id,
                file_path,
                false,
                accessible,
            )? {
                return Ok(Some(thumb));
            }
        }
        Self::create_cache_backed_thumb_for_library(
            file_id,
            file_path,
            file_type,
            orientation,
            thumbnail_size,
            options,
            &Self::get_current_library_id(),
            duration,
            seek,
            force_jpeg,
        )
    }

    pub(super) fn fetch_thumb_identity(file_id: i64) -> Result<Option<(String, Option<i64>)>, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT thumb_key, thumb_size FROM athumbs
             WHERE file_id = ?1 AND thumb_key IS NOT NULL",
            params![file_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// delete a thumbnail from db
    pub fn delete(file_id: i64) -> Result<usize, String> {
        let library_id = Self::get_current_library_id();
        let identity = Self::fetch_thumb_identity(file_id).unwrap_or(None);
        if let Some((key, _)) = identity.as_ref() {
            if let Ok(Some(file)) = AFile::get_file_info(file_id) {
                if let Some(album_id) = file.album_id {
                    Self::delete_thumb_cache_for_key(&library_id, album_id, key);
                }
            }
        }
        let conn = open_conn()?;
        let result = conn
            .execute("DELETE FROM athumbs WHERE file_id = ?1", params![file_id])
            .map_err(|e| e.to_string())?;
        drop(conn);
        if let Some((key, Some(size))) = identity {
            crate::t_thumb_store::remove(&library_id, &key, thumb_tier(size));
        }
        Ok(result)
    }

    /// get the thumbnail count of the folder
    pub fn get_folder_thumb_count(file_type: i64, folder_id: i64) -> Result<i64, String> {
        let conn = open_conn()?;

        let mut conditions: Vec<String> = Vec::new();
        let mut params: Vec<&dyn rusqlite::ToSql> = Vec::new();

        conditions.push("a.folder_id = ?".to_string());
        params.push(&folder_id);
        conditions.push(AFile::live_photo_companion_exclusion_condition());

        if let Some(condition) = AFile::build_browser_file_type_condition(file_type) {
            conditions.push(condition);
        }

        let mut query =
            "SELECT COUNT(b.id) FROM afiles a JOIN athumbs b ON a.id = b.file_id".to_string();
        if !conditions.is_empty() {
            query.push_str(" WHERE ");
            query.push_str(&conditions.join(" AND "));
        }

        let result = conn
            .query_row(&query, rusqlite::params_from_iter(params), |row| row.get(0))
            .map_err(|e| e.to_string())?;

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::t_sqlite::scan_test_support::Catalog;

    #[test]
    fn fetch_many_hydrates_legacy_cache_through_folder_join() {
        let fixture = Catalog::new();
        let (album, folder) = fixture.album("legacy-thumbs", true);
        let folder_id = folder.id.unwrap();
        let album_id = album.id.unwrap();
        let name = "legacy.png";
        let png = [0x89, 0x50, 0x4E, 0x47];
        fs::write(fixture.0.join("legacy-thumbs").join(name), png).unwrap();
        let conn = open_conn().unwrap();
        conn.execute(
            "INSERT INTO afiles(folder_id, name, size, file_type) VALUES(?1, ?2, ?3, 1)",
            params![folder_id, name, png.len() as i64],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        let key = "legacykey";
        conn.execute(
            "INSERT INTO athumbs(file_id, error_code, thumb_key, thumb_mtime, thumb_size, updated_at)
             VALUES(?1, 0, ?2, 0, 512, 0)",
            params![file_id, key],
        )
        .unwrap();
        let library_id = AThumb::get_current_library_id();
        let cache_path =
            AThumb::get_thumb_cache_path_for_key(&library_id, album_id, key, "png").unwrap();
        fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        fs::write(&cache_path, png).unwrap();

        let thumbs = AThumb::fetch_many_for_library(&[file_id], &library_id).unwrap();
        let thumb = thumbs.get(&file_id).expect("thumbnail record returned");
        assert_eq!(thumb.thumb_data.as_deref(), Some(&png[..]));

        let _ = fs::remove_dir_all(crate::t_cache_storage::root().unwrap().join(&library_id));
    }

    #[test]
    fn compute_avg_color_uses_only_opaque_pixels() {
        assert_eq!(compute_avg_color(&[]), None);
        let mut img = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(compute_avg_color(&bytes), Some(0xFF_0000));

        let transparent = image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 0]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(transparent)
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(compute_avg_color(&bytes), None);
    }

    #[test]
    fn get_thumbnail_avg_colors_chunks_beyond_sqlite_variable_limit() {
        let fixture = Catalog::new();
        let (album, folder) = fixture.album("avg-color-chunks", true);
        let folder_id = folder.id.unwrap();
        let _album_id = album.id.unwrap();
        let conn = open_conn().unwrap();
        let count = SQL_IN_CHUNK as i64 + 17;
        let mut ids = Vec::with_capacity(count as usize);
        let tx = conn.unchecked_transaction().unwrap();
        {
            let mut files = tx
                .prepare("INSERT INTO afiles(folder_id, name, size, file_type) VALUES(?1, ?2, 1, 1)")
                .unwrap();
            let mut thumbs = tx
                .prepare("INSERT INTO athumbs(file_id, error_code, avg_color) VALUES(?1, 0, 0x00FF00)")
                .unwrap();
            for index in 1..=count {
                files
                    .execute(params![folder_id, format!("chunk-{index}.jpg")])
                    .unwrap();
                let id = tx.last_insert_rowid();
                thumbs.execute(params![id]).unwrap();
                ids.push(id);
            }
        }
        tx.commit().unwrap();

        let colors = get_thumbnail_avg_colors(&ids);
        assert_eq!(colors.len(), ids.len(), "all chunks must be queried");
        assert!(ids.iter().all(|id| colors.get(id) == Some(&Some(0x00FF00))));
    }

    #[test]
    fn get_thumbnail_avg_colors_backfills_legacy_rows_in_batch() {
        let fixture = Catalog::new();
        let (album, folder) = fixture.album("avg-color-backfill", true);
        let folder_id = folder.id.unwrap();
        let _album_id = album.id.unwrap();
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(8, 8, image::Rgba([12, 34, 56, 255])))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let expected = i64::from(compute_avg_color(&png).unwrap());

        let conn = open_conn().unwrap();
        let mut ids = Vec::new();
        let tx = conn.unchecked_transaction().unwrap();
        {
            let mut files = tx
                .prepare("INSERT INTO afiles(folder_id, name, size, file_type) VALUES(?1, ?2, 1, 1)")
                .unwrap();
            let mut thumbs = tx
                .prepare("INSERT INTO athumbs(file_id, error_code, thumb_data, avg_color) VALUES(?1, 0, ?2, NULL)")
                .unwrap();
            for index in 1..=12 {
                files
                    .execute(params![folder_id, format!("legacy-{index}.png")])
                    .unwrap();
                let id = tx.last_insert_rowid();
                thumbs.execute(params![id, &png]).unwrap();
                ids.push(id);
            }
        }
        tx.commit().unwrap();
        drop(conn);

        let colors = get_thumbnail_avg_colors(&ids);
        assert_eq!(colors.len(), ids.len());
        assert!(ids.iter().all(|id| colors.get(id) == Some(&Some(expected))));
        // Second call must not re-decode: the computed colors are now stored.
        let colors = get_thumbnail_avg_colors(&ids);
        assert!(ids.iter().all(|id| colors.get(id) == Some(&Some(expected))));
        // Drain the queued backfill rows so no later test inherits them.
        flush_pending_thumb_upserts().unwrap();
        assert_eq!(pending_thumb_upsert_count(), 0);
    }
}

// ---------------------------------------------------------------------------
// Batched thumbnail metadata upserts (round2 Task 4)
// ---------------------------------------------------------------------------

pub(crate) const THUMB_UPSERT_BATCH_SIZE: usize = 64;
pub(crate) const THUMB_UPSERT_FLUSH_INTERVAL_MS: u64 = 200;

const THUMB_UPSERT_SQL: &str = "INSERT OR REPLACE INTO athumbs (file_id, error_code, thumb_data, thumb_key, thumb_mtime, thumb_size, updated_at, avg_color) \
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";

#[derive(Debug)]
pub(crate) struct PendingThumbUpsert {
    pub library_id: String,
    pub thumb: AThumb,
}

static THUMB_UPSERT_QUEUE: Mutex<std::collections::VecDeque<PendingThumbUpsert>> =
    Mutex::new(std::collections::VecDeque::new());
static THUMB_UPSERT_QUEUE_LEN: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
/// Serialises whole flush cycles (drain + per-library transactions). Without
/// it a reader whose flush sees an emptied queue could read the catalog while
/// another thread's batch is still uncommitted, breaking read-your-writes;
/// it also keeps two writers from contending for the same SQLite write lock.
static THUMB_UPSERT_FLUSH_LOCK: Mutex<()> = Mutex::new(());

/// Single-connection form of the athumbs UPSERT, kept in one place so the
/// synchronous `insert()` and tests share the exact same SQL as the batch.
#[allow(dead_code)]
pub(crate) fn insert_thumb_with_conn(conn: &Connection, thumb: &AThumb) -> rusqlite::Result<usize> {
    conn.execute(
        THUMB_UPSERT_SQL,
        params![
            thumb.file_id,
            thumb.error_code,
            thumb.thumb_data,
            thumb.thumb_key,
            thumb.thumb_mtime,
            thumb.thumb_size,
            thumb.updated_at,
            thumb.avg_color,
        ],
    )
}

/// Enqueue one metadata write. Flushes inline once the batch is full.
pub(crate) fn queue_thumb_upsert(library_id: &str, thumb: AThumb) {
    let should_flush = {
        let mut queue = match THUMB_UPSERT_QUEUE.lock() {
            Ok(queue) => queue,
            Err(poisoned) => poisoned.into_inner(),
        };
        queue.push_back(PendingThumbUpsert { library_id: library_id.to_string(), thumb });
        THUMB_UPSERT_QUEUE_LEN.store(queue.len(), std::sync::atomic::Ordering::Relaxed);
        queue.len() >= THUMB_UPSERT_BATCH_SIZE
    };
    if should_flush {
        if let Err(error) = flush_pending_thumb_upserts() {
            crate::t_log::lap_warn!("thumb upsert batch flush failed: {error}");
        }
    }
}

pub(crate) fn pending_thumb_upsert_count() -> usize {
    THUMB_UPSERT_QUEUE_LEN.load(std::sync::atomic::Ordering::Relaxed)
}

fn write_thumb_batch(conn: &Connection, thumbs: &[AThumb]) -> Result<(usize, usize), String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let mut written = 0usize;
    let mut skipped = 0usize;
    {
        let mut stmt = tx.prepare(THUMB_UPSERT_SQL).map_err(|e| e.to_string())?;
        for thumb in thumbs {
            match stmt.execute(params![
                thumb.file_id,
                thumb.error_code,
                thumb.thumb_data,
                thumb.thumb_key,
                thumb.thumb_mtime,
                thumb.thumb_size,
                thumb.updated_at,
                thumb.avg_color,
            ]) {
                Ok(_) => written += 1,
                // The file row vanished while the thumbnail was in flight: a
                // foreign-key miss only drops that row, never the batch.
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    skipped += 1;
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok((written, skipped))
}

fn flush_library_thumb_upserts(
    library_id: &str,
    current_library: &str,
    thumbs: &[AThumb],
) -> Result<(usize, usize), String> {
    if library_id == current_library {
        let conn = open_conn()?;
        return write_thumb_batch(&conn, thumbs);
    }
    // Never write another library through the current catalog connection.
    let path = t_storage::get_library_db_path(library_id)?;
    let conn = Connection::open(&path).map_err(|e| e.to_string())?;
    configure_write_connection(&conn)?;
    write_thumb_batch(&conn, thumbs)
}

/// Decode the thumbnail bytes down to a tiny grid and average the pixels
/// into one 0xRRGGBB color. Only fully-opaque pixels count, so transparent
/// corners do not darken the placeholder.
pub(super) fn compute_avg_color(data: &[u8]) -> Option<u32> {
    let image = image::load_from_memory(data).ok()?;
    let tiny = image
        .thumbnail(8, 8)
        .to_rgba8();
    let mut red = 0u64;
    let mut green = 0u64;
    let mut blue = 0u64;
    let mut count = 0u64;
    for pixel in tiny.pixels() {
        if pixel.0[3] < 128 {
            continue;
        }
        red += pixel.0[0] as u64;
        green += pixel.0[1] as u64;
        blue += pixel.0[2] as u64;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let channel = |sum: u64| u32::from((sum / count).min(255) as u8);
    Some((channel(red) << 16) | (channel(green) << 8) | channel(blue))
}

/// Batched average-color lookup for visible grid rows. Rows that have bytes
/// but no stored color yet are backfilled (bounded per call) and queued for
/// the next upsert, so legacy thumbnails gain placeholders without a scan.
pub(crate) fn get_thumbnail_avg_colors(file_ids: &[i64]) -> std::collections::HashMap<i64, Option<i64>> {
    let mut out: std::collections::HashMap<i64, Option<i64>> = std::collections::HashMap::new();
    if file_ids.is_empty() {
        return out;
    }
    {
        let Ok(conn) = open_conn() else {
            return out;
        };
        for ids in file_ids.chunks(SQL_IN_CHUNK) {
            let placeholders = std::iter::repeat_n("?", ids.len())
                .collect::<Vec<_>>()
                .join(",");
            // Only rows with a stored color count as a cache hit; rows with
            // NULL avg_color must fall through to the legacy backfill path.
            let query = format!(
                "SELECT file_id, avg_color FROM athumbs
                 WHERE file_id IN ({placeholders}) AND avg_color IS NOT NULL"
            );
            let Ok(mut stmt) = conn.prepare_cached(&query) else {
                continue;
            };
            let Ok(rows) = stmt.query_map(params_from_iter(ids.iter()), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?))
            }) else {
                continue;
            };
            for row in rows.flatten() {
                out.insert(row.0, row.1);
            }
        }
    }

    // Legacy rows without a stored color are backfilled in one batched fetch
    // (shard reads run in parallel) instead of one `AThumb::fetch` query per
    // file, so a visible grid page never pays an N+1 lookup on first paint.
    const AVG_COLOR_BACKFILL_LIMIT: usize = 64;
    let to_probe: Vec<i64> = file_ids
        .iter()
        .copied()
        .filter(|id| !out.contains_key(id))
        .take(AVG_COLOR_BACKFILL_LIMIT)
        .collect();
    if to_probe.is_empty() {
        return out;
    }
    let library_id = AThumb::get_current_library_id();
    let fetched = AThumb::fetch_many_for_library(&to_probe, &library_id).unwrap_or_default();
    for file_id in to_probe {
        let Some(thumb) = fetched.get(&file_id) else {
            out.insert(file_id, None);
            continue;
        };
        let color = match (thumb.avg_color, thumb.thumb_data.as_deref()) {
            (Some(color), _) => Some(i64::from(color)),
            (None, Some(data)) if thumb.error_code == 0 => compute_avg_color(data).map(i64::from),
            _ => None,
        };
        if thumb.avg_color.is_none() && color.is_some() {
            let mut updated = thumb.clone();
            updated.avg_color = color.map(|value| u32::try_from(value).unwrap_or(0));
            queue_thumb_upsert(&library_id, updated);
        }
        out.insert(file_id, color);
    }
    out
}

/// Rows committed per transaction: large write bursts are split into bounded
/// transactions so a single huge commit cannot spike the WAL or block
/// checkpoints, and the WAL hard pause is honoured between chunks.
pub(crate) const THUMB_UPSERT_TX_CHUNK: usize = 64;

fn restore_pending_thumb_upserts(items: Vec<PendingThumbUpsert>) {
    if items.is_empty() {
        return;
    }
    let mut queue = match THUMB_UPSERT_QUEUE.lock() {
        Ok(queue) => queue,
        Err(poisoned) => poisoned.into_inner(),
    };
    for item in items.into_iter().rev() {
        queue.push_front(item);
    }
    THUMB_UPSERT_QUEUE_LEN.store(queue.len(), std::sync::atomic::Ordering::Relaxed);
}

fn pending_from_groups(groups: &[(String, Vec<AThumb>)], skip_first: usize) -> Vec<PendingThumbUpsert> {
    let mut restore = Vec::new();
    for (index, (library_id, thumbs)) in groups.iter().enumerate() {
        let start = if index == 0 { skip_first } else { 0 };
        for thumb in thumbs.iter().skip(start) {
            restore.push(PendingThumbUpsert {
                library_id: library_id.clone(),
                thumb: thumb.clone(),
            });
        }
    }
    restore
}

/// Flush queued thumbnail metadata in bounded transactions (at most
/// [`THUMB_UPSERT_TX_CHUNK`] rows each), checking the WAL pause between
/// chunks. Rows whose file was deleted are skipped; any other error rolls the
/// current chunk back and restores every unwritten entry (current chunk
/// remainder and later libraries) to the front of the queue so no metadata is
/// lost. When the WAL hard pause engages mid-flush the remaining entries are
/// restored to the queue and the already committed count is returned.
pub(crate) fn flush_pending_thumb_upserts() -> Result<usize, String> {
    let _flush_guard = match THUMB_UPSERT_FLUSH_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let pending: Vec<PendingThumbUpsert> = {
        let mut queue = match THUMB_UPSERT_QUEUE.lock() {
            Ok(queue) => queue,
            Err(poisoned) => poisoned.into_inner(),
        };
        let items = queue.drain(..).collect();
        THUMB_UPSERT_QUEUE_LEN.store(0, std::sync::atomic::Ordering::Relaxed);
        items
    };
    if pending.is_empty() {
        return Ok(0);
    }
    let current_library = AThumb::get_current_library_id();
    let mut groups: Vec<(String, Vec<AThumb>)> = Vec::new();
    for item in pending {
        if let Some((_, thumbs)) = groups.iter_mut().find(|(lib, _)| *lib == item.library_id) {
            thumbs.push(item.thumb);
        } else {
            groups.push((item.library_id, vec![item.thumb]));
        }
    }
    let mut written = 0usize;
    while !groups.is_empty() {
        if crate::t_sqlite::background_writes_paused() {
            restore_pending_thumb_upserts(pending_from_groups(&groups, 0));
            return Ok(written);
        }
        let (library_id, thumbs) = groups.remove(0);
        let mut offset = 0usize;
        while offset < thumbs.len() {
            if offset > 0 && crate::t_sqlite::background_writes_paused() {
                let mut restore: Vec<PendingThumbUpsert> = thumbs[offset..]
                    .iter()
                    .map(|thumb| PendingThumbUpsert {
                        library_id: library_id.clone(),
                        thumb: thumb.clone(),
                    })
                    .collect();
                restore.extend(pending_from_groups(&groups, 0));
                restore_pending_thumb_upserts(restore);
                return Ok(written);
            }
            let end = (offset + THUMB_UPSERT_TX_CHUNK).min(thumbs.len());
            match flush_library_thumb_upserts(&library_id, &current_library, &thumbs[offset..end]) {
                Ok((ok, skipped)) => {
                    written += ok;
                    if skipped > 0 {
                        crate::t_log::lap_warn!(
                            "thumb upsert skipped {skipped} rows whose file no longer exists"
                        );
                    }
                }
                Err(error) => {
                    let mut restore: Vec<PendingThumbUpsert> = thumbs[offset..]
                        .iter()
                        .map(|thumb| PendingThumbUpsert {
                            library_id: library_id.clone(),
                            thumb: thumb.clone(),
                        })
                        .collect();
                    restore.extend(pending_from_groups(&groups, 0));
                    restore_pending_thumb_upserts(restore);
                    return Err(error);
                }
            }
            offset = end;
        }
    }
    Ok(written)
}
