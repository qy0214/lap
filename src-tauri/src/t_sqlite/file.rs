// Moved out of t_sqlite.rs (S11) to keep the catalog module navigable.
use super::*;

type FolderFileStats = HashMap<String, (i64, Option<i64>, i64)>;

/// Minimal file metadata needed to construct a thumbnail backfill job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThumbFileInfo {
    pub file_path: String,
    pub file_type: i64,
    pub e_orientation: i64,
}

impl AFile {
    pub fn get_library_visible_counts(id: Option<&str>) -> Result<LibraryVisibleCounts, String> {
        if let Some(id) = id {
            let _lease = t_storage::DbConnectionLease::acquire()?;
            let db_path = t_storage::get_library_db_path(id)?;
            let conn = Connection::open_with_flags(
                db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            ).map_err(|e| e.to_string())?;
            return Self::get_library_visible_counts_on(&conn);
        }
        // Sidebar counts for the current catalog are hot: key them by db,
        // revision and local date (the "today" bucket depends on the clock).
        let revision = catalog_revision();
        let db_key = catalog_db_key();
        let key = format!("visible|{}", chrono::Local::now().format("%Y-%m-%d"));
        if let Some(value) = cached_visible_counts_at(&db_key, revision, &key) {
            return Ok(value);
        }
        let conn = open_conn()?;
        let value = Self::get_library_visible_counts_on(&conn)?;
        store_visible_counts_at(&db_key, revision, key, value.clone());
        Ok(value)
    }

    pub(super) fn get_library_visible_counts_on(conn: &Connection) -> Result<LibraryVisibleCounts, String> {
        let today = chrono::Local::now().format("%m-%d").to_string();
        let joins = Self::visibility_folder_join();
        let conditions = Self::visibility_core_conditions(crate::t_sqlite_query::SearchScope::Full);
        let query = format!(
            "SELECT COUNT(*),
                COALESCE(SUM(a.is_favorite=1),0),
                COALESCE(SUM(strftime('%m-%d',a.taken_date,'unixepoch','localtime')=?1),0),
                COALESCE(SUM(a.rating>0),0),
                COALESCE(SUM(a.rating=0),0),
                COALESCE(SUM(a.rating=1),0),
                COALESCE(SUM(a.rating=2),0),
                COALESCE(SUM(a.rating=3),0),
                COALESCE(SUM(a.rating=4),0),
                COALESCE(SUM(a.rating=5),0),
                COALESCE(SUM(a.culling_flag=1),0),
                COALESCE(SUM(a.culling_flag=2),0),
                COALESCE(SUM(a.culling_flag=0),0),
                COALESCE(SUM(a.added_at >= ?2),0)
             FROM afiles a {joins}
             WHERE {}",
            conditions.join(" AND ")
        );
        conn.query_row(
            &query,
            params![today, chrono::Utc::now().timestamp() - 30 * 24 * 60 * 60],
            |r| {
                Ok(LibraryVisibleCounts {
                    all: r.get(0)?,
                    favorite: r.get(1)?,
                    today: r.get(2)?,
                    rated: r.get(3)?,
                    unrated: r.get(4)?,
                    rating_1: r.get(5)?,
                    rating_2: r.get(6)?,
                    rating_3: r.get(7)?,
                    rating_4: r.get(8)?,
                    rating_5: r.get(9)?,
                    pick: r.get(10)?,
                    reject: r.get(11)?,
                    unreviewed: r.get(12)?,
                    recently_added: r.get(13)?,
                })
            },
        )
        .map_err(|e| e.to_string())
    }

    #[cfg(test)]
    pub(super) fn new(folder_id: i64, file_path: &str, file_type: i64) -> Result<Self, String> {
        Self::new_with_raw_info(folder_id, file_path, file_type, None)
    }

    /// Catalog entry for an online-only file, built from its directory entry alone.
    fn cloud_stub(folder_id: i64, file_path: &str, file_type: i64, last_scan_time: i64) -> Result<Self, String> {
        let info = t_utils::FileInfo::new(file_path)?;
        Ok(Self {
            folder_id,
            name_pinyin: Some(t_utils::natural_sort_key(&info.file_name.to_lowercase())),
            name: info.file_name,
            size: info.file_size,
            file_type: Some(file_type),
            created_at: info.created,
            modified_at: info.modified,
            inode: Some(info.inode.cast_signed()),
            taken_date: info.modified,
            rating: Some(0),
            culling_flag: Some(0),
            has_tags: Some(false),
            has_faces: Some(0),
            last_scan_time: Some(last_scan_time),
            cloud_only: true,
            metadata_pending: true,
            album_accessible: true,
            album_visible: true,
            ..Default::default()
        })
    }

    /// Follow a rename without reading the file (online-only files).
    pub fn update_path(file_id: i64, file_path: &str, last_scan_time: i64) -> Result<Option<Self>, String> {
        let name = t_utils::get_file_name(file_path);
        let changed = open_conn()?.execute(
            "UPDATE afiles SET name = ?1, name_pinyin = ?2, last_scan_time = ?3, cloud_only = ?4 WHERE id = ?5",
            // A file that vanished since the walk is not online-only.
            params![name, t_utils::natural_sort_key(&name.to_lowercase()), last_scan_time, t_utils::is_cloud_only_path(file_path), file_id],
        ).map_err(|e| e.to_string())?;
        if changed > 0 {
            bump_catalog_revision();
        }
        Self::get_file_info(file_id)
    }

    pub(super) fn new_with_raw_info(folder_id: i64, file_path: &str, file_type: i64, raw_info: Option<t_libraw::RawInfo>) -> Result<Self, String> {
        Self::new_with_raw_info_and_status(folder_id, file_path, file_type, raw_info).map(|(file, _)| file)
    }

    fn new_with_raw_info_and_status(folder_id: i64, file_path: &str, file_type: i64, raw_info: Option<t_libraw::RawInfo>) -> Result<(Self, bool), String> {
        let raw_info = if file_type == 3 {
            raw_info.or_else(|| t_libraw::get_raw_info(file_path).ok())
        } else { None };
        let file_info = t_utils::FileInfo::new(file_path)?;

        // get dimensions and duration based on file type
        let (mut width, mut height, mut duration) = (0u32, 0u32, 0u64);

        let mut icc_profile = None;
        let mut color_space = None;
        let mut bit_depth = None;

        // Initialize metadata fields
        let mut taken_date: Option<i64> = None;
        let mut e_make: Option<String> = None;
        let mut e_model: Option<String> = None;
        let mut e_date_time: Option<String> = None;
        let mut e_software: Option<String> = None;
        let mut e_artist: Option<String> = None;
        let mut e_copyright: Option<String> = None;
        let mut e_description: Option<String> = None;
        let mut e_lens_make: Option<String> = None;
        let mut e_lens_model: Option<String> = None;
        let mut e_exposure_bias: Option<String> = None;
        let mut e_exposure_time: Option<String> = None;
        let mut e_f_number: Option<String> = None;
        let mut e_focal_length: Option<String> = None;
        let mut e_iso_speed: Option<String> = None;
        let mut e_flash: Option<String> = None;
        let mut e_orientation: Option<u32> = None;
        let mut e_title = None;
        let mut e_headline = None;
        let mut e_sublocation = None;
        let mut e_city = None;
        let mut e_state = None;
        let mut e_country = None;
        let mut e_country_code = None;
        let mut gps_latitude: Option<f64> = None;
        let mut gps_longitude: Option<f64> = None;
        let mut gps_altitude: Option<f64> = None;
        let mut content_identifier: Option<String> = None;
        let mut media_subtype: Option<String> = None;
        let mut motion_photo_offset: Option<i64> = None;

        // Pre-read file header once for images (saves 3-4 redundant File::open per file).
        let file_header: Option<Vec<u8>> = if file_type == 1 || file_type == 3 {
            std::fs::File::open(file_path).ok().and_then(|mut f| {
                use std::io::Read;
                let mut buf = vec![0u8; 128 * 1024];
                f.read(&mut buf).ok().map(|n| {
                    buf.truncate(n);
                    buf
                })
            })
        } else {
            None
        };
        let file_header_deref = file_header.as_deref();

        if file_type == 1
            && matches!(
                Path::new(file_path)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str(),
                "heic" | "heif" | "hif" | "jpg" | "jpeg"
            )
        {
            content_identifier = file_header_deref
                .and_then(crate::metadata::apple_sidecar::apple_content_identifier_from_bytes);
        }

        // Android Motion Photo: JPEG with an embedded MP4 appended after EOI.
        if file_type == 1 && t_image::is_jpeg_path(file_path) {
            // Zero records that this JPEG has been checked and is not a Motion Photo.
            // NULL is reserved for JPEGs indexed before Motion Photo support, so a
            // later rescan can detect them once.
            motion_photo_offset = Some(0);
            if let Some(offset) = crate::t_motion_photo::detect_motion_photo(Path::new(file_path)) {
                media_subtype = Some("motion_photo".to_string());
                motion_photo_offset = Some(i64::try_from(offset).unwrap_or(i64::MAX));
            }
        }

        match file_type {
            1 => {
                let (w, h) = t_image::get_image_dimensions(file_path)?;
                width = w;
                height = h;
            }
            2 => {
                let video_metadata = t_video::get_video_metadata(file_path)?;
                width = video_metadata.width;
                height = video_metadata.height;
                duration = video_metadata.duration;
                e_make = video_metadata.e_make;
                e_model = video_metadata.e_model;
                e_date_time = video_metadata.e_date_time;
                e_software = video_metadata.e_software;
                gps_latitude = video_metadata.gps_latitude;
                gps_longitude = video_metadata.gps_longitude;
                gps_altitude = video_metadata.gps_altitude;
                content_identifier = video_metadata.content_identifier;
            }
            3 => {
                let (w, h) = match raw_info.as_ref().and_then(|info| info.dimensions)
                    .filter(|(w, h)| *w > 0 && *h > 0) {
                    Some(dimensions) => dimensions,
                    None => t_image::get_raw_dimensions(file_path)?,
                };
                width = w;
                height = h;
            }
            _ => {}
        };

        let format_label = if let Some(hdr) = file_header_deref {
            if file_type == 3 {
                Some("RAW".to_string())
            } else {
                t_utils::detect_label_from_header(hdr, file_type)
            }
        } else {
            t_utils::detect_file_format_label(file_path, file_type)
        };

        let (deep, embedded_read_ok) = if matches!(file_type, 1..=3) {
            match crate::metadata::embedded::try_read(Path::new(file_path)) {
                Ok(meta) => (meta, true),
                Err(_) => (Default::default(), false),
            }
        } else {
            (Default::default(), true)
        };

        if file_type == 1 || file_type == 3 {
            // Image file — reuse the pre-read header when it contains EXIF.
            // Some older JPEGs place EXIF after large APP segments (such as an
            // ICC profile), beyond this header buffer. Fall back to scanning
            // the full JPEG so their capture settings are indexed as well.
            let exif = if let Some(hdr) = file_header_deref {
                t_image::read_exif_from_bytes_permissive(hdr).or_else(|| {
                    (file_type == 1 && t_image::is_jpeg_path(file_path))
                        .then(|| t_image::read_exif_permissive(file_path))
                        .flatten()
                })
            } else {
                t_image::read_exif_permissive(file_path)
            };

            // Extracts EXIF orientation field.
            // 1: Horizontal (normal)
            // 2: Mirror horizontal
            // 3: Rotate 180
            // 4: Mirror vertical
            // 5: Mirror horizontal and rotate 270 CW
            // 6: Rotate 90 CW
            // 7: Mirror horizontal and rotate 90 CW
            // 8: Rotate 270 CW
            e_orientation = exif.as_ref().and_then(|exif_data| {
                exif_data
                    .get_field(CaptureField::Orientation.exif(), In::PRIMARY)
                    .or_else(|| exif_data.fields().find(|f| f.tag == CaptureField::Orientation.exif()))
                    .and_then(|field| field.value.get_uint(0))
            });

            // 2. Binary Scan Fallback if still None or 1
            if e_orientation.is_none() || e_orientation == Some(1) {
                if let Some(hdr) = file_header_deref {
                    if let Some(bo) = t_image::scan_orientation_binary(hdr) {
                        e_orientation = Some(bo as u32);
                    }
                }
            }

            if e_orientation.is_none() {
                e_orientation = Some(1);
            }

            // Process flash data
            e_flash = exif.as_ref().and_then(|exif_data| {
                exif_data
                    .get_field(CaptureField::Flash.exif(), In::PRIMARY)
                    .and_then(|field| field.value.get_uint(0))
                    .map(|val| {
                        if val & 1 == 1 {
                            "Fired".to_string()
                        } else {
                            "Not fired".to_string()
                        }
                    })
            });

            // Extract GPS data
            let (lat, lon, alt) = Self::extract_gps_data(&exif);
            gps_latitude = lat;
            gps_longitude = lon;
            gps_altitude = alt;

            (e_date_time, taken_date) = Self::photo_capture_date(
                &exif, file_header_deref, &deep,
                raw_info.as_ref().and_then(|info| info.meta.timestamp), file_info.modified,
            );

            e_make = Self::get_exif_field(&exif, CaptureField::Make.exif());
            e_model = Self::get_exif_field(&exif, CaptureField::Model.exif());
            e_software = Self::get_exif_field(&exif, CaptureField::Software.exif());
            e_artist = Self::get_exif_field(&exif, CaptureField::Artist.exif());
            e_copyright = Self::get_exif_field(&exif, CaptureField::Copyright.exif());
            e_description = Self::get_exif_field(&exif, CaptureField::ImageDescription.exif());
            e_lens_make = Self::get_exif_field(&exif, CaptureField::LensMake.exif());
            e_lens_model = Self::get_exif_field(&exif, CaptureField::LensModel.exif());
            e_exposure_bias = Self::get_exif_field(&exif, CaptureField::ExposureBiasValue.exif());
            e_exposure_time = Self::get_exif_field(&exif, CaptureField::ExposureTime.exif());
            e_f_number = Self::get_exif_field(&exif, CaptureField::FNumber.exif());
            e_focal_length = Self::get_exif_field(&exif, CaptureField::FocalLength.exif());
            e_iso_speed = Self::get_exif_field(&exif, CaptureField::PhotographicSensitivity.exif());

            // Some legacy JPEGs have malformed EXIF structures that
            // kamadak-exif rejects, which previously made their capture
            // settings appear only after an edit was saved as a new image.
            // Fall back to a direct APP1 TIFF scan, but only when kamadak-exif
            // found none of the capture settings, so a record never combines
            // partial values from two parsers.
            if t_image::is_jpeg_path(file_path)
                && e_exposure_time.is_none()
                && e_f_number.is_none()
                && e_focal_length.is_none()
                && e_iso_speed.is_none()
            {
                let capture_settings = t_image::read_capture_settings_fallback(file_path);
                e_exposure_time = e_exposure_time.or(capture_settings.exposure_time);
                e_f_number = e_f_number.or(capture_settings.f_number);
                e_focal_length = e_focal_length.or(capture_settings.focal_length);
                e_iso_speed = e_iso_speed.or(capture_settings.iso_speed);
            }

            // Fallback: infer lens make from lens model prefix when LensMake is missing.
            if e_lens_make.is_none() {
                if let Some(model) = e_lens_model.as_deref() {
                    e_lens_make = t_lens::infer_lens_make(model).map(std::string::ToString::to_string);
                }
            }

            // For RAW files, LibRaw is the primary metadata source.
            // It reads the file directly and does not rely on the embedded JPEG
            // that the permissive EXIF reader scans, so it is robust against
            // RAW files whose EXIF data is stored outside the preview image.
            if file_type == 3 {
                if let Some(meta) = raw_info.as_ref().map(|info| info.meta.clone()) {
                    if e_make.is_none() {
                        e_make = meta.make;
                    }
                    if e_model.is_none() {
                        e_model = meta.model;
                    }
                    if e_software.is_none() {
                        e_software = meta.software;
                    }
                    if e_artist.is_none() {
                        e_artist = meta.artist;
                    }
                    if e_description.is_none() {
                        e_description = meta.description;
                    }
                    if e_iso_speed.is_none() {
                        e_iso_speed = meta.iso_speed;
                    }
                    if e_exposure_time.is_none() {
                        e_exposure_time = meta.shutter;
                    }
                    if e_f_number.is_none() {
                        e_f_number = meta.aperture;
                    }
                    if e_focal_length.is_none() {
                        e_focal_length = meta.focal_len;
                    }
                    if e_flash.is_none() {
                        e_flash = meta.flash_used;
                    }
                    if e_lens_make.is_none() {
                        e_lens_make = meta.lens_make;
                    }
                    if e_lens_model.is_none() {
                        e_lens_model = meta.lens_model;
                    }
                }
            }

            // Binary String Fallback if metadata is still missing (Industry standard for tough files)
            if e_make.is_none()
                || e_model.is_none()
                || e_software.is_none()
                || e_lens_make.is_none()
                || e_lens_model.is_none()
            {
                if let Some(data) = file_header_deref {
                    let tiff_base = Self::find_tiff_base(data);
                    if e_make.is_none() {
                        e_make = Self::scrape_ascii_from_tag(data, tiff_base, 0x010f);
                    }
                    if e_model.is_none() {
                        e_model = Self::scrape_ascii_from_tag(data, tiff_base, 0x0110);
                    }
                    if e_software.is_none() {
                        e_software = Self::scrape_ascii_from_tag(data, tiff_base, 0x0131);
                    }
                    if e_lens_model.is_none() {
                        e_lens_model = Self::scrape_ascii_from_tag(data, tiff_base, 0xa434);
                    }
                    if e_lens_make.is_none() {
                        e_lens_make = Self::scrape_ascii_from_tag(data, tiff_base, 0xa433);
                    }
                    // Extra Orientation fallback for Sony MakerNotes (Tag 0x2000)
                    if e_orientation.is_none() || e_orientation == Some(1) {
                        if let Some(so) = Self::scrape_u16_from_tag(data, 0x2000) {
                            if (1..=8).contains(&so) {
                                e_orientation = Some(so as u32);
                            }
                        }
                    }
                }
            }

            if e_lens_make.is_none() {
                if let Some(model) = e_lens_model.as_deref() {
                    e_lens_make = t_lens::infer_lens_make(model).map(std::string::ToString::to_string);
                }
            }
        }

        // Deep metadata supplements missing fields without replacing values
        // already supplied by EXIF, video probing, or LibRaw.
        if matches!(file_type, 1..=3) {
            icc_profile = deep.icc_profile;
            color_space = deep.color_space;
            bit_depth = deep.bit_depth;
            e_make = e_make.or(deep.make);
            e_model = e_model.or(deep.model);
            e_artist = e_artist.or(deep.artist);
            e_copyright = e_copyright.or(deep.copyright);
            e_description = e_description.or(deep.description);
            e_software = e_software.or(deep.software);
            e_title = deep.title;
            e_headline = deep.headline;
            e_sublocation = deep.sublocation;
            e_city = deep.city;
            e_state = deep.state;
            e_country = deep.country;
            e_country_code = deep.country_code;
            e_lens_make = e_lens_make.or(deep.lens_make);
            e_lens_model = e_lens_model.or(deep.lens_model);
            if e_lens_make.is_none() {
                e_lens_make = e_lens_model.as_deref().and_then(t_lens::infer_lens_make).map(str::to_owned);
            }
            if file_type == 2 {
                e_date_time = e_date_time.or(deep.date);
                taken_date = e_date_time.as_deref()
                    .and_then(t_utils::meta_date_to_timestamp).or(file_info.modified);
            }
            if gps_latitude.is_none() && gps_longitude.is_none() {
                gps_latitude = deep.latitude;
                gps_longitude = deep.longitude;
            }
            gps_altitude = gps_altitude.or(deep.altitude);
        }

        let (geo_name, geo_admin1, geo_admin2, geo_cc) = Self::geocode(gps_latitude, gps_longitude);

        // RAW and TIFF dimensions already match their decoder output.
        let should_swap_dimensions_for_orientation = file_type != 3
            && !t_image::is_heic_path(file_path)
            && !t_libraw::is_tiff_path(file_path);

        let file = Self {
            id: None,
            folder_id,

            name: file_info.file_name.clone(),
            name_pinyin: Some(t_utils::natural_sort_key(
                &file_info.file_name.to_lowercase(),
            )), // natural sort key (case-insensitive, pinyin + zero-padded numbers)
            size: file_info.file_size,
            companion_size: 0,
            file_type: Some(file_type),
            format_label,
            created_at: file_info.created,
            modified_at: file_info.modified,
            inode: Some(file_info.inode.cast_signed()),

            taken_date,
            width: e_orientation
                .map(|orientation| {
                    if should_swap_dimensions_for_orientation && orientation > 4 {
                        height
                    } else {
                        width
                    }
                })
                .or(Some(width)),
            height: e_orientation
                .map(|orientation| {
                    if should_swap_dimensions_for_orientation && orientation > 4 {
                        width
                    } else {
                        height
                    }
                })
                .or(Some(height)),
            duration: Some(i64::try_from(duration).unwrap_or(i64::MAX)),
            icc_profile,
            color_space,
            bit_depth,

            is_favorite: None,
            rating: Some(0),
            culling_flag: Some(0),
            rotate: None,
            comments: t_ai_png::extract_comment(file_path),
            has_tags: Some(false),
            has_faces: Some(0),

            e_make,
            e_model,
            e_lens_make,
            e_lens_model,
            e_date_time,
            e_exposure_bias,
            e_exposure_time,
            e_f_number,
            e_focal_length,
            e_iso_speed,
            e_flash,
            e_orientation,
            e_title,
            e_headline,
            e_description,
            e_artist,
            e_copyright,
            e_software,
            gps_latitude,
            gps_longitude,
            gps_altitude,

            geo_name,
            geo_admin1,
            geo_admin2,
            geo_cc,

            e_sublocation,
            e_city,
            e_state,
            e_country,
            e_country_code,

            file_path: None,
            album_id: None,
            album_name: None,
            has_thumbnail: None,
            has_collections: None,
            has_embedding: None,
            last_scan_time: Some(0),
            content_identifier,
            media_subtype,
            live_photo_video_id: None,
            live_photo_video_path: None,
            motion_photo_offset,
            album_accessible: true,
            album_visible: true,
            cloud_only: false,
            metadata_pending: false,
        };

        Ok((file, embedded_read_ok))
    }

    // A display date and its timestamp always come from the same valid candidate.
    pub(super) fn photo_capture_date(
        exif: &Option<exif::Exif>,
        header: Option<&[u8]>,
        deep: &crate::metadata::embedded::Metadata,
        raw_timestamp: Option<i64>,
        modified: Option<i64>,
    ) -> (Option<String>, Option<i64>) {
        let tiff_base = header.and_then(Self::find_tiff_base);
        let read = |tag, binary_tag, backend: Option<&str>| {
            let parse = |date: String| t_utils::meta_date_to_timestamp(&date).map(|taken| (date, taken));
            Self::get_exif_field(exif, tag).and_then(parse)
                .or_else(|| header.and_then(|bytes| Self::scrape_ascii_from_tag(bytes, tiff_base, binary_tag)).and_then(parse))
                .or_else(|| backend.map(str::to_owned).and_then(parse))
        };
        let selected = read(CaptureField::DateTimeOriginal.exif(), 0x9003, deep.date.as_deref())
            // Preserve LibRaw's native capture timestamp ahead of weaker image dates.
            .or_else(|| raw_timestamp.and_then(|taken| {
                let local = chrono::DateTime::from_timestamp(taken, 0)?.with_timezone(&chrono::Local);
                Some((local.format("%Y:%m:%d %H:%M:%S").to_string(), taken))
            }))
            .or_else(|| read(CaptureField::DateTimeDigitized.exif(), 0x9004, deep.digitized_date.as_deref()))
            .or_else(|| read(exif::Tag::DateTime, 0x0132, None));
        match selected {
            Some((date, taken)) => (Some(date), Some(taken)),
            None => (None, modified),
        }
    }

    /// Read native capture text and timestamp without extracting dimensions or geocoding.
    /// Shared by date-organized imports and restoration after an XMP date override is removed.
    pub(crate) fn native_capture_date(
        file_path: &str,
        file_type: i64,
        raw_info: Option<&t_libraw::RawInfo>,
    ) -> Result<(Option<String>, Option<i64>), String> {
        let modified = t_utils::systemtime_to_timestamp(
            std::fs::metadata(file_path).map_err(|e| e.to_string())?.modified().ok());
        let date = if file_type == 2 {
            let date = t_video::get_video_metadata(file_path)?.e_date_time
                .or_else(|| crate::metadata::embedded::read(Path::new(file_path)).date);
            let taken = date.as_deref().and_then(t_utils::meta_date_to_timestamp).or(modified);
            (date, taken)
        } else if file_type == 1 || file_type == 3 {
            use std::io::Read;
            let header = std::fs::File::open(file_path).ok().and_then(|mut file| {
                let mut bytes = vec![0; 128 * 1024];
                file.read(&mut bytes).ok().map(|n| { bytes.truncate(n); bytes })
            });
            let exif = if let Some(bytes) = header.as_deref() {
                t_image::read_exif_from_bytes_permissive(bytes).or_else(|| {
                    (file_type == 1 && t_image::is_jpeg_path(file_path))
                        .then(|| t_image::read_exif_permissive(file_path)).flatten()
                })
            } else { t_image::read_exif_permissive(file_path) };
            let has_original = Self::get_exif_field(&exif, CaptureField::DateTimeOriginal.exif())
                .as_deref().and_then(t_utils::meta_date_to_timestamp).is_some();
            // Keep the common EXIF path cheap; use the backend only for a missing/invalid original.
            let deep = if has_original { Default::default() }
                else { crate::metadata::embedded::read(Path::new(file_path)) };
            let raw_timestamp = if file_type == 3 && !has_original {
                match raw_info {
                    Some(info) => info.meta.timestamp,
                    None => t_libraw::get_raw_meta(file_path).ok().and_then(|meta| meta.timestamp),
                }
            } else { None };
            Self::photo_capture_date(&exif, header.as_deref(), &deep, raw_timestamp, modified)
        } else { (None, modified) };
        Ok(date)
    }

    /// Read the same timestamp used by scans before deciding an import destination.
    pub fn capture_timestamp_with_raw_info(file_path: &str, file_type: i64, raw_info: Option<&t_libraw::RawInfo>) -> Result<i64, String> {
        Self::native_capture_date(file_path, file_type, raw_info)?.1
            .ok_or_else(|| format!("Could not read a date from: {file_path}"))
    }

    pub(crate) fn geocode(
        latitude: Option<f64>,
        longitude: Option<f64>,
    ) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
        let Some(result) = latitude
            .zip(longitude)
            .filter(|(lat, lon)| *lat != 0.0 || *lon != 0.0)
            .and_then(|point| t_utils::GEOCODER.search(point))
        else {
            return (None, None, None, None);
        };
        (
            Some(result.record.name.clone()),
            Some(result.record.admin1.clone()),
            Some(result.record.admin2.clone()),
            Some(result.record.cc.clone()),
        )
    }

    pub(crate) fn extract_gps_data(exif: &Option<exif::Exif>) -> FileGps {
        let Some(exif_data) = exif else {
            return (None, None, None);
        };

        let lat_val = exif_data
            .get_field(CaptureField::GPSLatitude.exif(), In::PRIMARY)
            .or_else(|| exif_data.fields().find(|f| f.tag == CaptureField::GPSLatitude.exif()))
            .and_then(|f| Self::gps_rational_values(&f.value));
        let lat_ref = exif_data
            .get_field(CaptureField::GPSLatitudeRef.exif(), In::PRIMARY)
            .or_else(|| exif_data.fields().find(|f| f.tag == CaptureField::GPSLatitudeRef.exif()))
            .map(|f| f.display_value().to_string());
        let lon_val = exif_data
            .get_field(CaptureField::GPSLongitude.exif(), In::PRIMARY)
            .or_else(|| exif_data.fields().find(|f| f.tag == CaptureField::GPSLongitude.exif()))
            .and_then(|f| Self::gps_rational_values(&f.value));
        let lon_ref = exif_data
            .get_field(CaptureField::GPSLongitudeRef.exif(), In::PRIMARY)
            .or_else(|| exif_data.fields().find(|f| f.tag == CaptureField::GPSLongitudeRef.exif()))
            .map(|f| f.display_value().to_string());

        let (gps_lat, gps_lon) = if let (Some(lat_v), Some(lat_r), Some(lon_v), Some(lon_r)) =
            (lat_val, lat_ref, lon_val, lon_ref)
        {
            (
                Self::dms_to_decimal(&lat_v, &lat_r),
                Self::dms_to_decimal(&lon_v, &lon_r),
            )
        } else {
            (None, None)
        };

        let altitude = exif_data
            .get_field(CaptureField::GPSAltitude.exif(), In::PRIMARY)
            .or_else(|| exif_data.fields().find(|f| f.tag == CaptureField::GPSAltitude.exif()))
            .and_then(|field| {
                Self::gps_rational_values(&field.value).and_then(|values| values.first().copied())
            });

        (gps_lat, gps_lon, altitude)
    }

    /// Reads a GPS rational field, accepting both RATIONAL (type 5) and SRATIONAL
    /// (type 10). The EXIF spec mandates RATIONAL for GPS latitude/longitude, but
    /// some vendor firmware (e.g. vivo's MediaTek camera) writes SRATIONAL, and
    /// rejecting it silently drops the whole coordinate pair.
    pub(super) fn gps_rational_values(value: &Value) -> Option<Vec<f64>> {
        let values = match value {
            Value::Rational(v) => v
                .iter()
                .map(|r| r.num as f64 / r.denom as f64)
                .collect::<Vec<_>>(),
            Value::SRational(v) => v
                .iter()
                .map(|r| r.num as f64 / r.denom as f64)
                .collect::<Vec<_>>(),
            _ => return None,
        };
        // Unknown GPS values may be encoded as 0/0. SQLite stores NaN as NULL,
        // so normalize before comparing or persisting metadata.
        values.iter().all(|value| value.is_finite()).then_some(values)
    }

    /// Converts DMS (degrees, minutes, seconds) to decimal degrees.
    fn dms_to_decimal(dms: &[f64], reference: &str) -> Option<f64> {
        if dms.len() != 3 {
            return None;
        }

        let mut decimal = dms[0] + dms[1] / 60.0 + dms[2] / 3600.0;
        if !decimal.is_finite() {
            return None;
        }

        // Some writers pad or quote the hemisphere reference; normalize it before
        // deciding the sign, otherwise a south/west coordinate would stay positive.
        let reference =
            reference.trim_matches(|c: char| c == '"' || c == '\'' || c.is_whitespace());
        if reference.starts_with('S') || reference.starts_with('W') {
            decimal = -decimal;
        }
        Some(decimal)
    }

    // Formats DMS coordinates as a string (e.g., "40°42'45\"N").
    // fn format_dms(dms: &[exif::Rational], reference: &str) -> String {
    //     if dms.len() < 3 {
    //         return String::new();
    //     }
    //     let degrees = dms[0].num as f64 / dms[0].denom as f64;
    //     let minutes = dms[1].num as f64 / dms[1].denom as f64;
    //     let seconds = dms[2].num as f64 / dms[2].denom as f64;
    //     format!("{:.0}°{:.0}′{:.0}″{}", degrees, minutes, seconds, reference.trim())
    // }

    /// Extracts an EXIF field as a string.
    pub fn get_exif_field(exif: &Option<exif::Exif>, tag: Tag) -> Option<String> {
        let ex = exif.as_ref()?;
        let field = ex
            .get_field(tag, In::PRIMARY)
            .or_else(|| ex.fields().find(|f| f.tag == tag))?;

        let raw = match &field.value {
            Value::Ascii(vec) => {
                let mut bytes = Vec::new();
                for line in vec {
                    let cleaned: Vec<u8> = line.iter().cloned().take_while(|&b| b != 0).collect();
                    bytes.extend(cleaned);
                }
                String::from_utf8_lossy(&bytes).into_owned()
            }
            _ => field.display_value().with_unit(exif.as_ref()?).to_string(),
        };

        let cleaned = raw
            .replace(['"', '\''], "")
            .lines()
            .map(|line| {
                let mut s = line.trim().to_string();
                while let Some(last) = s.chars().last() {
                    if last.is_ascii_punctuation() && last != ')' && last != '(' {
                        s.pop();
                    } else {
                        break;
                    }
                }
                s
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        let final_str = cleaned.trim();
        if final_str.is_empty() {
            None
        } else {
            Some(final_str.to_string())
        }
    }

    fn find_tiff_base(data: &[u8]) -> Option<usize> {
        data.windows(4).position(|w| w == b"II\x2a\x00" || w == b"MM\x00\x2a")
    }

    fn scrape_ascii_from_tag(data: &[u8], tiff_base: Option<usize>, tag_id: u16) -> Option<String> {
        let tiff_base = tiff_base?;

        let target_le = [(tag_id & 0xFF) as u8, (tag_id >> 8) as u8, 0x02, 0x00];
        let target_be = [(tag_id >> 8) as u8, (tag_id & 0xFF) as u8, 0x00, 0x02];

        for (is_le, target) in [(true, target_le), (false, target_be)] {
            if let Some(pos) = data.windows(12).position(|w| w.starts_with(&target)) {
                let count = if is_le {
                    u32::from_le_bytes(data[pos + 4..pos + 8].try_into().ok()?)
                } else {
                    u32::from_be_bytes(data[pos + 4..pos + 8].try_into().ok()?)
                } as usize;

                if count > 1 && count < 256 {
                    let mut start = if is_le {
                        u32::from_le_bytes(data[pos + 8..pos + 12].try_into().ok()?)
                    } else {
                        u32::from_be_bytes(data[pos + 8..pos + 12].try_into().ok()?)
                    } as usize;

                    // If count <= 4, the value is stored directly in the offset field
                    if count <= 4 {
                        start = pos + 8;
                    } else {
                        // Offset is relative to TIFF header start
                        start += tiff_base;
                    }

                    if start + count <= data.len() {
                        let bytes = &data[start..start + (count - 1).min(count)]; // Skip null terminator
                        let s = String::from_utf8_lossy(bytes)
                            .trim()
                            .trim_matches('\0')
                            .trim()
                            .to_string();
                        if !s.is_empty()
                            && s.chars().all(|c| c.is_ascii_graphic() || c.is_whitespace())
                        {
                            return Some(s);
                        }
                    }
                }
            }
        }
        None
    }

    /// Helper to scrape U16 values (like Orientation) from raw bytes
    fn scrape_u16_from_tag(data: &[u8], tag_id: u16) -> Option<u16> {
        let target_le = [(tag_id & 0xFF) as u8, (tag_id >> 8) as u8, 0x03, 0x00];
        let target_be = [(tag_id >> 8) as u8, (tag_id & 0xFF) as u8, 0x00, 0x03];

        for (is_le, target) in [(true, target_le), (false, target_be)] {
            if let Some(pos) = data.windows(12).position(|w| w.starts_with(&target)) {
                let val = if is_le {
                    u16::from_le_bytes(data[pos + 8..pos + 10].try_into().ok()?)
                } else {
                    u16::from_be_bytes(data[pos + 8..pos + 10].try_into().ok()?)
                };
                return Some(val);
            }
        }
        None
    }

    /// insert a file into db
    pub(super) fn insert(&self) -> Result<usize, String> {
        let conn = open_conn()?;
        let result = self.insert_with_conn(&conn)?;
        if result > 0 {
            bump_catalog_revision();
        }
        Ok(result)
    }

    /// Insert using an existing connection without bumping the catalog revision;
    /// callers batching multiple writes bump once after commit.
    pub(crate) fn insert_with_conn(&self, conn: &Connection) -> Result<usize, String> {
        conn.execute(
            "INSERT INTO afiles (
                folder_id,
                name, name_pinyin, size, file_type, format_label, created_at, modified_at, inode, taken_date,
                width, height, duration, icc_profile, color_space, bit_depth,
                is_favorite, rating, rotate, comments, has_tags,
                e_make, e_model, e_lens_make, e_lens_model,
                e_date_time, e_exposure_bias, e_exposure_time, e_f_number, e_focal_length, e_iso_speed, e_flash, e_orientation,
                e_title, e_headline, e_description, e_artist, e_copyright,
                e_software,
                gps_latitude, gps_longitude, gps_altitude,
                geo_name, geo_admin1, geo_admin2, geo_cc,
                e_sublocation, e_city, e_state, e_country, e_country_code,
                last_scan_time, content_identifier, media_subtype, motion_photo_offset, cloud_only, metadata_pending
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40, ?41, ?42, ?43, ?44, ?45, ?46, ?47, ?48, ?49, ?50, ?51, ?52, ?53, ?54, ?55, ?56, ?57)
            ON CONFLICT(folder_id, name) DO NOTHING",
            params![
                self.folder_id,

                self.name,
                self.name_pinyin,
                self.size,
                self.file_type,
                self.format_label,
                self.created_at,
                self.modified_at,
                self.inode,
                self.taken_date,

                self.width,
                self.height,
                self.duration,
                self.icc_profile,
                self.color_space,
                self.bit_depth,

                self.is_favorite,
                self.rating,
                self.rotate,
                self.comments,
                self.has_tags,

                self.e_make,
                self.e_model,
                self.e_lens_make,
                self.e_lens_model,

                self.e_date_time,
                self.e_exposure_bias,
                self.e_exposure_time,
                self.e_f_number,
                self.e_focal_length,
                self.e_iso_speed,
                self.e_flash,
                self.e_orientation,

                self.e_title,
                self.e_headline,
                self.e_description,
                self.e_artist,
                self.e_copyright,

                self.e_software,

                self.gps_latitude,
                self.gps_longitude,
                self.gps_altitude,

                self.geo_name,
                self.geo_admin1,
                self.geo_admin2,
                self.geo_cc,

                self.e_sublocation,
                self.e_city,
                self.e_state,
                self.e_country,
                self.e_country_code,

                self.last_scan_time,
                self.content_identifier,
                self.media_subtype,
                self.motion_photo_offset,
                self.cloud_only,
                self.metadata_pending,
            ]
        ).map_err(|e| e.to_string())
    }

    /// update a file into db
    fn update(file_id: i64, file: &Self, import_xmp: bool, embedded_read_ok: bool) -> Result<usize, String> {
        let mut conn = open_conn()?;
        Self::update_with_conn(&mut conn, file_id, file, import_xmp, embedded_read_ok)
    }

    pub(super) fn update_with_conn(conn: &mut Connection, file_id: i64, file: &Self, import_xmp: bool, embedded_read_ok: bool) -> Result<usize, String> {
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("UPDATE axmp_sync_control SET paused=paused+1", []).map_err(|e| e.to_string())?;
        let preserve_iptc_location = import_xmp || !embedded_read_ok;
        let result = tx.execute(
            "UPDATE afiles SET
                name = ?1, name_pinyin = ?2, size = ?3, file_type = ?4, format_label = ?5, created_at = ?6, modified_at = ?7, inode = ?8,
                taken_date = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 512) != 0 THEN taken_date ELSE ?9 END,
                width = ?10, height = ?11, duration = ?12, icc_profile = ?13, color_space = ?14, bit_depth = ?15,
                rating = ?16,
                e_make = ?17, e_model = ?18, e_lens_make = ?19, e_lens_model = ?20,
                e_date_time = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 512) != 0 THEN e_date_time ELSE ?21 END,
                e_exposure_bias = ?22, e_exposure_time = ?23, e_f_number = ?24, e_focal_length = ?25, e_iso_speed = ?26, e_flash = ?27, e_orientation = ?28,
                e_title = COALESCE(e_title, NULLIF(?29, '')),
                e_headline = COALESCE(e_headline, NULLIF(?30, '')), e_description = ?31,
                e_artist = COALESCE(e_artist, NULLIF(?32, '')),
                e_copyright = COALESCE(e_copyright, NULLIF(?33, '')),
                e_software = ?34,
                gps_latitude = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 1024) != 0 THEN gps_latitude ELSE ?35 END,
                gps_longitude = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 1024) != 0 THEN gps_longitude ELSE ?36 END,
                gps_altitude = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 1024) != 0 THEN gps_altitude ELSE ?37 END,
                geo_name = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 1024) != 0 THEN geo_name ELSE ?38 END,
                geo_admin1 = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 1024) != 0 THEN geo_admin1 ELSE ?39 END,
                geo_admin2 = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 1024) != 0 THEN geo_admin2 ELSE ?40 END,
                geo_cc = CASE WHEN ?47 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 1024) != 0 THEN geo_cc ELSE ?41 END,
                e_sublocation = CASE WHEN ?53 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 2048) != 0 THEN e_sublocation ELSE NULLIF(?48, '') END,
                e_city = CASE WHEN ?53 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 4096) != 0 THEN e_city ELSE NULLIF(?49, '') END,
                e_state = CASE WHEN ?53 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 8192) != 0 THEN e_state ELSE NULLIF(?50, '') END,
                e_country = CASE WHEN ?53 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 16384) != 0 THEN e_country ELSE NULLIF(?51, '') END,
                e_country_code = CASE WHEN ?53 OR (COALESCE((SELECT dirty FROM axmp_imports WHERE file_id=?46), 0) & 32768) != 0 THEN e_country_code ELSE NULLIF(?52, '') END,
                last_scan_time = ?42, content_identifier = ?43, media_subtype = ?44, motion_photo_offset = ?45, metadata_pending = 0
            WHERE id = ?46",
            params![
                file.name,
                file.name_pinyin,
                file.size,
                file.file_type,
                file.format_label,
                file.created_at,
                file.modified_at,
                file.inode,
                file.taken_date,

                file.width,
                file.height,
                file.duration,
                file.icc_profile,
                file.color_space,
                file.bit_depth,

                file.rating,

                file.e_make,
                file.e_model,
                file.e_lens_make,
                file.e_lens_model,

                file.e_date_time,
                file.e_exposure_bias,
                file.e_exposure_time,
                file.e_f_number,
                file.e_focal_length,
                file.e_iso_speed,
                file.e_flash,
                file.e_orientation,

                file.e_title,
                file.e_headline,
                file.e_description,
                file.e_artist,
                file.e_copyright,

                file.e_software,

                file.gps_latitude,
                file.gps_longitude,
                file.gps_altitude,

                file.geo_name,
                file.geo_admin1,
                file.geo_admin2,
                file.geo_cc,

                file.last_scan_time,
                file.content_identifier,
                file.media_subtype,
                file.motion_photo_offset,
                file_id,
                import_xmp,
                file.e_sublocation,
                file.e_city,
                file.e_state,
                file.e_country,
                file.e_country_code,
                preserve_iptc_location,
            ]
        ).map_err(|e| e.to_string())?;
        if !import_xmp {
            tx.execute("UPDATE axmp_imports SET fingerprint=NULL WHERE file_id=?1 AND fingerprint IS NOT NULL", [file_id])
                .map_err(|e| e.to_string())?;
        }
        tx.execute("UPDATE axmp_sync_control SET paused=paused-1", []).map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        bump_catalog_revision();
        Ok(result)
    }

    // delete a file from db
    pub fn delete(id: i64) -> Result<usize, String> {
        let mut conn = open_conn()?;
        // Drop the cached pixels alongside the row: a deleted photo must vanish
        // from the grid immediately instead of leaving an orphan in the shard.
        let cached: Option<(Option<String>, Option<i64>)> = conn
            .query_row(
                "SELECT thumb_key, thumb_size FROM athumbs WHERE file_id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some((Some(key), Some(size))) = cached {
            let library_id = crate::t_config::current_library_id().unwrap_or_default();
            crate::t_thumb_store::remove(&library_id, &key, u32::try_from(size.max(0)).unwrap_or(u32::MAX));
        }
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM athumbs WHERE file_id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        let result = tx
            .execute("DELETE FROM afiles WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        if result > 0 {
            bump_catalog_revision();
        }
        Ok(result)
    }

    fn thumb_store_items_for_file_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<(String, u32)>, String> {
        let mut items = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT thumb_key, thumb_size FROM athumbs
             WHERE file_id = ?1 AND thumb_key IS NOT NULL AND thumb_size IS NOT NULL",
        ) else {
            return Ok(items);
        };
        for id in ids {
            let row = stmt
                .query_row(params![id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some((key, size)) = row {
                items.push((key, thumb_tier(size)));
            }
        }
        Ok(items)
    }

    pub(super) fn thumb_store_items_for_folder_ids(
        conn: &Connection,
        folder_ids: &[i64],
    ) -> Result<Vec<(String, u32)>, String> {
        let mut items = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT t.thumb_key, t.thumb_size FROM athumbs t
             JOIN afiles a ON a.id = t.file_id
             WHERE a.folder_id = ?1 AND t.thumb_key IS NOT NULL AND t.thumb_size IS NOT NULL",
        ) else {
            return Ok(items);
        };
        for folder_id in folder_ids {
            let rows = stmt
                .query_map(params![folder_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (key, size) = row.map_err(|e| e.to_string())?;
                items.push((key, thumb_tier(size)));
            }
        }
        Ok(items)
    }

    pub(super) fn current_library_id_for_cleanup() -> String {
        crate::t_config::current_library_id().unwrap_or_default()
    }

    pub fn batch_delete(ids: &[i64]) -> Result<usize, String> {
        if ids.is_empty() {
            return Ok(0);
        }

        let mut conn = open_conn()?;
        let library_id = Self::current_library_id_for_cleanup();
        let thumb_items = Self::thumb_store_items_for_file_ids(&conn, ids)?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut deleted = 0;
        {
            let mut thumb_stmt = tx
                .prepare_cached("DELETE FROM athumbs WHERE file_id = ?1")
                .map_err(|e| e.to_string())?;
            let mut file_stmt = tx
                .prepare_cached("DELETE FROM afiles WHERE id = ?1")
                .map_err(|e| e.to_string())?;
            let mut unpair_stmt = tx.prepare_cached(
                "UPDATE afiles SET media_subtype=NULL, live_photo_video_id=NULL
                 WHERE live_photo_video_id=?1 AND media_subtype='raw_jpeg_pair'",
            ).map_err(|e| e.to_string())?;
            for id in ids {
                unpair_stmt.execute(params![id]).map_err(|e| e.to_string())?;
                thumb_stmt.execute(params![id]).map_err(|e| e.to_string())?;
                deleted += file_stmt.execute(params![id]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        crate::t_thumb_store::remove_many(&library_id, &thumb_items);
        if deleted > 0 {
            bump_catalog_revision();
        }
        Ok(deleted)
    }

    pub fn update_moved_file_group(
        moved_files: &[(i64, &str)],
        replaced_file_ids: &[i64],
        new_folder_id: i64,
    ) -> Result<usize, String> {
        let mut conn = open_conn()?;
        Self::update_moved_file_group_on(&mut conn, moved_files, replaced_file_ids, new_folder_id)
    }

    pub(super) fn update_moved_file_group_on(
        conn: &mut Connection,
        moved_files: &[(i64, &str)],
        replaced_file_ids: &[i64],
        new_folder_id: i64,
    ) -> Result<usize, String> {
        let library_id = Self::current_library_id_for_cleanup();
        let thumb_items = Self::thumb_store_items_for_file_ids(conn, replaced_file_ids)?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut updated = 0usize;
        let has_pair_cols = crate::metadata::xmp::table_has_columns(
            &tx,
            "afiles",
            &["media_subtype", "live_photo_video_id"],
        )?;

        {
            let mut unpair_stmt = if has_pair_cols {
                Some(
                    tx.prepare_cached(
                        "UPDATE afiles SET media_subtype=NULL, live_photo_video_id=NULL
                         WHERE live_photo_video_id=?1",
                    )
                    .map_err(|e| e.to_string())?,
                )
            } else {
                None
            };
            let mut thumb_delete_stmt = tx
                .prepare_cached("DELETE FROM athumbs WHERE file_id = ?1")
                .map_err(|e| e.to_string())?;
            let mut file_delete_stmt = tx
                .prepare_cached("DELETE FROM afiles WHERE id = ?1")
                .map_err(|e| e.to_string())?;
            for replaced_file_id in replaced_file_ids {
                if let Some(unpair_stmt) = unpair_stmt.as_mut() {
                    unpair_stmt
                        .execute(params![replaced_file_id])
                        .map_err(|e| e.to_string())?;
                }
                thumb_delete_stmt
                    .execute(params![replaced_file_id])
                    .map_err(|e| e.to_string())?;
                file_delete_stmt
                    .execute(params![replaced_file_id])
                    .map_err(|e| e.to_string())?;
            }
        }

        {
            let mut update_stmt = tx
                .prepare_cached("UPDATE afiles SET folder_id = ?1, name = ?2, name_pinyin = ?3 WHERE id = ?4")
                .map_err(|e| e.to_string())?;
            for (file_id, path) in moved_files {
                let name = t_utils::get_file_name(path);
                updated += update_stmt
                    .execute(params![new_folder_id, name, t_utils::natural_sort_key(&name.to_lowercase()), file_id])
                    .map_err(|e| e.to_string())?;
            }
        }

        if has_pair_cols {
            // Clear any pairing whose partner is not in the destination folder.
            let mut clear_self = tx
                .prepare_cached(
                    "UPDATE afiles SET media_subtype = NULL, live_photo_video_id = NULL
                     WHERE id = ?1 AND live_photo_video_id IS NOT NULL
                       AND NOT EXISTS (SELECT 1 FROM afiles p WHERE p.id = afiles.live_photo_video_id AND p.folder_id = ?2)",
                )
                .map_err(|e| e.to_string())?;
            let mut clear_owner = tx
                .prepare_cached(
                    "UPDATE afiles SET media_subtype = NULL, live_photo_video_id = NULL
                     WHERE live_photo_video_id = ?1 AND folder_id != ?2",
                )
                .map_err(|e| e.to_string())?;
            for (file_id, _) in moved_files {
                clear_self
                    .execute(params![file_id, new_folder_id])
                    .map_err(|e| e.to_string())?;
                clear_owner
                    .execute(params![file_id, new_folder_id])
                    .map_err(|e| e.to_string())?;
            }
        }

        tx.commit().map_err(|e| e.to_string())?;
        crate::t_thumb_store::remove_many(&library_id, &thumb_items);
        if updated > 0 || !replaced_file_ids.is_empty() {
            bump_catalog_revision();
        }
        Ok(updated)
    }

    // get all file IDs for a specific album
    // Returns a map of file path to file ID
    // pub fn get_all_ids_in_album(album_id: i64) -> Result<HashMap<String, i64>, String> {
    //     let conn = open_conn()?;
    //     let mut stmt = conn
    //         .prepare(
    //             "SELECT a.id, b.path, a.name
    //             FROM afiles a
    //             JOIN afolders b ON a.folder_id = b.id
    //             WHERE b.album_id = ?1",
    //         )
    //         .map_err(|e| e.to_string())?;

    //     let rows = stmt
    //         .query_map(params![album_id], |row| {
    //             Ok((
    //                 row.get::<_, i64>(0)?,
    //                 row.get::<_, String>(1)?,
    //                 row.get::<_, String>(2)?,
    //             ))
    //         })
    //         .map_err(|e| e.to_string())?;

    //     let mut files = HashMap::new();
    //     for row in rows {
    //         if let Ok((id, folder_path, name)) = row {
    //             let full_path = t_utils::get_file_path(&folder_path, &name);
    //             files.insert(full_path, id);
    //         }
    //     }
    //     Ok(files)
    // }

    pub(crate) const ITEM_SIZE_SQL: &'static str =
        "a.size + COALESCE((SELECT size FROM afiles WHERE id = a.live_photo_video_id), 0)";

    fn item_size(file: &Self) -> i64 {
        file.size + file.companion_size
    }

    // Helper function to build the count SQL query
    pub(crate) fn build_count_query() -> String {
        "SELECT COUNT(*), SUM(a.size + COALESCE(lpv_size.size, 0))
            FROM afiles a
            LEFT JOIN afiles lpv_size ON lpv_size.id = a.live_photo_video_id
            LEFT JOIN afolders b ON a.folder_id = b.id
            LEFT JOIN albums c ON b.album_id = c.id"
            .to_string()
    }

    pub(crate) fn live_photo_companion_exclusion_condition() -> String {
        format!("a.id NOT IN (SELECT primary_file.live_photo_video_id FROM afiles primary_file
            WHERE primary_file.live_photo_video_id IS NOT NULL AND {})", Self::album_scan_predicate("primary_file"))
    }

    // build the base SQL query

    // Function to construct `Self` from a database row
    pub(super) fn from_row(row: &rusqlite::Row) -> Result<Self, rusqlite::Error> {
        Ok(Self {
            id: Some(row.get(0)?),
            folder_id: row.get(1)?,

            name: row.get(2)?,
            name_pinyin: row.get(3)?,
            size: row.get(4)?,
            companion_size: row.get(64)?,
            file_type: row.get(5)?,
            format_label: row.get(6)?,
            created_at: row.get(7)?,
            modified_at: row.get(8)?,
            inode: row.get(9)?,
            taken_date: row.get(10)?,

            width: row.get(11)?,
            height: row.get(12)?,
            duration: row.get(13)?,
            icc_profile: row.get(14)?,
            color_space: row.get(15)?,
            bit_depth: row.get(16)?,

            is_favorite: row.get(17)?,
            rating: row.get(18)?,
            culling_flag: row.get(19)?,
            rotate: row.get(20)?,
            comments: row.get(21)?,
            has_tags: row.get(22)?,
            has_faces: row.get::<_, Option<i32>>(23)?,

            e_make: row.get(24)?,
            e_model: row.get(25)?,
            e_lens_make: row.get(26)?,
            e_lens_model: row.get(27)?,

            e_date_time: row.get(28)?,
            e_exposure_bias: row.get(29)?,
            e_exposure_time: row.get(30)?,
            e_f_number: row.get(31)?,
            e_focal_length: row.get(32)?,
            e_iso_speed: row.get(33)?,
            e_flash: row.get(34)?,
            e_orientation: row.get(35)?,

            e_title: row.get(36)?,
            e_headline: row.get(37)?,
            e_description: row.get(38)?,
            e_artist: row.get(39)?,
            e_copyright: row.get(40)?,

            e_software: row.get(41)?,

            gps_latitude: row.get(42)?,
            gps_longitude: row.get(43)?,
            gps_altitude: row.get(44)?,

            geo_name: row.get(45)?,
            geo_admin1: row.get(46)?,
            geo_admin2: row.get(47)?,
            geo_cc: row.get(48)?,

            e_sublocation: row.get(66)?,
            e_city: row.get(67)?,
            e_state: row.get(68)?,
            e_country: row.get(69)?,
            e_country_code: row.get(70)?,

            file_path: Some(t_utils::get_file_path(
                row.get::<_, String>(49)?.as_str(),
                row.get::<_, String>(2)?.as_str(),
            )),
            album_id: row.get(50)?,
            album_name: row.get(51)?,
            has_thumbnail: row.get::<_, Option<i64>>(52)?.map(|v| v == 1),
            has_collections: row.get::<_, Option<i64>>(53)?.map(|v| v == 1),
            has_embedding: row.get::<_, Option<i64>>(54)?.map(|v| v == 1),
            last_scan_time: row.get(55)?,
            content_identifier: row.get(56)?,
            media_subtype: row.get(57)?,
            live_photo_video_id: row.get(58)?,
            live_photo_video_path: row.get::<_, Option<String>>(59)?
                .zip(row.get::<_, Option<String>>(65)?)
                .map(|(folder, name)| t_utils::get_file_path(&folder, &name)),
            album_accessible: row.get::<_, Option<i64>>(50)?.is_none_or(t_utils::album_accessible),
            album_visible: row.get(60)?,
            motion_photo_offset: row.get(61)?,
            cloud_only: row.get(62)?,
            metadata_pending: row.get(63)?,
        })
    }

    // query the count and sum by sql
    pub(crate) fn query_count_and_sum(
        sql: &str,
        params: &[&dyn rusqlite::ToSql],
    ) -> Result<(i64, i64), String> {
        let pooled = open_conn()?;
        let conn = pooled.foreground();
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;

        let result = stmt
            .query_row(params, |row| {
                let count: i64 = row.get(0)?;
                let sum: i64 = row.get(1).unwrap_or(0); // Handles NULL from SUM
                Ok((count, sum))
            })
            .map_err(|e| e.to_string())?;

        Ok(result)
    }

    fn query_files(sql: &str, params: &[&dyn rusqlite::ToSql]) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        Self::query_files_on(&conn, sql, params)
    }

    pub(crate) fn query_files_on(
        conn: &Connection,
        sql: &str,
        params: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<Self>, String> {
        let deferred = Self::defer_page_join(sql);
        let sql = deferred.as_deref().unwrap_or(sql);
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params, Self::from_row)
            .map_err(|e| e.to_string())?;

        let mut files = Vec::new();
        for file in rows {
            files.push(file.map_err(|e| e.to_string())?);
        }

        Ok(files)
    }

    pub(crate) fn query_file_ids(sql: &str, params: &[&dyn rusqlite::ToSql]) -> Result<Vec<i64>, String> {
        let conn = open_conn()?;
        Self::query_file_ids_on(&conn, sql, params)
    }

    pub(crate) fn query_file_ids_on(
        conn: &Connection,
        sql: &str,
        params: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<i64>, String> {
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params, |row| row.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;

        let mut ids = Vec::new();
        for id in rows {
            ids.push(id.map_err(|e| e.to_string())?);
        }
        Ok(ids)
    }

    pub(crate) fn append_condition(where_clause: String, condition: &str) -> String {
        if where_clause.trim().is_empty() {
            format!(" WHERE {condition}")
        } else {
            format!("{where_clause} AND {condition}")
        }
    }


    pub fn get_collection_files(
        collection_id: i64,
        params: &QueryParams,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Self>, String> {
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let where_clause = Self::append_condition(where_clause, "cf.collection_id = ?");

        let mut query = Self::build_base_query();
        query.push_str(" INNER JOIN acollections_files cf ON a.id = cf.file_id");
        query.push_str(&joins);
        query.push_str(&where_clause);

        if params.person_id > 0 {
            query.push_str(" GROUP BY a.id");
        }

        query.push_str(&format!(" ORDER BY {}", Self::build_order_clause(params)));
        query.push_str(" LIMIT ? OFFSET ?");

        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&collection_id);
        final_params.push(&limit);
        final_params.push(&offset);
        Self::query_files(&query, &final_params)
    }


    fn get_collection_files_in_group(
        collection_id: i64,
        params: &QueryParams,
        group_id: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Self>, String> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let Some((group_id_expr, _)) =
            Self::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Ok(Vec::new());
        };
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let where_clause = Self::append_condition(where_clause, "cf.collection_id = ?");

        let mut query = Self::build_base_query();
        query.push_str(" INNER JOIN acollections_files cf ON a.id = cf.file_id");
        query.push_str(&joins);
        query.push_str(&where_clause);
        query.push_str(&format!(" AND {group_id_expr} = ?"));
        query.push_str(" GROUP BY a.id");
        query.push_str(&format!(" ORDER BY {}", Self::build_order_clause(params)));
        query.push_str(" LIMIT ? OFFSET ?");

        let group_id = group_id.to_string();
        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&collection_id);
        final_params.push(&group_id);
        final_params.push(&limit);
        final_params.push(&offset);
        Self::query_files(&query, &final_params)
    }

    pub fn get_collection_grouped_query_rows(
        collection_id: i64,
        params: &QueryParams,
        offset: i64,
        limit: i64,
    ) -> Result<GroupedQueryResult, String> {
        let groups = Self::query_collection_groups(collection_id, params)?;
        Self::build_grouped_query_result(
            groups,
            offset,
            limit,
            |group, group_file_offset, group_file_limit| {
                Self::get_collection_files_in_group(
                    collection_id,
                    params,
                    &group.id,
                    group_file_offset,
                    group_file_limit,
                )
            },
        )
    }



    /// fetch a file info from db by folder_id and file name
    /// Point lookup for a file's row id via the (folder_id, name COLLATE
    /// NOCASE) index. Existence checks and post-insert id recovery only need
    /// the id; the full 50-column+JOIN fetch is reserved for paths that
    /// actually read the stored record.
    fn fetch_file_id(folder_id: i64, file_path: &str) -> Result<Option<i64>, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT id FROM afiles WHERE folder_id = ?1 AND name = ?2",
            params![folder_id, t_utils::get_file_name(file_path)],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn fetch(folder_id: i64, file_path: &str) -> Result<Option<Self>, String> {
        let conn = open_conn()?;
        Self::fetch_with_conn(&conn, folder_id, file_path)
    }

    pub fn fetch_ids_for_target_name(folder_id: i64, file_path: &str) -> Result<Vec<i64>, String> {
        let conn = open_conn()?;
        let name = t_utils::get_file_name(file_path);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let sql = "SELECT id FROM afiles WHERE folder_id = ?1 AND name = ?2 COLLATE NOCASE";
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let sql = "SELECT id FROM afiles WHERE folder_id = ?1 AND name = ?2";
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![folder_id, name], |row| row.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn fetch_with_conn(
        conn: &Connection,
        folder_id: i64,
        file_path: &str,
    ) -> Result<Option<Self>, String> {
        let sql = format!(
            "{} WHERE a.folder_id = ?1 AND a.name = ?2",
            Self::build_base_query()
        );
        conn.query_row(
            &sql,
            params![folder_id, t_utils::get_file_name(file_path)],
            Self::from_row,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    // Browser filters support All, Images (including RAW), RAW only and Videos.
    // Other historical selections are treated as All without rewriting settings.
    pub(crate) fn build_browser_file_type_condition(mask: i64) -> Option<String> {
        match mask {
            2 | 4 | 5 => Self::build_file_type_condition(mask),
            _ => None,
        }
    }

    pub(super) fn build_file_type_condition(mask: i64) -> Option<String> {
        if mask <= 0 {
            return None;
        }

        let mut conditions = Vec::new();
        if mask & 1 == 1 {
            conditions.push("a.file_type = 1".to_string());
        }
        if mask & 2 == 2 {
            conditions.push("a.file_type = 2".to_string());
        }
        if mask & 4 == 4 {
            conditions.push("a.file_type = 3".to_string());
        }

        if conditions.is_empty() || conditions.len() == 3 {
            None
        } else {
            Some(format!("({})", conditions.join(" OR ")))
        }
    }

    /// The scan and all query surfaces share the same exclusion rules. Retained
    /// excluded rows are protected from sweep so restoring a rule restores metadata.
    pub(crate) fn album_scan_predicate(alias: &str) -> String {
        Self::album_query_predicate(alias)
    }

    pub(crate) fn album_media_predicate(file: &str, album: &str) -> String {
        format!("(({album}.file_types & CASE {file}.file_type WHEN 1 THEN 1 WHEN 2 THEN 2 WHEN 3 THEN 4 ELSE 0 END) != 0
            AND ({file}.file_type = 2 OR IFNULL({file}.width, 0) <= 0 OR IFNULL({file}.height, 0) <= 0
                OR {file}.width >= COALESCE({album}.small_image_filter, 0)
                OR {file}.height >= COALESCE({album}.small_image_filter, 0)))")
    }

    pub(crate) fn album_folder_excluded_predicate(folder: &str, album: &str) -> String {
        format!("EXISTS (SELECT 1 FROM json_each({album}.excluded_folders) excluded
            WHERE replace({folder}.path, char(92), '/') = rtrim(replace({album}.path, char(92), '/'), '/') || '/' || excluded.value
            OR substr(replace({folder}.path, char(92), '/'), 1,
                length(rtrim(replace({album}.path, char(92), '/'), '/') || '/' || excluded.value || '/'))
                = rtrim(replace({album}.path, char(92), '/'), '/') || '/' || excluded.value || '/')")
    }

    // Reuse the base query's existing joins for output visibility.
    pub(crate) fn album_joined_filter_predicate(file: &str, folder: &str, album: &str) -> String {
        format!("({album}.id IS NOT NULL AND {} AND NOT ({}))",
            Self::album_media_predicate(file, album),
            Self::album_folder_excluded_predicate(folder, album))
    }

    // Single-folder queries should not materialize exclusions across the library.
    pub(super) fn album_filter_predicate(alias: &str) -> String {
        format!("EXISTS (SELECT 1 FROM afolders scope_folder JOIN albums scope_album
            ON scope_album.id = scope_folder.album_id WHERE scope_folder.id = {alias}.folder_id AND {})",
            Self::album_joined_filter_predicate(alias, "scope_folder", "scope_album"))
    }

    pub(super) fn album_query_predicate(alias: &str) -> String {
        // Materialize excluded folder IDs once per bulk query, not per file.
        format!("(EXISTS (SELECT 1 FROM afolders scope_folder JOIN albums scope_album
            ON scope_album.id = scope_folder.album_id WHERE scope_folder.id = {alias}.folder_id AND {})
            AND {alias}.folder_id NOT IN (
                SELECT excluded_folder.id FROM afolders excluded_folder JOIN albums excluded_album
                ON excluded_album.id = excluded_folder.album_id
                WHERE excluded_album.excluded_folders != '[]' AND {}))",
            Self::album_media_predicate(alias, "scope_album"),
            Self::album_folder_excluded_predicate("excluded_folder", "excluded_album"))
    }

    pub fn is_album_visible(file_id: i64) -> Result<bool, String> {
        Self::is_album_visible_on(&*open_conn()?, file_id)
    }

    pub(super) fn is_album_visible_on(conn: &Connection, file_id: i64) -> Result<bool, String> {
        conn.query_row(&format!("SELECT EXISTS (SELECT 1 FROM afiles a
            JOIN afolders b ON b.id=a.folder_id JOIN albums c ON c.id=b.album_id
            WHERE a.id=?1 AND {})", Self::album_joined_filter_predicate("a", "b", "c")),
            params![file_id], |row| row.get(0)).map_err(|e| e.to_string())
    }

    pub(crate) fn append_album_filter(conditions: &mut Vec<String>) {
        conditions.push(Self::album_query_predicate("a"));
    }

    pub(crate) fn album_filter_sql(alias: &str) -> String {
        format!(" AND {}", Self::album_query_predicate(alias))
    }

    /// insert a file into db if not exists
    /// Returns (file, status)
    /// status: 0 - existing, 1 - new, 2 - updated
    pub fn add_to_db(
        folder_id: i64,
        file_path: &str,
        file_type: i64,
        last_scan_time: i64,
    ) -> Result<(Self, i32), String> {
        Self::add_to_db_with_raw_info(folder_id, file_path, file_type, last_scan_time, None)
    }

    pub fn add_to_db_with_raw_info(
        folder_id: i64,
        file_path: &str,
        file_type: i64,
        last_scan_time: i64,
        raw_info: Option<t_libraw::RawInfo>,
    ) -> Result<(Self, i32), String> {
        let id = Self::fetch(folder_id, file_path)?.and_then(|file| file.id);
        if let Some(id) = id {
            AThumb::with_generation_guard(id, 0, || {
                Self::add_to_db_with_raw_info_locked(
                    folder_id,
                    file_path,
                    file_type,
                    last_scan_time,
                    raw_info,
                )
            })
        } else {
            Self::add_to_db_with_raw_info_locked(
                folder_id,
                file_path,
                file_type,
                last_scan_time,
                raw_info,
            )
        }
    }

    fn add_to_db_with_raw_info_locked(
        folder_id: i64, file_path: &str, file_type: i64, last_scan_time: i64,
        raw_info: Option<t_libraw::RawInfo>,
    ) -> Result<(Self, i32), String> {
        let _xmp_scan = crate::metadata::xmp::sidecar_scan(last_scan_time);
        crate::t_scan_timing::add_catalog_count();
        // Check if the file exists with a point query on (folder_id, name).
        // The full 50-column+JOIN fetch only runs when a stored record
        // actually exists (cloud/metadata re-scan paths read its fields);
        // brand-new files — the hot path of a first import — skip it.
        let fetch_start = Instant::now();
        let mut existing_file = match Self::fetch_file_id(folder_id, file_path)? {
            Some(_) => Self::fetch(folder_id, file_path)?,
            None => None,
        };
        crate::t_scan_timing::add_catalog_phase(
            crate::t_scan_timing::CatalogPhase::Fetch,
            u64::try_from(fetch_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        // Opening an online-only file downloads it: decide from its attributes first.
        let meta_start = Instant::now();
        let metadata = std::fs::metadata(file_path).map_err(|e| e.to_string())?;
        crate::t_scan_timing::add_catalog_phase(
            crate::t_scan_timing::CatalogPhase::FsMeta,
            u64::try_from(meta_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        // Re-establish identity by the matched path after Relink, even for unchanged files.
        if let Some(file) = existing_file.as_mut().filter(|file| file.inode.is_none()) {
            #[cfg(unix)]
            let inode = {
                use std::os::unix::fs::MetadataExt;
                metadata.ino() as i64
            };
            #[cfg(windows)]
            let inode = t_utils::FileInfo::new(file_path)?.inode.cast_signed();
            if inode != 0 && let Some(id) = file.id {
                Self::update_column(id, "inode", &inode)?;
                file.inode = Some(inode);
            }
        }
        let action = cloud_scan_action(
            t_utils::is_cloud_only(&metadata),
            existing_file.as_ref(),
            i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            t_utils::systemtime_to_timestamp(metadata.modified().ok()),
        );
        let existing_id = existing_file.as_ref().and_then(|file| file.id);
        match action {
            CloudScanAction::Read => {}
            CloudScanAction::ReadPending => {
                let file_id = existing_id.ok_or("Existing DB record is missing file id")?;
                let file = Self::update_file_info(file_id, file_path, last_scan_time)?
                    .ok_or("File not found")?;
                // Metadata-only backfills retain valid thumbnails and embeddings.
                return Ok((file, 2));
            }
            CloudScanAction::InsertStub => {
                if Self::cloud_stub(folder_id, file_path, file_type, last_scan_time)?.insert()? == 0 {
                    // Lost an insert race; see the comment on the regular insert below.
                    return Self::add_to_db(folder_id, file_path, file_type, last_scan_time);
                }
                return Self::fetch(folder_id, file_path)?
                    .map(|file| (file, 1))
                    .ok_or_else(|| format!("Inserted file missing from DB: {file_path}"));
            }
            CloudScanAction::MarkSeen => {
                let file_id = existing_id.ok_or("Existing DB record is missing file id")?;
                open_conn()?.execute(
                    "UPDATE afiles SET last_scan_time = ?1, cloud_only = 1 WHERE id = ?2",
                    params![last_scan_time, file_id],
                ).map_err(|e| e.to_string())?;
                let file = existing_file.ok_or("File not found")?;
                return Ok((Self { cloud_only: true, last_scan_time: Some(last_scan_time), ..file }, 0));
            }
            CloudScanAction::UpdateStat => {
                let file_id = existing_id.ok_or("Existing DB record is missing file id")?;
                let info = t_utils::FileInfo::new(file_path)?;
                open_conn()?.execute(
                    "UPDATE afiles SET size = ?1, created_at = ?2, modified_at = ?3, last_scan_time = ?4,
                     cloud_only = 1, metadata_pending = 1 WHERE id = ?5",
                    params![info.file_size, info.created, info.modified, last_scan_time, file_id],
                ).map_err(|e| e.to_string())?;
                bump_catalog_revision();
                let file = existing_file.ok_or("File not found")?;
                // Status 0: keep the old thumbnail ([M1]); status 2 would invalidate it.
                return Ok((Self {
                    size: info.file_size, created_at: info.created, modified_at: info.modified,
                    last_scan_time: Some(last_scan_time), cloud_only: true, metadata_pending: true, ..file
                }, 0));
            }
        }
        if let Some(mut file) = existing_file {
            // The user brought the file back ("Always keep on this device").
            if file.cloud_only {
                if let Some(id) = file.id { Self::update_column(id, "cloud_only", &false)?; }
                file.cloud_only = false;
            }
            // Check the original version independently of preview availability.
            let file_info = t_utils::FileInfo::new(file_path)?;
            // Re-read legacy ISO dates using source-aware timezone handling.
            // Probe failure must not prevent marking the existing file as seen.
            if file_type == 2
                && let Some(id) = file.id
                && file.e_date_time.as_deref().and_then(t_utils::metadata_wallclock_date).is_some()
                && open_conn()?.query_row(
                    "SELECT (COALESCE(dirty, 0) & 512) = 0 FROM axmp_imports WHERE file_id = ?1",
                    [id],
                    |r| r.get::<_, bool>(0),
                ).unwrap_or(true)
                && let Some(date) = t_video::get_video_metadata(file_path).ok().and_then(|meta| meta.e_date_time)
                && let Some(taken) = t_utils::meta_date_to_timestamp(&date)
            {
                open_conn()?.execute(
                    "UPDATE afiles SET e_date_time = ?1, taken_date = ?2 WHERE id = ?3",
                    params![date, taken, id],
                ).map_err(|e| e.to_string())?;
                bump_catalog_revision();
                file.e_date_time = Some(date);
                file.taken_date = Some(taken);
            }
            let modified = file.modified_at != file_info.modified || file.size != file_info.file_size;
            let needs_tiff_dimension_refresh = t_libraw::is_tiff_path(file_path)
                && file.e_orientation.unwrap_or(1) > 4
                && t_image::get_image_dimensions(file_path).is_ok_and(|(width, height)| {
                    file.width != Some(width) || file.height != Some(height)
                });
            // JPEGs indexed before Motion Photo support have no detection marker.
            // Recheck those files once on their next album scan.
            let needs_motion_photo_detection = file_type == 1
                && t_image::is_jpeg_path(file_path)
                && file.motion_photo_offset.is_none();

            if needs_motion_photo_detection
                && !modified
                && !needs_tiff_dimension_refresh
            {
                Self::refresh_motion_photo_detection(&mut file, file_path, last_scan_time)?;
                return Ok((file, 2));
            }

            if modified || needs_tiff_dimension_refresh {
                if let Some(file_id) = file.id {
                    if let Some(mut updated_file) =
                        Self::update_file_info(file_id, file_path, last_scan_time)?
                    {
                        if modified { updated_file.has_embedding = Some(false); }
                        return Ok((updated_file, 2));
                    }
                } else {
                    return Err(format!(
                        "Existing DB record is missing file id, skipping '{file_path}'"
                    ));
                }
            } else {
                // The original is unchanged, but we still update last_scan_time
                // for the mark-and-sweep deletion logic.
                if let Some(file_id) = file.id {
                    let _ = Self::update_column(file_id, "last_scan_time", &last_scan_time);
                    if file.comments.is_none()
                    {
                        if let Some(comment) = t_ai_png::extract_comment(file_path) {
                            if let Ok(conn) = open_conn() {
                                if let Ok(true) = crate::metadata::xmp::import_scanned_description(file_id, comment, &conn) {
                                    if let Ok(Some(refreshed)) = Self::get_file_info(file_id) { file = refreshed; }
                                }
                            }
                        }
                    }
                    if Self::import_scanned_xmp(file_id, file_path, crate::metadata::xmp::XmpImportMode::RescanNonDestructive, None, None)? {
                        if let Some(refreshed) = Self::get_file_info(file_id)? { file = refreshed; }
                    }
                }
            }
            return Ok((file, 0));
        }

        // insert the new file into the database
        let construct_start = Instant::now();
        let mut new_file_struct = Self::new_with_raw_info(folder_id, file_path, file_type, raw_info)?;
        new_file_struct.last_scan_time = Some(last_scan_time);
        let embedded_text = crate::metadata::xmp::is_xmp_import_enabled().then(|| [
            new_file_struct.e_title.take(),
            new_file_struct.e_headline.take(),
            new_file_struct.e_artist.take(),
            new_file_struct.e_copyright.take(),
            new_file_struct.comments.take(),
            new_file_struct.e_sublocation.take(),
            new_file_struct.e_city.take(),
            new_file_struct.e_state.take(),
            new_file_struct.e_country.take(),
            new_file_struct.e_country_code.take(),
        ]);
        // XMP import is deferred to the background queue (knife 3): keep the
        // row marked pending until the worker merges the text back, so a job
        // lost to an app exit is re-run by the next folder scan through the
        // CloudScanAction::ReadPending path instead of silently vanishing.
        let xmp_deferred = embedded_text.is_some() || crate::metadata::xmp::is_xmp_import_enabled();
        if xmp_deferred {
            new_file_struct.metadata_pending = true;
        }
        let inserted = new_file_struct.insert()?;
        crate::t_scan_timing::add_catalog_phase(
            crate::t_scan_timing::CatalogPhase::ConstructInsert,
            u64::try_from(construct_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );

        // A concurrent folder sync or album scan may have inserted the same
        // path after the SELECT above. Re-enter the existing-file path so the
        // winning row is marked as seen by this scan and receives any required
        // metadata or thumbnail refresh.
        if inserted == 0 {
            return Self::add_to_db(folder_id, file_path, file_type, last_scan_time);
        }

        // Skip the full 50-column+JOIN readback: the struct already carries
        // every stored field, and the output-only columns it doesn't have
        // (album_visible/has_thumbnail/has_embedding) match what a fresh row
        // would report. A point query restores just the row id.
        let readback_start = Instant::now();
        let new_file_id = Self::fetch_file_id(folder_id, file_path)?;
        crate::t_scan_timing::add_catalog_phase(
            crate::t_scan_timing::CatalogPhase::Readback,
            u64::try_from(readback_start.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        let new_file = match new_file_id {
            Some(file_id) => {
                // XMP sidecar import (~5 ms/file measured by this probe) is
                // pure metadata catch-up; it moves to the background queue so
                // the catalog write path stays on the hot loop. The probe now
                // measures the enqueue itself, which should stay near zero.
                // Jobs are only queued when XMP import is enabled; the row
                // carries metadata_pending=1 until the worker merges the
                // text back (self-healing on exit loss, see xmp_deferred).
                if xmp_deferred {
                    let xmp_start = Instant::now();
                    crate::t_xmp_queue::enqueue(
                        &t_config::current_library_id().unwrap_or_else(|_| "default".to_string()),
                        file_id,
                        file_path.to_string(),
                        Some(new_file_struct.e_software.clone()),
                        embedded_text,
                    );
                    crate::t_scan_timing::add_catalog_phase(
                        crate::t_scan_timing::CatalogPhase::Xmp,
                        u64::try_from(xmp_start.elapsed().as_micros()).unwrap_or(u64::MAX),
                    );
                }
                new_file_struct.id = Some(file_id);
                Some(new_file_struct)
            }
            None => None,
        };
        new_file
            .map(|f| (f, 1))
            .ok_or_else(|| format!("Inserted file missing from DB: {file_path}"))
    }

    /// Clear the deferred-XMP marker once the background worker has merged
    /// the sidecar/embedded text into the row.
    pub(crate) fn clear_metadata_pending(file_id: i64) {
        if let Ok(conn) = open_conn() {
            if let Err(error) = conn.execute(
                "UPDATE afiles SET metadata_pending = 0 WHERE id = ?1",
                params![file_id],
            ) {
                // metadata_pending does not affect group membership; no revision bump.
                // The flag stays set, so the merge is retried on the next start;
                // record why it did not clear instead of hiding the failure.
                if take_metadata_pending_warning_slot(file_id) {
                    crate::t_log::lap_warn!("metadata_pending not cleared for file {file_id}: {error}");
                }
            }
        }
    }

    /// get a file info from db by file_id
    pub fn get_file_info(file_id: i64) -> Result<Option<Self>, String> {
        let conn = open_conn()?;

        // Prepare the SQL query using the base query and adding the condition for file ID
        let sql = format!("{} WHERE a.id = ?1", Self::build_base_query());

        // Execute the query with file_id as the parameter
        let result = conn
            .query_row(&sql, params![file_id], Self::from_row)
            .optional()
            .map_err(|e| e.to_string())?;

        Ok(result)
    }

    pub fn get_files_by_ids(file_ids: &[i64]) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let valid_ids = file_ids
            .iter()
            .copied()
            .filter(|id| *id > 0)
            .collect::<Vec<_>>();
        let mut files = Vec::with_capacity(valid_ids.len());

        for ids in valid_ids.chunks(500) {
            let placeholders = std::iter::repeat_n("?", ids.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "{} WHERE a.id IN ({})",
                Self::build_base_query(),
                placeholders,
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(ids.iter()), Self::from_row)
                .map_err(|e| e.to_string())?;
            for row in rows {
                files.push(row.map_err(|e| e.to_string())?);
            }
        }

        Ok(files)
    }

    /// Lightweight batch lookup for thumbnail backfill jobs. Returns a map keyed
    /// by file id; missing ids are simply absent and empty input returns empty.
    pub(crate) fn get_thumb_file_info_batch(
        file_ids: &[i64],
    ) -> Result<HashMap<i64, ThumbFileInfo>, String> {
        let mut ids = file_ids
            .iter()
            .copied()
            .filter(|id| *id > 0)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        let mut result = HashMap::new();
        if ids.is_empty() {
            return Ok(result);
        }
        let conn = open_conn()?;
        for chunk in ids.chunks(500) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT a.id, a.name, a.folder_id, COALESCE(a.file_type, 0),
                        COALESCE(a.e_orientation, 1), b.path
                 FROM afiles a
                 JOIN afolders b ON b.id = a.folder_id
                 WHERE a.id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                    let id: i64 = row.get(0)?;
                    let name: String = row.get(1)?;
                    let file_type: i64 = row.get(3)?;
                    let e_orientation: i64 = row.get(4)?;
                    let folder_path: String = row.get(5)?;
                    Ok((
                        id,
                        ThumbFileInfo {
                            file_path: t_utils::get_file_path(&folder_path, &name),
                            file_type,
                            e_orientation,
                        },
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (id, info) = row.map_err(|e| e.to_string())?;
                result.insert(id, info);
            }
        }
        Ok(result)
    }

    /// Whether any catalog media row in a folder shares the sidecar's stem.
    /// This catches cloud-only owners that are absent from the filesystem scan.
    pub fn has_other_media_owner(folder_path: &str, stem: &str) -> Result<bool, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM afiles a JOIN afolders f ON f.id = a.folder_id
                WHERE f.path = ?1
                  AND (lower(a.name) = lower(?2) OR lower(a.name) LIKE lower(?2) || '.%')
            )",
            params![folder_path, stem],
            |row| row.get::<_, bool>(0),
        ).map_err(|e| e.to_string())
    }

    /// Return primary media rows that still reference the given companion ids.
    /// Used by deletion cleanup so a client request cannot orphan a retained
    /// RAW/Live Photo sidecar or its metadata.
    pub fn primary_files_for_companions(companion_ids: &[i64]) -> Result<Vec<(i64, String, i64)>, String> {
        let mut ids = companion_ids.iter().copied().filter(|id| *id > 0).collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = open_conn()?;
        let mut owners = Vec::new();
        for ids in ids.chunks(500) {
            let placeholders = std::iter::repeat_n("?", ids.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT a.id, f.path, a.name, a.live_photo_video_id
                 FROM afiles a JOIN afolders f ON f.id = a.folder_id
                 WHERE a.live_photo_video_id IN ({placeholders})
                   AND a.media_subtype IN ('raw_jpeg_pair', 'live_photo')"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt.query_map(rusqlite::params_from_iter(ids.iter()), |row| {
                let folder: String = row.get(1)?;
                let name: String = row.get(2)?;
                Ok((row.get(0)?, t_utils::get_file_path(&folder, &name), row.get(3)?))
            }).map_err(|e| e.to_string())?;
            for row in rows {
                owners.push(row.map_err(|e| e.to_string())?);
            }
        }
        Ok(owners)
    }

    fn mark_metadata_import_failed(
        conn: &Connection,
        file_id: i64,
        embedded_text: [Option<String>; 10],
    ) -> Result<(), String> {
        let [title, headline, artist, copyright, description, sublocation, city, state, country, country_code] = embedded_text;
        conn.execute(
            "UPDATE afiles SET metadata_pending=1,
                e_title=COALESCE(e_title, NULLIF(?2, '')),
                e_headline=COALESCE(e_headline, NULLIF(?3, '')),
                e_artist=COALESCE(e_artist, NULLIF(?4, '')),
                e_copyright=COALESCE(e_copyright, NULLIF(?5, '')),
                comments=COALESCE(comments, NULLIF(?6, '')),
                e_sublocation=COALESCE(e_sublocation, NULLIF(?7, '')),
                e_city=COALESCE(e_city, NULLIF(?8, '')),
                e_state=COALESCE(e_state, NULLIF(?9, '')),
                e_country=COALESCE(e_country, NULLIF(?10, '')),
                e_country_code=COALESCE(e_country_code, NULLIF(?11, ''))
             WHERE id=?1",
            params![file_id, title, headline, artist, copyright, description, sublocation, city, state, country, country_code],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn import_scanned_xmp(
        file_id: i64,
        file_path: &str,
        mode: crate::metadata::xmp::XmpImportMode,
        extracted_software: Option<Option<&str>>,
        embedded_text: Option<&[Option<String>; 10]>,
    ) -> Result<bool, String> {
        if !crate::metadata::xmp::is_xmp_import_enabled() { return Ok(false); }
        let conn = open_conn()?;
        let result = if let Some(text) = embedded_text {
            crate::metadata::xmp::import_initial_scan(file_id, file_path, &conn, extracted_software, text[4].as_deref())
        } else {
            crate::metadata::xmp::import_with_system(file_id, file_path, &conn, mode, None, extracted_software, None)
        };
        match result {
            Ok(changed) => Ok(changed),
            Err(error) => {
                Self::mark_metadata_import_failed(&conn, file_id, embedded_text.cloned().unwrap_or_default())?;
                remember_refresh_failure(refresh_failure_key("metadata", file_id), metadata_failure_version(file_path),
                    format!("XMP import failed: {error}"), true);
                crate::t_log::lap_warn!("XMP import failed for {file_path}: {error}");
                // The file is valid and must continue through scanning/import.
                // Return the updated row so callers also see its retry marker.
                Ok(true)
            }
        }
    }

    /// Called under the file's generation guard by scan/refresh/viewport work.
    pub(crate) fn refresh_metadata(
        file_id: i64,
        force_metadata: bool,
    ) -> Result<MetadataRefresh, String> {
        let old = Self::get_file_info(file_id)?.ok_or("File not found")?;
        let path = old.file_path.as_deref().ok_or("File path missing")?;
        if !old.album_accessible {
            return Ok(MetadataRefresh {
                file: old,
                size_delta: 0,
                skipped: true,
                warning: None,
            });
        }
        let info = fs::metadata(path).map_err(|e| e.to_string())?;
        let skipped = t_utils::is_cloud_only(&info);
        let checked = chrono::Utc::now().timestamp_millis();
        let _scan = crate::metadata::xmp::sidecar_scan(checked);
        let version = metadata_failure_version(path);
        let failure_key = refresh_failure_key("metadata", file_id);
        if !force_metadata && old.metadata_pending {
            if let Some((message, warning)) = recent_refresh_failure(&failure_key, &version) {
                if warning {
                    return Ok(MetadataRefresh {
                        file: old,
                        size_delta: 0,
                        skipped,
                        warning: Some(message),
                    });
                }
                return Err(message);
            }
        }
        if !skipped && (force_metadata || old.needs_extraction(&info)) {
            let (updated, warning) =
                match Self::update_file_info_with_xmp_error(file_id, path, checked) {
                    Ok(result) => result,
                    Err(error) => {
                        let _ = Self::update_column(file_id, "metadata_pending", &true);
                        remember_refresh_failure(failure_key, version, error.clone(), false);
                        return Err(error);
                    }
                };
            if let Some(message) = warning.as_ref() {
                remember_refresh_failure(failure_key.clone(), version, message.clone(), true);
            } else if let Ok(mut failures) = REFRESH_FAILURES
                .get_or_init(|| Mutex::new(HashMap::new()))
                .lock()
            {
                failures.remove(&failure_key);
            }
            let file = updated.ok_or("File disappeared during refresh")?;
            return Ok(MetadataRefresh {
                size_delta: Self::item_size(&file) - Self::item_size(&old),
                file,
                skipped: false,
                warning,
            });
        }
        let mut system_metadata = None;
        let import_needed = crate::metadata::xmp::is_xmp_import_enabled()
            && old.metadata_needs_refresh(&mut system_metadata)?;
        let source_changed = old.size != i64::try_from(info.len()).unwrap_or(i64::MAX)
            || old.modified_at != t_utils::systemtime_to_timestamp(info.modified().ok());
        if !import_needed && (!skipped || !source_changed) {
            return Ok(MetadataRefresh {
                file: old,
                size_delta: 0,
                skipped,
                warning: None,
            });
        }
        let warning = if import_needed {
            open_conn().and_then(|conn| {
                crate::metadata::xmp::import_with_system(
                    file_id,
                    path,
                    &conn,
                    crate::metadata::xmp::XmpImportMode::RefreshNonDestructive,
                    system_metadata,
                    None,
                    None,
                )
            })
            .err()
            .map(|e| format!("XMP import failed: {e}"))
        } else {
            None
        };
        // Checking an online-only original never hydrates it or consumes pending work.
        if skipped {
            let changed = old.size != i64::try_from(info.len()).unwrap_or(i64::MAX)
                || old.modified_at != t_utils::systemtime_to_timestamp(info.modified().ok());
            open_conn()?.execute("UPDATE afiles SET cloud_only=1,metadata_pending=CASE WHEN ?2 THEN 1 ELSE metadata_pending END,
                size=?3,modified_at=?4 WHERE id=?1", params![file_id,changed,i64::try_from(info.len()).unwrap_or(i64::MAX),t_utils::systemtime_to_timestamp(info.modified().ok())])
                .map_err(|e| e.to_string())?;
        } else if warning.is_some() {
            Self::update_column(file_id, "metadata_pending", &true)?;
        }
        if let Some(message) = warning.as_ref() {
            remember_refresh_failure(failure_key, version, message.clone(), true);
        }
        Self::update_column(file_id, "last_scan_time", &checked)?;
        let file = Self::get_file_info(file_id)?.ok_or("File disappeared during refresh")?;
        Ok(MetadataRefresh {
            size_delta: Self::item_size(&file) - Self::item_size(&old),
            file,
            skipped,
            warning,
        })
    }

    pub(crate) fn needs_extraction(&self, info: &fs::Metadata) -> bool {
        self.metadata_pending
            || self.last_scan_time.unwrap_or(0) <= 0
            || self.cloud_only
            || self.size != i64::try_from(info.len()).unwrap_or(i64::MAX)
            || self.modified_at != t_utils::systemtime_to_timestamp(info.modified().ok())
    }

    /// Check source versions without parsing media or downloading originals.
    /// Retain any system-attribute read for the import in this refresh request.
    fn metadata_needs_refresh(
        &self,
        system_metadata: &mut Option<crate::metadata::system::SystemMetadata>,
    ) -> Result<bool, String> {
        let old = self;
        let path = old.file_path.as_deref().ok_or("File path missing")?;
        let info = std::fs::metadata(path).map_err(|e| e.to_string())?;
        let scanned = old.last_scan_time.unwrap_or(0);
        if !t_utils::is_cloud_only(&info) && old.needs_extraction(&info) {
            return Ok(true);
        }
        if t_utils::is_cloud_only(&info)
            && (scanned <= 0
                || old.size != i64::try_from(info.len()).unwrap_or(i64::MAX)
                || old.modified_at != t_utils::systemtime_to_timestamp(info.modified().ok()))
        {
            return Ok(true);
        }
        let sidecar = crate::metadata::xmp::find_xmp_sidecar(Path::new(path));
        if let Some(sidecar) = &sidecar {
            let modified = std::fs::metadata(sidecar)
                .and_then(|info| info.modified())
                .map_err(|e| e.to_string())?;
            if chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis() > scanned {
                return Ok(true);
            }
        }
        if crate::metadata::xmp::is_xmp_import_enabled() && !t_utils::is_cloud_only(&info) {
            let snapshot =
                system_metadata.insert(crate::metadata::system::read_system(Path::new(path)));
            let previous: Option<String> = open_conn()?
                .query_row(
                    "SELECT fingerprint FROM axmp_imports WHERE file_id=?1",
                    [old.id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| error.to_string())?
                .flatten();
            return Ok(previous.is_none_or(|value| {
                !value.starts_with(crate::metadata::schema::IMPORT_PREFIX)
                    || !value.ends_with(&format!(":{}", snapshot.fingerprint))
                    || (sidecar.is_none() && crate::metadata::xmp::fingerprint_has_capture_override(&value))
            }));
        }
        Ok(false)
    }

    /// Update file info while preserving catalog edits and pairing.
    pub fn update_file_info(
        file_id: i64,
        file_path: &str,
        last_scan_time: i64,
    ) -> Result<Option<Self>, String> {
        let (file, error) = Self::update_file_info_with_xmp_error(file_id, file_path, last_scan_time)?;
        if let Some(error) = error { crate::t_log::lap_warn!("File metadata updated with warning: {error}"); }
        Ok(file)
    }

    /// Return successful file metadata even if the subsequent XMP import fails.
    fn is_transient_metadata_read_error(error: &str) -> bool {
        let lower = error.to_ascii_lowercase();
        lower.contains("resource temporarily unavailable")
            || lower.contains("stale")
            || lower.contains("busy")
            || lower.contains("used by another process")
            || lower.contains("no such file")
            || lower.contains("cannot find the file")
            || lower.contains("unexpected end of file")
            || lower.contains("failed to fill whole buffer")
    }

    pub(super) fn extract_with_stability<T>(
        mut version_fn: impl FnMut() -> String,
        mut extract_fn: impl FnMut() -> Result<T, String>,
        retry_delay: Duration,
    ) -> Result<T, String> {
        const MAX_ATTEMPTS: usize = 3;
        for attempt in 0..MAX_ATTEMPTS {
            let version = version_fn();
            let extracted = extract_fn();
            let current = version_fn();
            if current == version {
                match extracted {
                    Ok(value) => return Ok(value),
                    Err(err)
                        if attempt + 1 < MAX_ATTEMPTS
                            && Self::is_transient_metadata_read_error(&err) =>
                    {
                        std::thread::sleep(retry_delay.saturating_mul(u32::try_from(attempt).unwrap_or(u32::MAX).saturating_add(1)));
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            if attempt + 1 == MAX_ATTEMPTS {
                return Err(match extracted {
                    Err(err) => err,
                    Ok(_) => "Source changed during metadata extraction".into(),
                });
            }
            std::thread::sleep(retry_delay.saturating_mul(u32::try_from(attempt).unwrap_or(u32::MAX).saturating_add(1)));
        }
        unreachable!()
    }

    pub fn update_file_info_with_xmp_error(
        file_id: i64,
        file_path: &str,
        last_scan_time: i64,
    ) -> Result<(Option<Self>, Option<String>), String> {
        let _xmp_scan = crate::metadata::xmp::sidecar_scan(last_scan_time);
        // get old file info
        let old_file_info =
            Self::get_file_info(file_id)?.ok_or_else(|| "File not found".to_string())?;
        let file_type = old_file_info.file_type.unwrap_or(0);

        // Retry briefly when file attributes revalidate during extraction (e.g. SMB stat caches
        // refreshing on open/read) or an external editor finishes writing an update.
        let (mut new_file_info, embedded_read_ok) = Self::extract_with_stability(
            || source_version(file_path),
            || Self::new_with_raw_info_and_status(old_file_info.folder_id, file_path, file_type, None),
            Duration::from_millis(120),
        )?;
        new_file_info.id = Some(file_id);
        new_file_info.is_favorite = old_file_info.is_favorite;
        new_file_info.rating = old_file_info.rating;
        new_file_info.rotate = old_file_info.rotate;
        if old_file_info.comments.is_some()
        {
            new_file_info.comments = old_file_info.comments;
        }
        new_file_info.has_tags = old_file_info.has_tags;
        new_file_info.has_thumbnail = old_file_info.has_thumbnail;
        new_file_info.has_embedding = old_file_info.has_embedding;
        // Live Photo / RAW+JPEG pairing is derived from the scan-time pairing
        // pass, not from re-extracting metadata, so retain it when this refresh
        // does not identify an embedded Motion Photo.
        if new_file_info.media_subtype.is_none()
            && matches!(
                old_file_info.media_subtype.as_deref(),
                Some("live_photo" | "raw_jpeg_pair")
            )
        {
            new_file_info.media_subtype = old_file_info.media_subtype.clone();
            new_file_info.live_photo_video_id = old_file_info.live_photo_video_id;
        }
        new_file_info.last_scan_time = Some(last_scan_time);

        // Source text is replaced atomically by the importer. Keep the last
        // successful values if the sidecar cannot be imported after extraction.
        let import_xmp = crate::metadata::xmp::is_xmp_import_enabled();
        let mut extracted_software = None;
        let mut embedded_text = Default::default();
        if import_xmp {
            embedded_text = [
                new_file_info.e_title.take(),
                new_file_info.e_headline.take(),
                new_file_info.e_artist.take(),
                new_file_info.e_copyright.take(),
                None,
                new_file_info.e_sublocation.take(),
                new_file_info.e_city.take(),
                new_file_info.e_state.take(),
                new_file_info.e_country.take(),
                new_file_info.e_country_code.take(),
            ];
            extracted_software = std::mem::replace(&mut new_file_info.e_software, old_file_info.e_software.clone());
        }

        // update the file info
        Self::update(file_id, &new_file_info, import_xmp, embedded_read_ok)?;
        Self::update_column(file_id, "cloud_only", &false)?;

        let mut import_error = None;
        if import_xmp {
            if let Err(error) = open_conn().and_then(|conn| {
                crate::metadata::xmp::import_with_system(
                    file_id,
                    file_path,
                    &conn,
                    crate::metadata::xmp::XmpImportMode::RefreshNonDestructive,
                    None,
                    Some(extracted_software.as_deref()),
                    Some(&new_file_info),
                )
            }) {
                // Keep successful metadata, but make the failed import retryable.
                Self::mark_metadata_import_failed(&*open_conn()?, file_id, embedded_text)?;
                let message = format!("XMP import failed: {error}");
                remember_refresh_failure(refresh_failure_key("metadata", file_id), metadata_failure_version(file_path), message.clone(), true);
                import_error = Some(message);
            }
        }

        let content_changed = old_file_info.size != new_file_info.size
            || old_file_info.modified_at != new_file_info.modified_at;
        if content_changed || old_file_info.width != new_file_info.width || old_file_info.height != new_file_info.height
            || old_file_info.e_orientation != new_file_info.e_orientation {
            AThumb::mark_stale(file_id)?;
        }
        if content_changed { Self::update_column(file_id, "embeds", &Option::<Vec<u8>>::None)?; }
        Ok((Self::get_file_info(file_id)?, import_error))
    }

    /// Backfill Motion Photo metadata without re-extracting all file metadata.
    fn refresh_motion_photo_detection(
        file: &mut Self,
        file_path: &str,
        last_scan_time: i64,
    ) -> Result<(), String> {
        let file_id = file
            .id
            .ok_or_else(|| "File is missing an id".to_string())?;
        if let Some(offset) = crate::t_motion_photo::detect_motion_photo(Path::new(file_path)) {
            file.media_subtype = Some("motion_photo".to_string());
            file.motion_photo_offset = Some(i64::try_from(offset).unwrap_or(i64::MAX));
        } else {
            // Preserve sidecar-derived pairings; they are maintained by the
            // dedicated Live Photo / RAW+JPEG pairing pass.
            if !matches!(
                file.media_subtype.as_deref(),
                Some("live_photo" | "raw_jpeg_pair")
            ) {
                file.media_subtype = None;
            }
            file.motion_photo_offset = Some(0);
        }
        file.last_scan_time = Some(last_scan_time);

        open_conn()?
            .execute(
                "UPDATE afiles
                 SET media_subtype = ?1, motion_photo_offset = ?2, last_scan_time = ?3
                 WHERE id = ?4",
                params![
                    file.media_subtype,
                    file.motion_photo_offset,
                    file.last_scan_time,
                    file_id,
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// update a file column value
    pub fn update_column(
        file_id: i64,
        column: &str,
        value: &dyn rusqlite::ToSql,
    ) -> Result<usize, String> {
        let conn = open_conn()?;
        Self::update_column_with_conn(&conn, file_id, column, value)
    }

    pub fn update_column_with_conn(
        conn: &Connection,
        file_id: i64,
        column: &str,
        value: &dyn rusqlite::ToSql,
    ) -> Result<usize, String> {
        let query = update_column_statement("afiles", column)?;
        let changed = conn.execute(&query, params![value, file_id])
            .map_err(|e| e.to_string())?;
        if changed > 0 {
            bump_catalog_revision();
        }
        Ok(changed)
    }

    pub fn batch_rename_names(updates: &[(i64, String, String, String)]) -> Result<(), String> {
        let mut conn = open_conn()?;
        Self::batch_rename_names_with_conn(&mut conn, updates)
    }

    pub(crate) fn batch_rename_names_with_conn(
        conn: &mut Connection,
        updates: &[(i64, String, String, String)],
    ) -> Result<(), String> {
        let tx = conn.transaction().map_err(|error| error.to_string())?;
        let mut staged = Vec::with_capacity(updates.len());
        for (id, old_name, _, _) in updates {
            let temporary = format!(".lap-rename-{}.tmp", uuid::Uuid::new_v4());
            let changed = tx
                .execute(
                    "UPDATE afiles SET name = ?1 WHERE id = ?2 AND name = ?3",
                    params![temporary, id, old_name],
                )
                .map_err(|error| error.to_string())?;
            if changed != 1 {
                return Err("A file changed during batch rename.".into());
            }
            staged.push(temporary);
        }
        for ((id, _, new_name, sort_key), temporary) in updates.iter().zip(&staged) {
            let changed = tx
                .execute(
                    "UPDATE afiles SET name = ?1, name_pinyin = ?2 WHERE id = ?3 AND name = ?4",
                    params![new_name, sort_key, id, temporary],
                )
                .map_err(|error| error.to_string())?;
            if changed != 1 {
                return Err("A file changed during batch rename.".into());
            }
        }
        tx.commit().map_err(|error| error.to_string())?;
        bump_catalog_revision();
        Ok(())
    }

    pub fn batch_update_names(updates: &[(i64, String, Option<String>)]) -> Result<usize, String> {
        if updates.is_empty() {
            return Ok(0);
        }

        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut changed = 0usize;
        for (file_id, name, name_pinyin) in updates {
            changed += tx
                .execute(
                    "UPDATE afiles SET name = ?1, name_pinyin = ?2 WHERE id = ?3",
                    params![name, name_pinyin, file_id],
                )
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        if changed > 0 {
            bump_catalog_revision();
        }
        Ok(changed)
    }

    pub fn batch_update_metadata(
        file_ids: &[i64],
        is_favorite: Option<bool>,
        rating: Option<i32>,
        culling_flag: Option<i32>,
        rotate_delta: Option<i32>,
        comment: Option<&str>,
    ) -> Result<usize, String> {
        if file_ids.is_empty() {
            return Ok(0);
        }

        let mut conn = open_conn()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut updated = 0;

        if let Some(value) = is_favorite {
            let mut stmt = tx
                .prepare_cached("UPDATE afiles SET is_favorite = ?1 WHERE id = ?2")
                .map_err(|e| e.to_string())?;
            for file_id in file_ids {
                updated += stmt
                    .execute(params![value, file_id])
                    .map_err(|e| e.to_string())?;
            }
        }
        if let Some(value) = rating {
            let clamped = value.clamp(0, 5);
            let mut stmt = tx
                .prepare_cached("UPDATE afiles SET rating = ?1 WHERE id = ?2")
                .map_err(|e| e.to_string())?;
            for file_id in file_ids {
                updated += stmt
                    .execute(params![clamped, file_id])
                    .map_err(|e| e.to_string())?;
            }
        }
        if let Some(value) = culling_flag {
            let clamped = value.clamp(0, 2);
            let mut stmt = tx
                .prepare_cached("UPDATE afiles SET culling_flag = ?1 WHERE id = ?2")
                .map_err(|e| e.to_string())?;
            for file_id in file_ids {
                updated += stmt
                    .execute(params![clamped, file_id])
                    .map_err(|e| e.to_string())?;
            }
        }
        if let Some(value) = rotate_delta {
            let mut stmt = tx
                .prepare_cached(
                    "UPDATE afiles
                     SET rotate = ((COALESCE(rotate, 0) + ?1) % 360 + 360) % 360
                     WHERE id = ?2",
                )
                .map_err(|e| e.to_string())?;
            for file_id in file_ids {
                updated += stmt
                    .execute(params![value, file_id])
                    .map_err(|e| e.to_string())?;
            }
        }
        if let Some(value) = comment {
            let mut stmt = tx
                .prepare_cached("UPDATE afiles SET comments = ?1 WHERE id = ?2")
                .map_err(|e| e.to_string())?;
            for file_id in file_ids {
                updated += stmt
                    .execute(params![value, file_id])
                    .map_err(|e| e.to_string())?;
            }
        }

        tx.commit().map_err(|e| e.to_string())?;
        if updated > 0 {
            bump_catalog_revision();
        }
        Ok(updated)
    }

    pub fn pair_live_photos_in_folder(
        folder_id: i64,
        affected_names: &HashSet<String>,
        refresh_missing_identifiers: bool,
    ) -> Result<usize, String> {
        if let Some(folder) = AFolder::get_by_id(folder_id)? {
            let album = Album::get_album_by_id(folder.album_id)?;
            if album.excludes_path(Path::new(&folder.path)) { return Ok(0); }
            if album.file_types & 3 != 3 { return Self::clear_live_photo_pairs_in_folder(folder_id); }
        }
        #[derive(Clone)]
        struct Candidate {
            id: i64,
            name: String,
            file_type: i64,
            content_identifier: Option<String>,
            media_subtype: Option<String>,
            live_photo_video_id: Option<i64>,
        }

        fn lower_ext(name: &str) -> String {
            Path::new(name)
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
        }

        fn lower_stem(name: &str) -> Option<String> {
            Path::new(name)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_ascii_lowercase)
        }

        fn video_match_stems(name: &str) -> Vec<String> {
            let Some(stem) = lower_stem(name) else {
                return Vec::new();
            };
            let mut stems = vec![stem.clone()];
            if let Some(stripped) = stem.strip_suffix("_hevc") {
                if !stripped.is_empty() {
                    stems.push(stripped.to_string());
                }
            }
            stems
        }

        fn is_live_photo_image(candidate: &Candidate) -> bool {
            if candidate.file_type != 1 {
                return false;
            }
            matches!(
                lower_ext(&candidate.name).as_str(),
                "heic" | "heif" | "hif" | "jpg" | "jpeg"
            )
        }

        fn is_live_photo_video(candidate: &Candidate) -> bool {
            if candidate.file_type != 2 || lower_ext(&candidate.name) != "mov" {
                return false;
            }
            has_content_identifier(candidate)
        }

        fn has_filename_video_candidate(
            candidate: &Candidate,
            video_stems: &HashSet<String>,
        ) -> bool {
            is_live_photo_image(candidate)
                && lower_stem(&candidate.name)
                    .is_some_and(|stem| video_stems.contains(&stem))
        }

        fn has_content_identifier(candidate: &Candidate) -> bool {
            content_identifier_key(candidate).is_some()
        }

        fn content_identifier_key(candidate: &Candidate) -> Option<String> {
            let identifier = candidate
                .content_identifier
                .as_ref()
                .map(|identifier| identifier.trim())
                .filter(|identifier| !identifier.is_empty())?;
            Some(identifier.to_ascii_lowercase())
        }

        if affected_names.is_empty() {
            return Ok(0);
        }

        // Restrict pairing to the filename stems touched by this sync. Include
        // both the normal and _HEVC MOV forms for every affected stem.
        let mut affected_stems = HashSet::new();
        for name in affected_names {
            let Some(stem) = lower_stem(name) else {
                continue;
            };
            affected_stems.insert(stem.clone());
            if let Some(stripped) = stem.strip_suffix("_hevc") {
                if !stripped.is_empty() {
                    affected_stems.insert(stripped.to_string());
                }
            }
        }
        if affected_stems.is_empty() {
            return Ok(0);
        }

        let mut candidate_names = HashSet::new();
        for stem in affected_stems {
            for extension in ["heic", "heif", "hif", "jpg", "jpeg", "mov"] {
                candidate_names.insert(format!("{stem}.{extension}"));
            }
            candidate_names.insert(format!("{stem}_hevc.mov"));
        }

        let conn = open_conn()?;
        {
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS live_photo_candidate_names (
                    name TEXT PRIMARY KEY
                );
                DELETE FROM live_photo_candidate_names;",
            )
            .map_err(|e| e.to_string())?;
            let mut stmt = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO live_photo_candidate_names (name) VALUES (?1)",
                )
                .map_err(|e| e.to_string())?;
            for name in candidate_names {
                stmt.execute(params![name]).map_err(|e| e.to_string())?;
            }
            drop(stmt);
            tx.commit().map_err(|e| e.to_string())?;
        }

        let folder_path: String = conn
            .query_row(
                "SELECT path FROM afolders WHERE id = ?1",
                params![folder_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;

        let candidates = {
            let mut stmt = conn
                .prepare(
                    &format!("SELECT a.id, a.name, a.file_type, a.content_identifier,
                            a.media_subtype, a.live_photo_video_id
                     FROM afiles a
                     JOIN live_photo_candidate_names candidates
                       ON a.name = candidates.name COLLATE NOCASE
                     WHERE a.folder_id = ?1 AND {}", Self::album_filter_predicate("a")),
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![folder_id], |row| {
                    Ok(Candidate {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        file_type: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                        content_identifier: row.get(3)?,
                        media_subtype: row.get(4)?,
                        live_photo_video_id: row.get(5)?,
                    })
                })
                .map_err(|e| e.to_string())?;

            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };

        let mut video_stems = HashSet::<String>::new();
        for candidate in &candidates {
            if candidate.file_type == 2 && lower_ext(&candidate.name) == "mov" {
                for stem in video_match_stems(&candidate.name) {
                    video_stems.insert(stem);
                }
            }
        }

        let mut image_stems = HashSet::<String>::new();
        for candidate in &candidates {
            if is_live_photo_image(candidate) {
                if let Some(stem) = lower_stem(&candidate.name) {
                    image_stems.insert(stem);
                }
            }
        }

        let mut candidates = candidates;
        let mut identifier_updates = Vec::<(i64, String)>::new();
        for candidate in candidates.iter_mut().filter(|candidate| {
            candidate.file_type == 2
                && lower_ext(&candidate.name) == "mov"
                && video_match_stems(&candidate.name)
                    .iter()
                    .any(|stem| image_stems.contains(stem))
        }) {
            if candidate.content_identifier.is_none()
                || (refresh_missing_identifiers && !has_content_identifier(candidate))
            {
                let file_path = PathBuf::from(&folder_path).join(&candidate.name);
                let file_path = file_path.to_string_lossy();
                // Probing an online-only video would download it; it is probed once local.
                if !t_utils::content_readable(&file_path) {
                    continue;
                }
                let identifier = t_video::get_video_metadata(&file_path)
                    .ok()
                    .and_then(|metadata| metadata.content_identifier)
                    .unwrap_or_default();
                identifier_updates.push((candidate.id, identifier.clone()));
                candidate.content_identifier = Some(identifier);
            }
        }

        let mut video_identifiers_by_stem = HashMap::<String, HashSet<String>>::new();
        for video in &candidates {
            if !is_live_photo_video(video) {
                continue;
            }
            let Some(identifier) = content_identifier_key(video) else {
                continue;
            };
            for stem in video_match_stems(&video.name) {
                video_identifiers_by_stem
                    .entry(stem)
                    .or_default()
                    .insert(identifier.clone());
            }
        }

        for image in candidates
            .iter_mut()
            .filter(|candidate| has_filename_video_candidate(candidate, &video_stems))
        {
            let Some(stem) = lower_stem(&image.name) else {
                continue;
            };
            let Some(video_identifiers) = video_identifiers_by_stem.get(&stem) else {
                continue;
            };
            if content_identifier_key(image)
                .is_some_and(|identifier| video_identifiers.contains(&identifier))
            {
                continue;
            }

            let file_path = PathBuf::from(&folder_path).join(&image.name);
            let file_path = file_path.to_string_lossy();
            // Reading an online-only image would download it; filename pairing still applies.
            if !t_utils::content_readable(&file_path) {
                continue;
            }
            let identifier = crate::metadata::apple_sidecar::scan_apple_content_identifiers(&file_path)
                .into_iter()
                .map(|identifier| identifier.to_ascii_lowercase())
                .find(|identifier| video_identifiers.contains(identifier))
                .unwrap_or_default();
            if image.content_identifier.as_deref() != Some(identifier.as_str()) {
                identifier_updates.push((image.id, identifier.clone()));
                image.content_identifier = Some(identifier);
            }
        }

        // Build filename candidates first. Content Identifier only confirms a
        // candidate pair; it must never select a MOV from another filename.
        let mut videos_by_stem = HashMap::<String, Vec<usize>>::new();
        for (index, video) in candidates.iter().enumerate() {
            if is_live_photo_video(video) {
                for stem in video_match_stems(&video.name) {
                    videos_by_stem.entry(stem).or_default().push(index);
                }
            }
        }

        // A copied Live Photo keeps its Content Identifier. Consume each MOV
        // once so copied filename pairs remain independent resources.
        let mut desired_pairs = HashMap::<i64, i64>::new();
        let mut used_video_ids = HashSet::<i64>::new();
        for image in candidates.iter().filter(|candidate| {
            has_filename_video_candidate(candidate, &video_stems)
                && has_content_identifier(candidate)
        }) {
            let Some(image_stem) = lower_stem(&image.name) else {
                continue;
            };
            let Some(image_identifier) = content_identifier_key(image) else {
                continue;
            };
            let matching_video = videos_by_stem
                .get(&image_stem)
                .into_iter()
                .flatten()
                .map(|index| &candidates[*index])
                .filter(|video| {
                    !used_video_ids.contains(&video.id)
                        && content_identifier_key(video).as_deref()
                            == Some(image_identifier.as_str())
                })
                .min_by_key(|video| {
                    (
                        lower_stem(&video.name).as_deref() != Some(image_stem.as_str()),
                        video.id,
                    )
                });
            if let Some(video) = matching_video {
                used_video_ids.insert(video.id);
                desired_pairs.insert(image.id, video.id);
            }
        }

        let changed_candidates = candidates
            .iter()
            .filter(|candidate| is_live_photo_image(candidate))
            .filter_map(|candidate| {
                let desired_video_id = desired_pairs.get(&candidate.id).copied();
                let is_current = match desired_video_id {
                    Some(video_id) => {
                        candidate.live_photo_video_id == Some(video_id)
                            && candidate.media_subtype.as_deref() == Some("live_photo")
                    }
                    None => {
                        candidate.live_photo_video_id.is_none()
                            && candidate.media_subtype.as_deref() != Some("live_photo")
                    }
                };
                (!is_current).then_some((candidate.id, desired_video_id))
            })
            .collect::<Vec<_>>();

        if changed_candidates.is_empty() && identifier_updates.is_empty() {
            return Ok(0);
        }

        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        {
            let mut update_identifier = tx
                .prepare_cached("UPDATE afiles SET content_identifier = ?1 WHERE id = ?2")
                .map_err(|e| e.to_string())?;
            for (file_id, identifier) in &identifier_updates {
                update_identifier
                    .execute(params![identifier, file_id])
                    .map_err(|e| e.to_string())?;
            }
        }
        for (image_id, video_id) in &changed_candidates {
            match video_id {
                Some(video_id) => tx
                    .execute(
                        "UPDATE afiles
                         SET media_subtype = 'live_photo', live_photo_video_id = ?1
                         WHERE id = ?2",
                        params![video_id, image_id],
                    )
                    .map_err(|e| e.to_string())?,
                None => tx
                    .execute(
                        "UPDATE afiles
                         SET media_subtype = NULL, live_photo_video_id = NULL
                         WHERE id = ?1",
                        params![image_id],
                    )
                    .map_err(|e| e.to_string())?,
            };
        }
        tx.commit().map_err(|e| e.to_string())?;
        bump_catalog_revision();
        Ok(changed_candidates.len())
    }

    /// Returns whether a folder has a MOV candidate and any existing Live Photo
    /// associations. This lets a full album scan avoid loading every file in
    /// ordinary folders solely to decide whether pairing is needed.
    pub fn live_photo_folder_state(folder_id: i64) -> Result<(bool, bool), String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT
                EXISTS(
                    SELECT 1 FROM afiles
                    WHERE folder_id = ?1
                      AND name LIKE '%.mov' COLLATE NOCASE
                ),
                EXISTS(
                    SELECT 1 FROM afiles
                    WHERE folder_id = ?1
                      AND media_subtype = 'live_photo'
                )",
            params![folder_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|error| error.to_string())
    }

    /// Removes stale image-to-video associations after a companion MOV has
    /// disappeared from a folder.
    pub fn clear_live_photo_pairs_in_folder(folder_id: i64) -> Result<usize, String> {
        let conn = open_conn()?;
        let changed = conn.execute(
            "UPDATE afiles
             SET media_subtype = NULL, live_photo_video_id = NULL
             WHERE folder_id = ?1 AND media_subtype = 'live_photo'",
            params![folder_id],
        )
        .map_err(|error| error.to_string())?;
        if changed > 0 {
            bump_catalog_revision();
        }
        Ok(changed)
    }

    pub fn live_photo_component_files(file_id: i64) -> Result<Vec<Self>, String> {
        Self::grouped_component_files(file_id, true)
    }

    pub(crate) fn grouped_component_files(file_id: i64, group_raw_pairs: bool) -> Result<Vec<Self>, String> {
        let Some(file) = Self::get_file_info(file_id)? else {
            return Ok(Vec::new());
        };
        if file.media_subtype.as_deref() == Some("raw_jpeg_pair") && !group_raw_pairs {
            return Ok(Vec::new());
        }
        let Some(video_id) = file.live_photo_video_id.filter(|id| *id > 0) else {
            return Ok(Vec::new());
        };
        let mut components = Self::get_files_by_ids(&[video_id])?;
        if file.media_subtype.as_deref() == Some("raw_jpeg_pair") {
            components.retain(|component| component.media_subtype.as_deref() != Some("live_photo"));
        }
        Ok(components)
    }

    pub(crate) fn reconcile_raw_jpeg_pairs(enabled: bool) -> Result<(), String> {
        if !enabled {
            open_conn()?.execute(
                "UPDATE afiles SET media_subtype = NULL, live_photo_video_id = NULL
                 WHERE media_subtype = 'raw_jpeg_pair'",
                [],
            ).map_err(|error| error.to_string())?;
            return Ok(());
        }
        // Visit every folder so pairs whose companion disappeared are cleared,
        // not only the folders that still have both file types.
        let folders = AFolder::get_all()?
            .into_iter()
            .filter(|folder| folder.album_id > 0)
            .filter_map(|folder| folder.id)
            .collect::<Vec<_>>();
        for folder_id in folders {
            Self::pair_raw_jpeg_in_folder(folder_id)?;
        }
        Ok(())
    }

    pub fn pair_raw_jpeg_in_folder(folder_id: i64) -> Result<usize, String> {
        if let Some(folder) = AFolder::get_by_id(folder_id)? {
            let album = Album::get_album_by_id(folder.album_id)?;
            if album.excludes_path(Path::new(&folder.path)) { return Ok(0); }
            if album.file_types & 5 != 5 { return Self::clear_raw_jpeg_pairs_in_folder(folder_id); }
        }
        fn stem(name: &str) -> Option<String> { Path::new(name).file_stem()?.to_str().map(str::to_ascii_lowercase) }
        fn ext(name: &str) -> String { Path::new(name).extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase() }
        let files = Self::get_files_by_folder_id(folder_id)?;
        let mut companions = HashMap::<String, Vec<i64>>::new();
        let mut raws = HashMap::<String, usize>::new();
        for file in &files {
            if !file.album_visible { continue; }
            if file.media_subtype.as_deref() != Some("live_photo")
                && matches!(ext(&file.name).as_str(), "jpg" | "jpeg" | "heic" | "heif" | "hif")
            {
                if let (Some(id), Some(file_stem)) = (file.id, stem(&file.name)) { companions.entry(file_stem).or_default().push(id); }
            }
            if t_common::RAW_IMGS.iter().any(|raw| raw.eq_ignore_ascii_case(&ext(&file.name))) {
                if let Some(file_stem) = stem(&file.name) {
                    *raws.entry(file_stem).or_default() += 1;
                }
            }
        }
        let mut updates = Vec::new();
        for file in &files {
            if !t_common::RAW_IMGS.iter().any(|raw| raw.eq_ignore_ascii_case(&ext(&file.name))) { continue; }
            let (Some(id), Some(file_stem)) = (file.id, stem(&file.name)) else { continue; };
            let candidates = companions.get(&file_stem).cloned().unwrap_or_default();
            let desired = (file.album_visible && raws.get(&file_stem) == Some(&1) && candidates.len() == 1)
                .then(|| candidates.first().copied())
                .flatten();
            let current = (file.media_subtype.as_deref() == Some("raw_jpeg_pair")).then_some(file.live_photo_video_id).flatten();
            if desired != current { updates.push((id, desired)); }
        }
        if updates.is_empty() { return Ok(0); }
        let mut conn = open_conn()?; let tx = conn.transaction().map_err(|error| error.to_string())?;
        for (id, companion) in &updates {
            if let Some(companion) = companion { tx.execute("UPDATE afiles SET media_subtype = 'raw_jpeg_pair', live_photo_video_id = ?1 WHERE id = ?2", params![companion, id]).map_err(|error| error.to_string())?; }
            else { tx.execute("UPDATE afiles SET media_subtype = NULL, live_photo_video_id = NULL WHERE id = ?1 AND media_subtype = 'raw_jpeg_pair'", params![id]).map_err(|error| error.to_string())?; }
        }
        tx.commit().map_err(|error| error.to_string())?;
        bump_catalog_revision();
        Ok(updates.len())
    }

    pub fn clear_raw_jpeg_pairs_in_folder(folder_id: i64) -> Result<usize, String> {
        let changed = open_conn()?.execute(
            "UPDATE afiles
             SET media_subtype = NULL, live_photo_video_id = NULL
             WHERE folder_id = ?1 AND media_subtype = 'raw_jpeg_pair'",
            params![folder_id],
        ).map_err(|error| error.to_string())?;
        if changed > 0 {
            bump_catalog_revision();
        }
        Ok(changed)
    }

    pub fn clear_raw_jpeg_pairs_in_album(album_id: i64) -> Result<usize, String> {
        let changed = open_conn()?.execute(
            "UPDATE afiles
             SET media_subtype = NULL, live_photo_video_id = NULL
             WHERE media_subtype = 'raw_jpeg_pair'
               AND folder_id IN (SELECT id FROM afolders WHERE album_id = ?1)",
            params![album_id],
        ).map_err(|error| error.to_string())?;
        if changed > 0 {
            bump_catalog_revision();
        }
        Ok(changed)
    }

    pub fn retain_excluded_image(album_id: i64, path: &str, width: u32, height: u32) -> Result<usize, String> {
        let path = Path::new(path);
        let parent = path.parent().ok_or("Image has no parent folder")?.to_string_lossy();
        let name = path.file_name().ok_or("Image has no filename")?.to_string_lossy();
        let changed = open_conn()?.execute("UPDATE afiles SET width=?1, height=?2
            WHERE name=?3 AND folder_id IN (SELECT id FROM afolders WHERE album_id=?4 AND path=?5)
            AND (width IS NOT ?1 OR height IS NOT ?2)",
            params![width, height, name.as_ref(), album_id, parent.as_ref()]).map_err(|e| e.to_string())?;
        if changed > 0 {
            bump_catalog_revision();
        }
        Ok(changed)
    }

    pub(crate) fn retain_skipped_scan_file(
        album_id: i64,
        path: &Path,
        scan_time: i64,
    ) -> Result<(), String> {
        let parent = path.parent().ok_or("File has no parent folder")?.to_string_lossy();
        let name = path.file_name().ok_or("File has no filename")?.to_string_lossy();
        open_conn()?.execute(
            "UPDATE afiles SET last_scan_time = ?1 WHERE name = ?2
             AND folder_id IN (SELECT id FROM afolders WHERE album_id = ?3 AND path = ?4)",
            params![scan_time, name.as_ref(), album_id, parent.as_ref()],
        ).map_err(|error| error.to_string())?;
        Ok(())
    }

    /// delete unseen files in an album (database only)
    pub fn delete_unseen_in_album(album_id: i64, current_scan_time: i64) -> Result<usize, String> {
        let mut conn = open_conn()?;
        let library_id = Self::current_library_id_for_cleanup();
        let predicate = Self::album_scan_predicate("a");
        let items_query = format!(
            "SELECT t.thumb_key, t.thumb_size FROM athumbs t
             JOIN afiles a ON a.id = t.file_id
             WHERE a.last_scan_time < ?1
             AND a.folder_id IN (SELECT id FROM afolders WHERE album_id = ?2)
             AND t.thumb_key IS NOT NULL AND t.thumb_size IS NOT NULL
             AND {predicate}"
        );
        let thumb_items: Vec<(String, u32)> = {
            let mut stmt = conn.prepare(&items_query).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![current_scan_time, album_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(|e| e.to_string())?;
            rows.map(|row| {
                row.map(|(key, size)| (key, thumb_tier(size)))
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?
        };
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let query = format!("DELETE FROM afiles AS a
            WHERE last_scan_time < ?1
            AND folder_id IN (SELECT id FROM afolders WHERE album_id = ?2)
            AND {predicate}");
        let result = tx
            .execute(&query, params![current_scan_time, album_id])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        crate::t_thumb_store::remove_many(&library_id, &thumb_items);
        if result > 0 {
            bump_catalog_revision();
        }
        Ok(result)
    }

    /// Get a file's has_tags status
    pub fn get_has_tags(file_id: i64) -> Result<bool, String> {
        let conn = open_conn()?;
        let result = conn
            .query_row(
                "SELECT has_tags FROM afiles WHERE id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// get all taken dates from db
    pub fn get_taken_dates(sort: i64) -> Result<Vec<(String, i64)>, String> {
        let conn = open_conn()?;

        // sort encodes both the date column and direction:
        //   sort / 2  →  0=taken_date, 1=created_at, 2=modified_at
        //   sort % 2  →  0=ASC, 1=DESC
        let sort_type = sort / 2;
        let order_clause = if sort % 2 == 0 { "ASC" } else { "DESC" };

        let date_col = match sort_type {
            0 => "a.taken_date",
            1 => "a.created_at",
            2 => "a.modified_at",
            _ => "a.taken_date",
        };

        let date_expr = format!(
            "strftime('%Y-%m-%d', {date_col}, 'unixepoch', 'localtime')"
        );
        let query = format!(
            "SELECT {} AS group_date, COUNT(1)
            FROM afiles a
            JOIN afolders b ON a.folder_id = b.id
            WHERE {} IS NOT NULL AND {} >= 86400 AND {}{} AND {}
            GROUP BY {}
            ORDER BY group_date {}",
            date_expr,
            date_col,
            date_col,
            Self::live_photo_companion_exclusion_condition(),
            Self::album_filter_sql("a"),
            Self::search_exclusion_condition("b"),
            date_expr,
            order_clause
        );

        let mut stmt = conn
            .prepare(&query)
            .map_err(|e| format!("Failed to prepare query: {e}"))?;

        // Use collect() to simplify result collection
        let results: Vec<(String, i64)> = stmt
            .query_map(params![], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| format!("Query execution failed: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed to process rows: {e}"))?;

        Ok(results)
    }

    // helper to build search query conditions and params
    // Returns (joins_clause, where_clause, params)
    /// True when this catalog has the FTS5 search index (migration 29).
    ///
    /// The answer is cached per database file: the table is created once by the
    /// migration and never dropped, yet a search used to lease a pooled
    /// connection and query `sqlite_master` on every keystroke. The cache is
    /// cleared by `clear_conn_pool` (library switch/removal) and after the
    /// search-index migration runs.
    pub(crate) fn search_index_available() -> bool {
        let path = current_db_key();
        if let Ok(cache) = SEARCH_INDEX_CACHE.lock() {
            if let (Some(key), Some((cached_key, available))) = (path.as_ref(), cache.as_ref()) {
                if key == cached_key {
                    return *available;
                }
            }
        }
        let available = open_conn()
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'afiles_fts'",
                    [],
                    |_| Ok(()),
                )
                .ok()
            })
            .is_some();
        if let (Some(key), Ok(mut cache)) = (path, SEARCH_INDEX_CACHE.lock()) {
            *cache = Some((key, available));
        }
        available
    }


    // get query count and sum

    // get query files
    pub(crate) fn cancel_requested(
        cancel: &Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> bool {
        cancel
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn get_query_files(
        params: &QueryParams,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Self>, String> {
        Ok(Self::get_query_files_cancellable(params, offset, limit, None)?.unwrap_or_default())
    }

    /// Cancellable form of [`Self::get_query_files`]: `Ok(None)` means the
    /// request was cancelled (before the query or between rows) and no
    /// partial result is exposed.
    pub fn get_query_files_cancellable(
        params: &QueryParams,
        offset: i64,
        limit: i64,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Option<Vec<Self>>, String> {
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);

        let mut query = Self::build_base_query();
        query.push_str(&joins);
        query.push_str(&where_clause);

        // fix issues that some files have multiple identical person_ids
        if params.person_id > 0 {
            query.push_str(" GROUP BY a.id");
        }

        // sort
        query.push_str(&format!(" ORDER BY {}", Self::build_order_clause(params)));

        // A non-positive limit returns the complete result set. Virtualized views
        // use positive limits; unified search needs all text matches.
        query.push_str(" LIMIT ? OFFSET ?");
        let resolved_limit = if limit > 0 { limit } else { -1 };

        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&resolved_limit);
        final_params.push(&offset);

        let pooled = open_conn()?;
        let conn = pooled.foreground();
        let deferred = Self::defer_page_join(&query);
        let sql = deferred.as_deref().unwrap_or(&query);
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(&final_params[..], Self::from_row)
            .map_err(|e| e.to_string())?;
        let mut files = Vec::new();
        for file in rows {
            if Self::cancel_requested(&cancel) {
                return Ok(None);
            }
            files.push(file.map_err(|e| e.to_string())?);
        }
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        Ok(Some(files))
    }

    pub(crate) fn append_browser_filters(filters: &BrowserFilters, conditions: &mut Vec<String>) {
        for (value, column, max) in [(filters.favorite, "is_favorite", 1), (filters.culling, "culling_flag", 2)] {
            if let Some(value) = value.filter(|value| (0..=max).contains(value)) {
                conditions.push(format!("COALESCE(a.{column}, 0) = {value}"));
            }
        }
        if let Some(rating) = filters.rating.filter(|value| (0..=5).contains(value)) {
            let op = if rating == 0 { "=" } else { match filters.rating_op.as_str() { "eq" => "=", "lte" => "<=", _ => ">=" } };
            conditions.push(format!("COALESCE(a.rating, 0) {op} {rating}"));
        }
        if filters.rating == Some(-2) {
            conditions.push("COALESCE(a.rating, 0) > 0".into());
        }
        match filters.tags {
            Some(0) => conditions.push("NOT EXISTS (SELECT 1 FROM afile_tags ft WHERE ft.file_id=a.id)".into()),
            Some(1) => conditions.push("EXISTS (SELECT 1 FROM afile_tags ft WHERE ft.file_id=a.id)".into()),
            _ => {}
        }
    }

    pub(crate) fn group_key_and_sort_expr(group_by: i64, calendar_sort: i64) -> Option<(String, String)> {
        let date_col = match calendar_sort / 2 {
            1 => "a.created_at",
            2 => "a.modified_at",
            _ => "a.taken_date",
        };
        match group_by {
            GROUP_BY_FOLDER_PATH => {
                Some((
                    "COALESCE(b.path, 'unknown-folder')".to_string(),
                    "COALESCE(b.modified_at, b.created_at, 0)".to_string(),
                ))
            }
            GROUP_BY_DATE_DAY => {
                let day_bucket = format!("strftime('%s', date({date_col}, 'unixepoch', 'localtime'), 'utc')");
                Some((
                    format!("CASE WHEN {date_col} IS NULL THEN 'unknown-date' ELSE CAST({day_bucket} AS TEXT) END"),
                    "0".to_string(),
                ))
            }
            GROUP_BY_DATE_MONTH => {
                let month_bucket = format!("strftime('%s', date({date_col}, 'unixepoch', 'localtime', 'start of month'), 'utc')");
                Some((
                    format!("CASE WHEN {date_col} IS NULL THEN 'unknown-month' ELSE CAST({month_bucket} AS TEXT) END"),
                    "0".to_string(),
                ))
            }
            GROUP_BY_DATE_YEAR => {
                let year_bucket = format!("strftime('%s', date({date_col}, 'unixepoch', 'localtime', 'start of year'), 'utc')");
                Some((
                    format!("CASE WHEN {date_col} IS NULL THEN 'unknown-year' ELSE CAST({year_bucket} AS TEXT) END"),
                    "0".to_string(),
                ))
            }
            GROUP_BY_RATING => Some((
                "CAST(COALESCE(a.rating, 0) AS TEXT)".to_string(),
                "0".to_string(),
            )),
            GROUP_BY_LOCATION => Some((
                "CASE WHEN COALESCE(a.geo_name, a.geo_admin1, a.geo_cc, '') = '' THEN 'unknown-location' ELSE COALESCE(a.geo_name, a.geo_admin1, a.geo_cc) END".to_string(),
                "COALESCE(a.geo_cc, '')".to_string(),
            )),
            GROUP_BY_CAMERA => Some((
                "CASE WHEN TRIM(COALESCE(a.e_make, '') || ' ' || COALESCE(a.e_model, '')) = '' THEN 'unknown-camera' ELSE TRIM(COALESCE(a.e_make, '') || ' ' || COALESCE(a.e_model, '')) END".to_string(),
                "COALESCE(a.e_model, '')".to_string(),
            )),
            GROUP_BY_LENS => Some((
                "CASE WHEN COALESCE(a.e_lens_model, '') = '' THEN 'unknown-lens' ELSE a.e_lens_model END".to_string(),
                "COALESCE(a.e_lens_model, '')".to_string(),
            )),
            GROUP_BY_FILE_TYPE => Some((
                "CASE a.file_type WHEN 1 THEN 'image' WHEN 3 THEN 'raw' WHEN 2 THEN 'video' ELSE 'other' END".to_string(),
                "0".to_string(),
            )),
            GROUP_BY_CULLING => Some((
                "CAST(COALESCE(a.culling_flag, 0) AS TEXT)".to_string(),
                "0".to_string(),
            )),
            _ => None,
        }
    }

    fn group_order_clause_values(
        group_by: i64,
        folder_sort: i64,
        calendar_sort: i64,
        category_sort: i64,
    ) -> String {
        match group_by {
            GROUP_BY_DATE_DAY | GROUP_BY_DATE_MONTH | GROUP_BY_DATE_YEAR => {
                let dir = if calendar_sort % 2 == 1 {
                    "DESC"
                } else {
                    "ASC"
                };
                format!(
                    "CAST(group_id AS INTEGER) {dir}, label COLLATE NOCASE ASC"
                )
            }
            GROUP_BY_FOLDER_PATH => match folder_sort {
                1 => "label COLLATE NOCASE DESC".to_string(),
                2 => "MAX(group_sort) ASC, label COLLATE NOCASE ASC".to_string(),
                3 => "MAX(group_sort) DESC, label COLLATE NOCASE ASC".to_string(),
                _ => "label COLLATE NOCASE ASC".to_string(),
            },
            GROUP_BY_RATING => "CAST(group_id AS INTEGER) DESC".to_string(),
            GROUP_BY_FILE_TYPE => "CASE group_id WHEN 'image' THEN 0 WHEN 'raw' THEN 1 WHEN 'video' THEN 2 ELSE 3 END".to_string(),
            GROUP_BY_CULLING => "CASE group_id WHEN '1' THEN 0 WHEN '2' THEN 1 ELSE 2 END".to_string(),
            GROUP_BY_LOCATION | GROUP_BY_CAMERA | GROUP_BY_LENS => match category_sort {
                1 => "CASE WHEN group_id LIKE 'unknown-%' THEN 1 ELSE 0 END, MAX(group_sort) COLLATE NOCASE DESC, label COLLATE NOCASE DESC".to_string(),
                2 => "CASE WHEN group_id LIKE 'unknown-%' THEN 1 ELSE 0 END, COUNT(*) ASC, label COLLATE NOCASE ASC".to_string(),
                3 => "CASE WHEN group_id LIKE 'unknown-%' THEN 1 ELSE 0 END, COUNT(*) DESC, label COLLATE NOCASE ASC".to_string(),
                _ => "CASE WHEN group_id LIKE 'unknown-%' THEN 1 ELSE 0 END, MAX(group_sort) COLLATE NOCASE ASC, label COLLATE NOCASE ASC".to_string(),
            },
            _ => "group_id ASC, label COLLATE NOCASE ASC".to_string(),
        }
    }

    pub(super) fn synchronized_group_order(group_by: i64, folder_sort: i64, calendar_sort: i64, category_sort: i64, sort_order: i64) -> String {
        let order = i64::from(sort_order != 0);
        let dir = if order == 0 { "ASC" } else { "DESC" };
        match group_by {
            GROUP_BY_RATING => format!("CAST(group_id AS INTEGER) {dir}"),
            GROUP_BY_FILE_TYPE => format!("CASE group_id WHEN 'image' THEN 0 WHEN 'raw' THEN 1 WHEN 'video' THEN 2 ELSE 3 END {dir}"),
            GROUP_BY_CULLING => format!("CASE group_id WHEN '1' THEN 0 WHEN '2' THEN 1 ELSE 2 END {dir}"),
            _ => Self::group_order_clause_values(group_by,
                folder_sort / 2 * 2 + order, calendar_sort / 2 * 2 + order, category_sort / 2 * 2 + order),
        }
    }

    pub(crate) fn group_order_clause(params: &QueryParams) -> String {
        Self::synchronized_group_order(
            params.group_by,
            params.folder_sort,
            params.calendar_sort,
            params.category_sort,
            params.sort_order,
        )
    }

    pub(crate) fn smart_group_order_clause(params: &SmartQueryParams) -> String {
        Self::synchronized_group_order(
            params.group_by,
            params.folder_sort,
            params.calendar_sort,
            params.category_sort,
            params.sort_order,
        )
    }


    fn build_grouped_query_result<F>(
        groups: Vec<QueryGroup>,
        offset: i64,
        limit: i64,
        mut get_files_in_group: F,
    ) -> Result<GroupedQueryResult, String>
    where
        F: FnMut(&QueryGroup, i64, i64) -> Result<Vec<Self>, String>,
    {
        let total_item_count = groups.iter().map(|group| group.count).sum::<i64>();
        let total_size = groups.iter().map(|group| group.size).sum::<i64>();
        let total_row_count = total_item_count + i64::try_from(groups.len()).unwrap_or(i64::MAX);
        let mut grouped_query_groups = Vec::with_capacity(groups.len());
        let mut group_row_cursor = 0_i64;
        for group in &groups {
            grouped_query_groups.push(GroupedQueryGroup {
                group_id: group.id.clone(),
                label: group.label.clone(),
                count: group.count,
                size: group.size,
                row_index: group_row_cursor,
            });
            group_row_cursor += group.count + 1;
        }

        let start = offset.max(0);
        let end = if limit <= 0 {
            start
        } else {
            (start + limit).min(total_row_count)
        };
        let mut rows = Vec::new();
        let mut row_cursor = 0_i64;
        let mut file_index_cursor = 0_i64;

        for group in groups {
            let header_row = row_cursor;
            let file_rows_start = header_row + 1;
            let file_rows_end = file_rows_start + group.count;

            if header_row >= start && header_row < end {
                rows.push(GroupedQueryRow::Group {
                    row_id: format!("group-row-{}", group.id),
                    group_id: group.id.clone(),
                    label: group.label.clone(),
                    count: group.count,
                    size: group.size,
                });
            }

            let file_overlap_start = start.max(file_rows_start);
            let file_overlap_end = end.min(file_rows_end);
            if file_overlap_start < file_overlap_end {
                let group_file_offset = file_overlap_start - file_rows_start;
                let group_file_limit = file_overlap_end - file_overlap_start;
                let files = get_files_in_group(&group, group_file_offset, group_file_limit)?;
                for (index, file) in files.into_iter().enumerate() {
                    let file_index = file_index_cursor + group_file_offset + i64::try_from(index).unwrap_or(i64::MAX);
                    let file_id = file.id.unwrap_or(file_index);
                    rows.push(GroupedQueryRow::Item {
                        row_id: format!("item-row-{file_id}"),
                        group_id: group.id.clone(),
                        file_index,
                        file: Box::new(file),
                    });
                }
            }

            row_cursor = file_rows_end;
            file_index_cursor += group.count;
            if row_cursor >= end {
                break;
            }
        }

        Ok(GroupedQueryResult {
            rows,
            groups: grouped_query_groups,
            total_item_count,
            total_row_count,
            total_size,
        })
    }

    /// Grouped query with optional cooperative cancellation. Returns `Ok(None)`
    /// when the cancellation flag interrupted SQLite.
    pub(crate) fn get_grouped_query_rows_cancellable(
        params: &QueryParams,
        offset: i64,
        limit: i64,
        cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Option<GroupedQueryResult>, String> {
        if cancel
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Ok(None);
        }
        let mut conn = open_conn()?;
        if let Some(flag) = cancel.clone() {
            conn.progress_handler(
                1000,
                Some(move || flag.load(std::sync::atomic::Ordering::Relaxed)),
            )
            .map_err(|e| e.to_string())?;
        }
        let result = (|| -> Result<Option<GroupedQueryResult>, String> {
            let groups =
                crate::t_sqlite::group_queries::cached_query_groups_on(&conn, params)?;
            let result = Self::build_grouped_query_result(
                groups,
                offset,
                limit,
                |group, group_file_offset, group_file_limit| {
                    crate::t_sqlite::group_queries::grouped_files_slice_on(
                        &conn,
                        params,
                        &group.id,
                        group_file_offset,
                        group_file_limit,
                    )
                },
            )?;
            Ok(Some(result))
        })();
        if cancel.is_some() {
            let _ = conn.progress_handler(0, None::<fn() -> bool>);
        }
        match result {
            Ok(value) => Ok(value),
            Err(error)
                if cancel
                    .as_ref()
                    .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
                    || error.to_lowercase().contains("interrupted") =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn build_order_clause_values(sort_type: i64, sort_order: i64, random_seed: i64) -> String {
        let dir = if sort_order == 1 { "DESC" } else { "ASC" };
        match sort_type {
            0 => format!("a.taken_date {dir}, a.id {dir}"),
            1 => format!("a.created_at {dir}, a.id {dir}"),
            2 => format!("a.modified_at {dir}, a.id {dir}"),
            3 => format!("a.name_pinyin {dir}, a.id {dir}"),
            4 => format!("{} {}, a.id {}", Self::ITEM_SIZE_SQL, dir, dir),
            5 => format!("a.width {dir}, a.height {dir}, a.id {dir}"),
            6 => format!("a.duration {dir}, a.id {dir}"),
            // A seed makes random order stable for every request in one virtualized
            // result set, while a new query can supply a different order.
            7 => {
                // SQLite has no XOR operator. `(x | y) - (x & y)` is XOR for
                // non-negative values, so the seed changes the full ordering
                // instead of merely rotating it.
                let id_hash = "((a.id * 1103515245 + 12345) & 2147483647)";
                let seed = random_seed.rem_euclid(2_147_483_647);
                format!("((({id_hash} | {seed}) - ({id_hash} & {seed}))), a.id")
            }
            8 => format!("a.id {dir}"), // added order
            9 => "a.id ASC".to_string(), // internal: stable append order during scanning
            _ => format!("a.taken_date {dir}, a.id {dir}"),
        }
    }

    pub(crate) fn build_order_clause(params: &QueryParams) -> String {
        Self::build_order_clause_values(params.sort_type, params.sort_order, params.random_seed)
    }

    fn smart_rule_string(value: &JsonValue) -> Option<String> {
        value
            .as_str()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    fn smart_rule_i64(value: &JsonValue) -> Option<i64> {
        if let Some(value) = value.as_i64() {
            return Some(value);
        }
        value.as_str().and_then(|v| v.trim().parse::<i64>().ok())
    }

    fn smart_rule_bool(value: &JsonValue) -> Option<bool> {
        if let Some(value) = value.as_bool() {
            return Some(value);
        }
        match value.as_str()?.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        }
    }

    fn smart_rule_array(value: &JsonValue) -> Vec<JsonValue> {
        value
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![value.clone()])
    }

    fn smart_rule_string_array(value: &JsonValue) -> Vec<String> {
        Self::smart_rule_array(value)
            .iter()
            .filter_map(Self::smart_rule_string)
            .collect()
    }

    fn build_smart_extension_condition(
        value: &JsonValue,
        sql_params: &mut Vec<Box<dyn ToSql>>,
    ) -> Result<String, String> {
        let values = Self::smart_rule_string_array(value);
        if values.is_empty() {
            return Err("Extension value required".to_string());
        }
        let mut parts = Vec::new();
        for ext in values {
            let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
            if ext.is_empty() {
                continue;
            }
            parts.push("LOWER(a.name) LIKE ?".to_string());
            sql_params.push(Box::new(format!("%.{ext}")));
        }
        if parts.is_empty() {
            return Err("Extension value required".to_string());
        }
        Ok(format!("({})", parts.join(" OR ")))
    }

    pub(super) fn build_smart_name_condition(
        column: &str,
        operator: &str,
        value: &JsonValue,
        sql_params: &mut Vec<Box<dyn ToSql>>,
    ) -> Result<String, String> {
        // An empty string is a complete rule: contains matches everything,
        // not_contains matches nothing. Only null or non-string values are errors.
        if value.as_str().map(str::trim).is_some_and(str::is_empty) {
            return Ok(match operator {
                "contains" | "has" => "1 = 1".to_string(),
                "not_contains" | "not_has" => "1 = 0".to_string(),
                _ => return Err(format!("Unsupported name operator: {operator}")),
            });
        }
        let name =
            Self::smart_rule_string(value).ok_or_else(|| "Name value required".to_string())?;
        let name = name.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        match operator {
            "contains" | "has" => {
                sql_params.push(Box::new(format!("%{name}%")));
                Ok(format!("{column} LIKE ? ESCAPE '\\' COLLATE NOCASE"))
            }
            "not_contains" | "not_has" => {
                sql_params.push(Box::new(format!("%{name}%")));
                Ok(format!("{column} NOT LIKE ? ESCAPE '\\' COLLATE NOCASE"))
            }
            _ => Err(format!("Unsupported name operator: {operator}")),
        }
    }

    fn smart_rule_date_column(field: &str) -> Result<&'static str, String> {
        match field {
            "date_taken" => Ok("a.taken_date"),
            "date_created" => Ok("a.created_at"),
            "date_modified" => Ok("a.modified_at"),
            _ => Err(format!("Unsupported date field: {field}")),
        }
    }

    fn smart_rule_date_value(value: &JsonValue, key: &str) -> Option<i64> {
        value.get(key).and_then(Self::smart_rule_i64)
            .filter(|timestamp| chrono::Local.timestamp_opt(*timestamp, 0).single().is_some())
    }

    pub(super) fn smart_rule_day_range(timestamp: i64) -> Result<(i64, i64), String> {
        let date = chrono::Local.timestamp_opt(timestamp, 0).single()
            .ok_or_else(|| "Invalid date value".to_string())?.date_naive();
        let next = date.succ_opt().ok_or_else(|| "Date out of range".to_string())?;
        let midnight = |date: chrono::NaiveDate| {
            chrono::Local.from_local_datetime(&date.and_hms_opt(0, 0, 0).unwrap())
                .earliest().map(|dt| dt.timestamp()).ok_or_else(|| "Invalid local date".to_string())
        };
        Ok((midnight(date)?, midnight(next)?))
    }

    fn smart_rule_relative_date_cutoff(value: &JsonValue) -> Result<i64, String> {
        let amount = value
            .get("amount")
            .and_then(Self::smart_rule_i64)
            .filter(|v| *v > 0)
            .ok_or_else(|| "Relative date amount required".to_string())?;
        let unit = value
            .get("unit")
            .and_then(JsonValue::as_str)
            .unwrap_or("day");
        let days_per_unit = match unit {
            "day" | "days" => 1,
            "month" | "months" => 30,
            "year" | "years" => 365,
            _ => return Err(format!("Unsupported relative date unit: {unit}")),
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs();
        let now = i64::try_from(now).unwrap_or(i64::MAX);
        amount.checked_mul(days_per_unit).and_then(|days| days.checked_mul(86_400))
            .and_then(|seconds| now.checked_sub(seconds))
            .ok_or_else(|| "Relative date amount too large".to_string())
    }

    fn smart_rule_date_period_range(value: &JsonValue) -> Result<(i64, i64), String> {
        let period = value
            .as_str()
            .ok_or_else(|| "Date period value required".to_string())?;
        let today = chrono::Local::now().date_naive();
        let start_date = match period {
            "this_week" => {
                today - chrono::Duration::days(today.weekday().num_days_from_monday() as i64)
            }
            "this_month" => chrono::NaiveDate::from_ymd_opt(today.year(), today.month(), 1)
                .ok_or_else(|| "Invalid month date".to_string())?,
            "this_year" => chrono::NaiveDate::from_ymd_opt(today.year(), 1, 1)
                .ok_or_else(|| "Invalid year date".to_string())?,
            _ => return Err(format!("Unsupported date period: {period}")),
        };
        let end_date = today + chrono::Duration::days(1);
        let start = chrono::Local
            .from_local_datetime(
                &start_date
                    .and_hms_opt(0, 0, 0)
                    .ok_or_else(|| "Invalid date period start".to_string())?,
            )
            .earliest()
            .ok_or_else(|| "Invalid local date period start".to_string())?
            .timestamp();
        let end = chrono::Local
            .from_local_datetime(
                &end_date
                    .and_hms_opt(0, 0, 0)
                    .ok_or_else(|| "Invalid date period end".to_string())?,
            )
            .earliest()
            .ok_or_else(|| "Invalid local date period end".to_string())?
            .timestamp();
        Ok((start, end))
    }

    fn build_smart_orientation_condition(value: &JsonValue) -> Result<String, String> {
        let orientation = Self::smart_rule_string(value)
            .ok_or_else(|| "Orientation value required".to_string())?;
        match orientation.as_str() {
            "landscape" => Ok("(a.width > 0 AND a.height > 0 AND a.width > a.height)".to_string()),
            "portrait" => Ok("(a.width > 0 AND a.height > 0 AND a.height > a.width)".to_string()),
            "square" => Ok("(a.width > 0 AND a.height > 0 AND a.width = a.height)".to_string()),
            _ => Err(format!("Unsupported orientation value: {orientation}")),
        }
    }

    fn push_numeric_rule(
        conditions: &mut Vec<String>,
        sql_params: &mut Vec<Box<dyn ToSql>>,
        column: &str,
        operator: &str,
        value: &JsonValue,
    ) -> Result<(), String> {
        match operator {
            "eq" | "is" => {
                let Some(v) = Self::smart_rule_i64(value) else {
                    return Err("Numeric value required".to_string());
                };
                conditions.push(format!("{column} = ?"));
                sql_params.push(Box::new(v));
            }
            "neq" | "is_not" => {
                let Some(v) = Self::smart_rule_i64(value) else {
                    return Err("Numeric value required".to_string());
                };
                conditions.push(format!("{column} != ?"));
                sql_params.push(Box::new(v));
            }
            "gt" => {
                let Some(v) = Self::smart_rule_i64(value) else {
                    return Err("Numeric value required".to_string());
                };
                conditions.push(format!("{column} > ?"));
                sql_params.push(Box::new(v));
            }
            "gte" => {
                let Some(v) = Self::smart_rule_i64(value) else {
                    return Err("Numeric value required".to_string());
                };
                conditions.push(format!("{column} >= ?"));
                sql_params.push(Box::new(v));
            }
            "lt" => {
                let Some(v) = Self::smart_rule_i64(value) else {
                    return Err("Numeric value required".to_string());
                };
                conditions.push(format!("{column} < ?"));
                sql_params.push(Box::new(v));
            }
            "lte" => {
                let Some(v) = Self::smart_rule_i64(value) else {
                    return Err("Numeric value required".to_string());
                };
                conditions.push(format!("{column} <= ?"));
                sql_params.push(Box::new(v));
            }
            "between" => {
                let start = value
                    .get("min")
                    .or_else(|| value.get("start"))
                    .and_then(Self::smart_rule_i64)
                    .ok_or_else(|| "Range start value required".to_string())?;
                let end = value
                    .get("max")
                    .or_else(|| value.get("end"))
                    .and_then(Self::smart_rule_i64)
                    .ok_or_else(|| "Range end value required".to_string())?;
                conditions.push(format!("{column} BETWEEN ? AND ?"));
                sql_params.push(Box::new(start));
                sql_params.push(Box::new(end));
            }
            "empty" => conditions.push(format!("({column} IS NULL OR {column} = 0)")),
            "not_empty" => conditions.push(format!("({column} IS NOT NULL AND {column} > 0)")),
            _ => return Err(format!("Unsupported numeric operator: {operator}")),
        }
        Ok(())
    }

    pub(super) fn build_smart_rule_condition(
        rule: &SmartRule,
        _joins: &mut Vec<String>,
        _needs_group: &mut bool,
        sql_params: &mut Vec<Box<dyn ToSql>>,
    ) -> Result<String, String> {
        let field = rule.field.as_str();
        let operator = rule.operator.as_str();
        let value = &rule.value;

        if matches!(field, "rating" | "culling" | "width" | "height" | "duration" | "size")
            && !matches!(operator, "empty" | "not_empty") {
            let number = |value: &JsonValue| -> Result<i64, String> {
                Self::smart_rule_i64(value)
                    .filter(|v| *v >= 0 && (field != "rating" || *v <= 5) && (field != "culling" || *v <= 2))
                    .ok_or_else(|| format!("Invalid {field} value"))
            };
            if operator == "between" {
                let start = number(value.get("min").or_else(|| value.get("start")).unwrap_or(&JsonValue::Null))?;
                let end = number(value.get("max").or_else(|| value.get("end")).unwrap_or(&JsonValue::Null))?;
                if start > end { return Err("Range start must not exceed end".to_string()); }
            } else {
                number(value)?;
            }
        }

        match field {
            "folder_name" => Self::build_smart_name_condition("b.name", operator, value, sql_params),
            "name" => Self::build_smart_name_condition("a.name", operator, value, sql_params),
            "file_type" => {
                let mask = Self::smart_rule_i64(value)
                    .ok_or_else(|| "File type value required".to_string())?;
                let condition =
                    Self::build_file_type_condition(mask).unwrap_or_else(|| "1 = 1".to_string());
                Ok(if matches!(operator, "is_not" | "neq" | "not_in") {
                    format!("NOT {condition}")
                } else {
                    condition
                })
            }
            "media_subtype" => {
                let subtype = Self::smart_rule_string(value)
                    .ok_or_else(|| "Media subtype value required".to_string())?;
                // "motion_photo" is the unified "dynamic photo" bucket that
                // covers both Apple Live Photos and Android Motion Photos;
                // "live_photo" maps to the same condition for backward
                // compatibility with previously saved rules.
                let (positive, negative) = match subtype.as_str() {
                    "live_photo" | "motion_photo" => (
                        "a.media_subtype IN ('live_photo', 'motion_photo')",
                        "(a.media_subtype IS NULL OR a.media_subtype NOT IN ('live_photo', 'motion_photo'))",
                    ),
                    "raw_jpeg_pair" => (
                        "a.media_subtype = 'raw_jpeg_pair'",
                        "(a.media_subtype IS NULL OR a.media_subtype != 'raw_jpeg_pair')",
                    ),
                    other => return Err(format!("Unsupported media subtype: {other}")),
                };
                if matches!(operator, "is_not" | "neq" | "not_in") {
                    Ok(negative.to_string())
                } else if matches!(operator, "is" | "eq" | "in") {
                    Ok(positive.to_string())
                } else {
                    Err(format!("Unsupported media subtype operator: {operator}"))
                }
            }
            "extension" => {
                let condition = Self::build_smart_extension_condition(value, sql_params)?;
                Ok(if matches!(operator, "is_not" | "not_in" | "neq") {
                    format!("NOT {condition}")
                } else {
                    condition
                })
            }
            "favorite" => {
                let desired = Self::smart_rule_bool(value).unwrap_or(true);
                let is_positive = matches!(operator, "is" | "eq");
                let value = if is_positive { desired } else { !desired };
                Ok(if value {
                    "a.is_favorite = 1".to_string()
                } else {
                    "(a.is_favorite = 0 OR a.is_favorite IS NULL)".to_string()
                })
            }
            "rating" => {
                let mut conditions = Vec::new();
                Self::push_numeric_rule(&mut conditions, sql_params, "COALESCE(a.rating, 0)", operator, value)?;
                Ok(conditions.pop().unwrap_or_else(|| "1 = 1".to_string()))
            }
            "culling" => {
                let mut conditions = Vec::new();
                Self::push_numeric_rule(
                    &mut conditions,
                    sql_params,
                    "COALESCE(a.culling_flag, 0)",
                    operator,
                    value,
                )?;
                Ok(conditions.pop().unwrap_or_else(|| "1 = 1".to_string()))
            }
            "date_taken" | "date_created" | "date_modified" => {
                let date_col = Self::smart_rule_date_column(field)?;
                match operator {
                    "is" | "eq" => {
                        let (start, end) = Self::smart_rule_date_period_range(value)?;
                        sql_params.push(Box::new(start));
                        sql_params.push(Box::new(end));
                        Ok(format!("{date_col} >= ? AND {date_col} < ?"))
                    }
                    "before" | "lt" => {
                        let v = Self::smart_rule_date_value(value, "value")
                            .ok_or_else(|| "Date value required".to_string())?;
                        sql_params.push(Box::new(v));
                        Ok(format!("{date_col} < ?"))
                    }
                    "on" => {
                        let v = Self::smart_rule_date_value(value, "value")
                            .ok_or_else(|| "Date value required".to_string())?;
                        let (start, end) = Self::smart_rule_day_range(v)?;
                        sql_params.push(Box::new(start));
                        sql_params.push(Box::new(end));
                        Ok(format!("({date_col} >= ? AND {date_col} < ?)"))
                    }
                    "after" | "gt" => {
                        let v = Self::smart_rule_date_value(value, "value")
                            .ok_or_else(|| "Date value required".to_string())?;
                        let (_, end) = Self::smart_rule_day_range(v)?;
                        sql_params.push(Box::new(end));
                        Ok(format!("{date_col} >= ?"))
                    }
                    "between" => {
                        let start = Self::smart_rule_date_value(value, "start")
                            .ok_or_else(|| "Date start value required".to_string())?;
                        let end = Self::smart_rule_date_value(value, "end")
                            .ok_or_else(|| "Date end value required".to_string())?;
                        if start >= end { return Err("Date range start must precede end".to_string()); }
                        sql_params.push(Box::new(start));
                        sql_params.push(Box::new(end));
                        Ok(format!("{date_col} >= ? AND {date_col} < ?"))
                    }
                    "in_last" => {
                        let cutoff = Self::smart_rule_relative_date_cutoff(value)?;
                        sql_params.push(Box::new(cutoff));
                        Ok(format!("{date_col} >= ?"))
                    }
                    "older_than" => {
                        let cutoff = Self::smart_rule_relative_date_cutoff(value)?;
                        sql_params.push(Box::new(cutoff));
                        Ok(format!("{date_col} < ?"))
                    }
                    _ => Err(format!("Unsupported date operator: {operator}")),
                }
            }
            "size" => {
                let mut conditions = Vec::new();
                Self::push_numeric_rule(&mut conditions, sql_params, Self::ITEM_SIZE_SQL, operator, value)?;
                Ok(conditions.pop().unwrap_or_else(|| "1 = 1".to_string()))
            }
            "width" => {
                let mut conditions = Vec::new();
                Self::push_numeric_rule(&mut conditions, sql_params, "a.width", operator, value)?;
                Ok(conditions.pop().unwrap_or_else(|| "1 = 1".to_string()))
            }
            "height" => {
                let mut conditions = Vec::new();
                Self::push_numeric_rule(&mut conditions, sql_params, "a.height", operator, value)?;
                Ok(conditions.pop().unwrap_or_else(|| "1 = 1".to_string()))
            }
            "duration" => {
                let mut conditions = Vec::new();
                Self::push_numeric_rule(
                    &mut conditions,
                    sql_params,
                    "a.duration",
                    operator,
                    value,
                )?;
                Ok(conditions.pop().unwrap_or_else(|| "1 = 1".to_string()))
            }
            "has_gps" => {
                let desired = Self::smart_rule_bool(value).unwrap_or(true);
                let is_positive = matches!(operator, "is" | "eq");
                let value = if is_positive { desired } else { !desired };
                Ok(if value {
                    "(a.gps_latitude IS NOT NULL AND a.gps_longitude IS NOT NULL)".to_string()
                } else {
                    "(a.gps_latitude IS NULL OR a.gps_longitude IS NULL)".to_string()
                })
            }
            "orientation" => {
                if operator != "is" && operator != "eq" {
                    return Err(format!("Unsupported orientation operator: {operator}"));
                }
                Self::build_smart_orientation_condition(value)
            }
            "tag" => {
                if operator == "empty" {
                    return Ok(
                        "NOT EXISTS (SELECT 1 FROM afile_tags at2 WHERE at2.file_id = a.id)"
                            .to_string(),
                    );
                }
                if operator == "not_empty" {
                    return Ok(
                        "EXISTS (SELECT 1 FROM afile_tags at2 WHERE at2.file_id = a.id)"
                            .to_string(),
                    );
                }
                let id =
                    Self::smart_rule_i64(value).ok_or_else(|| "Tag id required".to_string())?;
                if matches!(operator, "has" | "is" | "eq") {
                    sql_params.push(Box::new(id));
                    Ok("EXISTS (WITH RECURSIVE descendants(id) AS (SELECT id FROM atags WHERE id=? UNION ALL SELECT t.id FROM atags t JOIN descendants d ON t.parent_id=d.id) SELECT 1 FROM afile_tags ft JOIN descendants d ON d.id=ft.tag_id WHERE ft.file_id=a.id)".to_string())
                } else if matches!(operator, "not_has" | "is_not" | "neq") {
                    sql_params.push(Box::new(id));
                    Ok("NOT EXISTS (WITH RECURSIVE descendants(id) AS (SELECT id FROM atags WHERE id=? UNION ALL SELECT t.id FROM atags t JOIN descendants d ON t.parent_id=d.id) SELECT 1 FROM afile_tags ft JOIN descendants d ON d.id=ft.tag_id WHERE ft.file_id=a.id)".to_string())
                } else {
                    Err(format!("Unsupported tag operator: {operator}"))
                }
            }
            "person" => {
                if operator == "empty" {
                    return Ok("NOT EXISTS (SELECT 1 FROM faces f2 WHERE f2.file_id = a.id AND f2.person_id IS NOT NULL)".to_string());
                }
                if operator == "not_empty" {
                    return Ok("EXISTS (SELECT 1 FROM faces f2 WHERE f2.file_id = a.id AND f2.person_id IS NOT NULL)".to_string());
                }
                let id =
                    Self::smart_rule_i64(value).ok_or_else(|| "Person id required".to_string())?;
                if matches!(operator, "has" | "is" | "eq") {
                    sql_params.push(Box::new(id));
                    Ok("EXISTS (SELECT 1 FROM faces f2 WHERE f2.file_id = a.id AND f2.person_id = ?)".to_string())
                } else if matches!(operator, "not_has" | "is_not" | "neq") {
                    sql_params.push(Box::new(id));
                    Ok("NOT EXISTS (SELECT 1 FROM faces f2 WHERE f2.file_id = a.id AND f2.person_id = ?)".to_string())
                } else {
                    Err(format!("Unsupported person operator: {operator}"))
                }
            }
            "album" => {
                let id = Self::smart_rule_i64(value)
                    .ok_or_else(|| "Album id required".to_string())?;
                sql_params.push(Box::new(id));
                if matches!(operator, "is" | "eq") {
                    Ok("b.album_id = ?".to_string())
                } else if matches!(operator, "is_not" | "neq") {
                    Ok("b.album_id != ?".to_string())
                } else {
                    Err(format!("Unsupported album operator: {operator}"))
                }
            }
            "collection" => {
                if matches!(operator, "empty" | "not_empty") {
                    let condition = "EXISTS (SELECT 1 FROM acollections_files cf WHERE cf.file_id = a.id)";
                    return Ok(if operator == "empty" {
                        format!("NOT ({condition})")
                    } else {
                        condition.to_string()
                    });
                }
                let id = Self::smart_rule_i64(value)
                    .ok_or_else(|| "Collection id required".to_string())?;
                sql_params.push(Box::new(id));
                let condition = "EXISTS (SELECT 1 FROM acollections_files cf WHERE cf.file_id = a.id AND cf.collection_id = ?)";
                if matches!(operator, "is" | "eq") {
                    Ok(condition.to_string())
                } else if matches!(operator, "is_not" | "neq") {
                    Ok(format!("NOT ({condition})"))
                } else {
                    Err(format!("Unsupported collection operator: {operator}"))
                }
            }
            "camera" | "lens" | "location" => {
                if matches!(operator, "empty" | "not_empty") {
                    let columns: &[&str] = match field {
                        "camera" => &["a.e_make", "a.e_model"],
                        "lens" => &["a.e_lens_make", "a.e_lens_model"],
                        _ => &["a.geo_cc", "a.geo_admin1", "a.geo_name"],
                    };
                    let condition = columns.iter()
                        .map(|column| format!("TRIM(COALESCE({column}, '')) != ''"))
                        .collect::<Vec<_>>().join(" OR ");
                    return Ok(if operator == "empty" {
                        format!("NOT ({condition})")
                    } else {
                        format!("({condition})")
                    });
                }
                let id = Self::smart_rule_string(value)
                    .ok_or_else(|| format!("{field} id required"))?;
                let parts: Vec<&str> = id.split("||").collect();
                let mut conditions = Vec::new();
                match field {
                    "camera" => {
                        if let Some(make) = parts.first().filter(|v| !v.is_empty()) {
                            conditions.push("UPPER(a.e_make) = UPPER(?)".to_string());
                            sql_params.push(Box::new((*make).to_string()));
                        }
                        if let Some(model) = parts.get(1).filter(|v| !v.is_empty()) {
                            conditions.push("a.e_model = ?".to_string());
                            sql_params.push(Box::new((*model).to_string()));
                        }
                    }
                    "lens" => {
                        if let Some(make) = parts.first().filter(|v| !v.is_empty()) {
                            conditions.push("UPPER(a.e_lens_make) = UPPER(?)".to_string());
                            sql_params.push(Box::new((*make).to_string()));
                        }
                        if let Some(model) = parts.get(1).filter(|v| !v.is_empty()) {
                            conditions.push("a.e_lens_model = ?".to_string());
                            sql_params.push(Box::new((*model).to_string()));
                        }
                    }
                    "location" => {
                        if let Some(cc) = parts.first().filter(|v| !v.is_empty()) {
                            conditions.push("a.geo_cc = ?".to_string());
                            sql_params.push(Box::new((*cc).to_string()));
                        }
                        if let Some(admin1) = parts.get(1).filter(|v| !v.is_empty()) {
                            conditions.push("a.geo_admin1 = ?".to_string());
                            sql_params.push(Box::new((*admin1).to_string()));
                        }
                        if let Some(name) = parts.get(2).filter(|v| !v.is_empty()) {
                            conditions.push("a.geo_name = ?".to_string());
                            sql_params.push(Box::new((*name).to_string()));
                        }
                    }
                    _ => {}
                }
                if conditions.is_empty() {
                    return Err(format!("{field} id required"));
                }
                let condition = format!("({})", conditions.join(" AND "));
                Ok(if matches!(operator, "not_has" | "is_not" | "neq") {
                    format!("NOT COALESCE({condition}, 0)")
                } else {
                    condition
                })
            }
            _ => Err(format!("Unsupported smart rule field: {field}")),
        }
    }

    pub(crate) fn build_smart_query_parts(
        params: &SmartQueryParams,
    ) -> Result<SmartQueryParts, String> {
        if params.rules.is_empty() {
            return Err("Smart query requires at least one rule".to_string());
        }

        let mut joins = Vec::new();
        let mut conditions = Vec::new();
        let mut sql_params: Vec<Box<dyn ToSql>> = Vec::new();
        let mut needs_group = false;

        for rule in &params.rules {
            conditions.push(Self::build_smart_rule_condition(
                rule,
                &mut joins,
                &mut needs_group,
                &mut sql_params,
            )?);
        }

        if let Some(condition) = Self::build_browser_file_type_condition(params.file_type) {
            conditions.push(condition);
        }
        Self::append_browser_filters(&params.browser_filters, &mut conditions);
        if params.favorites_only {
            conditions.push("a.is_favorite = 1".to_string());
        }
        Self::append_album_filter(&mut conditions);

        conditions.push(Self::search_exclusion_condition("b"));
        conditions.push(Self::live_photo_companion_exclusion_condition().to_string());

        if let (Some(min_lat), Some(max_lat), Some(min_lon), Some(max_lon)) = (
            params.gps_min_lat,
            params.gps_max_lat,
            params.gps_min_lon,
            params.gps_max_lon,
        ) {
            conditions.push("a.gps_latitude BETWEEN ? AND ?".to_string());
            sql_params.push(Box::new(min_lat));
            sql_params.push(Box::new(max_lat));

            if min_lon <= max_lon {
                conditions.push("a.gps_longitude BETWEEN ? AND ?".to_string());
                sql_params.push(Box::new(min_lon));
                sql_params.push(Box::new(max_lon));
            } else {
                conditions.push("(a.gps_longitude >= ? OR a.gps_longitude <= ?)".to_string());
                sql_params.push(Box::new(min_lon));
                sql_params.push(Box::new(max_lon));
            }
        }

        let joiner = if params.r#match == "any" {
            " OR "
        } else {
            " AND "
        };
        let rule_count = params.rules.len();
        let where_clause = if conditions.is_empty() {
            String::new()
        } else if rule_count > 0 {
            let (rule_conditions, trailing_conditions) = conditions.split_at(rule_count);
            let mut grouped = vec![format!("({})", rule_conditions.join(joiner))];
            grouped.extend(trailing_conditions.iter().cloned());
            format!(" WHERE {}", grouped.join(" AND "))
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };

        let joins_clause = if joins.is_empty() {
            String::new()
        } else {
            format!(" {}", joins.join(" "))
        };

        Ok((joins_clause, where_clause, sql_params, needs_group))
    }

    /// Total (size + live-photo companion size) for an explicit id set.
    /// Chunked `IN` queries keep the SQL bounded for Select-All sized sets.
    pub fn get_files_size_sum(file_ids: &[i64]) -> Result<i64, String> {
        let mut total = 0i64;
        for chunk in file_ids.chunks(900) {
            if chunk.is_empty() {
                continue;
            }
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT COALESCE(SUM(a.size + COALESCE((SELECT lpv.size FROM afiles lpv WHERE lpv.id = a.live_photo_video_id), 0)), 0)
                 FROM afiles a WHERE a.id IN ({placeholders})"
            );
            let conn = open_conn()?;
            let value: i64 = conn
                .query_row(&sql, rusqlite::params_from_iter(chunk.iter()), |row| row.get(0))
                .map_err(|e| e.to_string())?;
            total = total.saturating_add(value);
        }
        Ok(total)
    }

    pub fn get_smart_query_count_and_sum(params: &SmartQueryParams) -> Result<(i64, i64), String> {
        let (joins, where_clause, sql_params, needs_group) = Self::build_smart_query_parts(params)?;
        let sql = if needs_group {
            format!(
                "SELECT COUNT(*), SUM(size) FROM (SELECT a.id, {item_size} AS size FROM afiles a
                LEFT JOIN afolders b ON a.folder_id = b.id
                LEFT JOIN albums c ON b.album_id = c.id
                {}{} GROUP BY a.id)",
                joins, where_clause,
                item_size = Self::ITEM_SIZE_SQL
            )
        } else {
            format!("{}{}{}", Self::build_count_query(), joins, where_clause)
        };
        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        Self::query_count_and_sum(&sql, &final_params)
    }

    pub fn get_smart_query_files(
        params: &SmartQueryParams,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Self>, String> {
        let (joins, where_clause, sql_params, needs_group) = Self::build_smart_query_parts(params)?;
        let mut query = Self::build_base_query();
        query.push_str(&joins);
        query.push_str(&where_clause);
        if needs_group {
            query.push_str(" GROUP BY a.id");
        }
        query.push_str(&format!(
            " ORDER BY {}",
            Self::build_order_clause_values(params.sort_type, params.sort_order, params.random_seed)
        ));
        query.push_str(" LIMIT ? OFFSET ?");

        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&limit);
        final_params.push(&offset);
        Self::query_files(&query, &final_params)
    }


    fn get_smart_query_files_in_group(
        params: &SmartQueryParams,
        group_id: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Self>, String> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let Some((group_id_expr, _)) =
            Self::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Ok(Vec::new());
        };
        let (joins, where_clause, mut sql_params, _needs_group) =
            Self::build_smart_query_parts(params)?;

        let mut query = Self::build_base_query();
        query.push_str(&joins);
        query.push_str(&where_clause);
        if where_clause.is_empty() {
            query.push_str(&format!(" WHERE {group_id_expr} = ?"));
        } else {
            query.push_str(&format!(" AND {group_id_expr} = ?"));
        }
        sql_params.push(Box::new(group_id.to_string()));

        query.push_str(" GROUP BY a.id");
        query.push_str(&format!(
            " ORDER BY {}",
            Self::build_order_clause_values(params.sort_type, params.sort_order, params.random_seed)
        ));
        query.push_str(" LIMIT ? OFFSET ?");

        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&limit);
        final_params.push(&offset);
        Self::query_files(&query, &final_params)
    }

    pub fn get_smart_grouped_query_rows(
        params: &SmartQueryParams,
        offset: i64,
        limit: i64,
    ) -> Result<GroupedQueryResult, String> {
        let groups = Self::query_smart_groups(params)?;
        Self::build_grouped_query_result(
            groups,
            offset,
            limit,
            |group, group_file_offset, group_file_limit| {
                Self::get_smart_query_files_in_group(
                    params,
                    &group.id,
                    group_file_offset,
                    group_file_limit,
                )
            },
        )
    }






    // get query timeline markers

    // get all files in a folder by folder id (DB only)
    pub fn get_files_by_folder_id(folder_id: i64) -> Result<Vec<Self>, String> {
        let sql = format!(
            "{} WHERE a.folder_id = ?1 ORDER BY a.name ASC",
            Self::build_base_query()
        );
        Self::query_files(&sql, &[&folder_id])
    }

    pub(crate) fn file_stats_in_folder(folder_id: i64) -> Result<FolderFileStats, String> {
        let conn = open_conn()?;
        let mut stmt = conn.prepare("SELECT name, size, modified_at, COALESCE(last_scan_time, 0) FROM afiles WHERE folder_id = ?1")
            .map_err(|error| error.to_string())?;
        let rows = stmt.query_map([folder_id], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?))))
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|error| error.to_string())
    }

    /// Recheck only the opened folder; avoid loading full catalog records or
    /// scanning every file in the library during background mtime synchronization.
    pub fn refresh_cloud_state(folder_id: i64, folder_path: &str) -> Result<(bool, bool), String> {
        if !cfg!(any(target_os = "windows", target_os = "macos")) {
            return Ok((false, false));
        }
        let mut conn = open_conn()?;
        Self::refresh_cloud_state_on(&mut conn, folder_id, Path::new(folder_path))
    }

    pub(super) fn refresh_cloud_state_on(conn: &mut Connection, folder_id: i64, folder_path: &Path) -> Result<(bool, bool), String> {
        let mut changed = Vec::new();
        let mut needs_indexing = false;
        {
            let mut stmt = conn.prepare(
                "SELECT id, name, cloud_only, metadata_pending FROM afiles WHERE folder_id = ?1",
            ).map_err(|e| e.to_string())?;
            let files = stmt.query_map([folder_id], |row| Ok((
                row.get::<_, i64>(0)?, row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?, row.get::<_, bool>(3)?,
            ))).map_err(|e| e.to_string())?;
            for file in files {
                let (id, name, was_cloud_only, pending) = file.map_err(|e| e.to_string())?;
                let Ok(metadata) = fs::metadata(folder_path.join(name)) else { continue };
                let cloud_only = t_utils::is_cloud_only(&metadata);
                needs_indexing |= !cloud_only && (was_cloud_only || pending);
                if cloud_only != was_cloud_only { changed.push((id, cloud_only)); }
            }
        }
        if !changed.is_empty() {
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            {
                let mut update = tx.prepare("UPDATE afiles SET cloud_only = ?1 WHERE id = ?2")
                    .map_err(|e| e.to_string())?;
                for (id, cloud_only) in &changed {
                    update.execute(params![cloud_only, id]).map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
            bump_catalog_revision();
        }
        Ok((!changed.is_empty(), needs_indexing))
    }

    // --- AI Logic ---

    /// check ai status
    pub fn check_ai_status(state: &State<t_ai::AiState>) -> String {
        match state.0.try_lock() {
            Ok(engine) if engine.is_loaded() => "AI Models Loaded".into(),
            Ok(_) => "AI Engine Initialized (Models Not Loaded)".into(),
            Err(std::sync::TryLockError::WouldBlock) => "AI Models Loading or Busy".into(),
            Err(error) => format!("AI initialization failed: {error}"),
        }
    }

    /// get query embedding from search text or similar image id
    pub fn get_query_embedding(
        app: &tauri::AppHandle,
        state: &State<t_ai::AiState>,
        params: &ImageSearchParams,
    ) -> Result<Option<Vec<f32>>, String> {
        if !params.search_text.is_empty() {
            let mut engine = state.0.lock().unwrap_or_else(|e| e.into_inner());
            Ok(Some(engine.encode_text(&params.search_text)?))
        } else if let Some(file_id) = params.file_id.filter(|&id| id > 0) {
            match Self::get_embedding_by_id(file_id) {
                Ok(emb) => Ok(Some(emb)),
                Err(_) => {
                    Self::generate_embedding(app, state, file_id)?;
                    Ok(Some(Self::get_embedding_by_id(file_id)?))
                }
            }
        } else {
            Ok(None)
        }
    }

    /// generate embedding for a file
    pub fn generate_embedding(
        app: &tauri::AppHandle,
        state: &State<t_ai::AiState>,
        file_id: i64,
    ) -> Result<String, String> {
        Self::generate_embedding_with_thumb(app, state, file_id, None)
    }

    /// Embedding with an optional preloaded thumbnail: the thumbnail queue
    /// hands the freshly generated bytes over, so the embedding job does not
    /// re-read the shard store for the file it just processed.
    pub fn generate_embedding_with_thumb(
        app: &tauri::AppHandle,
        state: &State<t_ai::AiState>,
        file_id: i64,
        preloaded_thumb: Option<std::sync::Arc<Vec<u8>>>,
    ) -> Result<String, String> {
        // 1. Fetch file info to get path
        let file_opt = Self::get_file_info(file_id).map_err(|e| e.to_string())?;
        let file = file_opt.ok_or("File not found")?;

        // 2. Check if it's an image
        // file_type: 1 is image, 3 is HEIC
        if file.file_type != Some(1) && file.file_type != Some(3) {
            return Err("File is not an image".to_string());
        }

        let file_path = file.file_path.ok_or("File path not resolved")?;

        // 3. Check if embedding exists
        if let Ok(embeds) = Self::get_embedding_by_id(file_id) {
            if !embeds.is_empty() {
                return Ok("Embedding already exists".to_string());
            }
        }

        // Without a stored thumbnail, encoding reads (and would download) an online-only original.
        let thumb = match preloaded_thumb {
            Some(bytes) => Ok(Some(AThumb {
                id: None,
                file_id,
                error_code: 0,
                thumb_data: Some((*bytes).clone()),
                thumb_key: None,
                thumb_mtime: None,
                thumb_size: None,
                updated_at: None,
                avg_color: None,
                thumb_data_base64: None,
            })),
            None => AThumb::fetch(file_id),
        };
        if !matches!(&thumb, Ok(Some(t)) if t.thumb_data.is_some()) && t_utils::is_cloud_only_path(&file_path) {
            return Err("Skipped: the original is online-only".to_string());
        }

        // 4. Generate embedding. Concurrent indexing requests are coalesced into
        // one batched vision-encoder run (see `t_ai_batch`), so this path must
        // not hold the engine lock while it waits for its turn.
        let encode_original = || -> Result<Vec<f32>, String> {
            if !t_utils::content_readable(&file_path) {
                return Err("Skipped: the original is not local".to_string());
            }
            let mut engine = state.0.lock().map_err(|e| e.to_string())?;
            engine.encode_image(&file_path)
        };

        // Optimized: Use thumbnail if available (much faster than loading original)
        // Fallback to original file if thumbnail is missing or fails to process
        let thumb_bytes = match thumb {
            Ok(Some(thumb)) => thumb.thumb_data,
            _ => None,
        };
        let embedding = match thumb_bytes {
            Some(thumb_bytes) => {
                match panic::catch_unwind(AssertUnwindSafe(|| {
                    crate::t_ai_batch::encode_image_from_bytes(app, thumb_bytes)
                })) {
                    Ok(Ok(embedding)) => embedding,
                    // Corrupt thumbnail, or a panic inside the encoder: retry
                    // once against the original file.
                    _ => match panic::catch_unwind(AssertUnwindSafe(encode_original)) {
                        Ok(res) => res?,
                        Err(_) => {
                            return Err(format!(
                                "Embedding panic while encoding original image: {file_path}"
                            ))
                        }
                    },
                }
            }
            _ => match panic::catch_unwind(AssertUnwindSafe(encode_original)) {
                Ok(res) => res?,
                Err(_) => {
                    return Err(format!(
                        "Embedding panic while encoding original image: {file_path}"
                    ))
                }
            },
        };

        // 5. Save to DB
        let _ =
            Self::update_embedding(file_id, embedding).map_err(|e| format!("DB Error: {e}"))?;

        Ok("Embedding generated and saved".to_string())
    }

    /// Prune every album in the current library, reporting per-album counts.
    pub fn prune_missing_files_all(dry_run: bool) -> Result<Vec<PruneReport>, String> {
        let albums = Album::get_all_albums()?;
        let mut reports = Vec::with_capacity(albums.len());
        for album in albums {
            let Some(album_id) = album.id else { continue };
            match Self::prune_missing_files(album_id, dry_run) {
                Ok(report) => reports.push(report),
                // An album on a disconnected drive must not stop the others.
                Err(error) => reports.push(PruneReport {
                    album_id,
                    catalog_rows: 0,
                    disk_files: 0,
                    missing: 0,
                    deleted: 0,
                    dry_run,
                    error: Some(error),
                }),
            }
        }
        Ok(reports)
    }

    /// Drop catalog rows whose file no longer exists on disk.
    /// A library that has been moved/renamed outside the app accumulates rows
    /// that no longer have a file (the live catalog held 406,208 rows for
    /// 146,055 files), which inflates the database and slows every scan and
    /// list query. `dry_run` only reports what would be removed.
    pub fn prune_missing_files(album_id: i64, dry_run: bool) -> Result<PruneReport, String> {
        let album = Album::get_album_by_id(album_id).map_err(|e| e.to_string())?;
        if !std::path::Path::new(&album.path).is_dir() {
            return Err(format!(
                "album root is not accessible, refusing to prune: {}",
                album.path
            ));
        }

        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT a.id, a.name, f.path
                 FROM afiles a JOIN afolders f ON a.folder_id = f.id
                 WHERE f.album_id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows: Vec<(i64, String, String)> = stmt
            .query_map(params![album_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        drop(stmt);

        let mut existing: std::collections::HashSet<String> = std::collections::HashSet::new();
        for entry in walkdir::WalkDir::new(&album.path)
            .into_iter()
            .filter_map(std::result::Result::ok)
        {
            if entry.file_type().is_file() {
                existing.insert(entry.path().to_string_lossy().to_lowercase());
            }
        }

        let mut stale: Vec<i64> = Vec::new();
        for (id, name, folder_path) in &rows {
            let full = std::path::Path::new(folder_path)
                .join(name)
                .to_string_lossy()
                .to_lowercase();
            if !existing.contains(&full) {
                stale.push(*id);
            }
        }

        let mut deleted = 0usize;
        if !dry_run && !stale.is_empty() {
            // Safety rails: a walk that silently finds nothing (permissions, a
            // stale mount, an album rooted at a parent that moved) would mark the
            // whole catalog stale and delete it. Refuse that shape outright.
            if existing.is_empty() {
                return Err(format!(
                    "refusing to prune: the folder walk found no files under {}",
                    album.path
                ));
            }
            if stale.len() > 1000 && stale.len() * 2 > rows.len() {
                return Err(format!(
                    "refusing to prune: {} of {} catalog rows would be deleted ({} files found on disk). \
                     Run a normal scan first to confirm the album path is right.",
                    stale.len(),
                    rows.len(),
                    existing.len()
                ));
            }
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            for chunk in stale.chunks(500) {
                for id in chunk {
                    tx.execute("DELETE FROM afiles WHERE id = ?1", params![id])
                        .map_err(|e| format!("failed deleting file row {id}: {e}"))?;
                    deleted += 1;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
            if deleted > 0 {
                bump_catalog_revision();
            }
        }
        if !dry_run && !stale.is_empty() {
            let library_id = Self::current_library_id_for_cleanup();
            let thumb_items = Self::thumb_store_items_for_file_ids(&conn, &stale)?;
            crate::t_thumb_store::remove_many(&library_id, &thumb_items);
        }

        Ok(PruneReport {
            album_id,
            catalog_rows: rows.len(),
            disk_files: existing.len(),
            missing: stale.len(),
            deleted,
            dry_run,
            error: None,
        })
    }

    /// Move inline thumbnail bytes out of `athumbs` into the sharded store.
    ///
    /// Older builds stored every thumbnail as a BLOB inside the catalog, which is
    /// why a 146k-photo library carried a 1.7 GB `default.db`. Moving the pixels
    /// out (and then running VACUUM) returns that space and keeps every list
    /// query fast. Safe to run repeatedly: rows already migrated are skipped.
    pub fn migrate_thumbs_to_store() -> Result<MigrateThumbsReport, String> {
        let library_id = crate::t_config::current_library_id()?;
        let conn = open_conn()?;
        let mut moved = 0usize;
        let mut failed = 0usize;
        let mut bytes = 0u64;
        // One inline thumbnail row: (file_id, thumb_key, thumb_size, thumb_data).
        type ThumbRow = (i64, Option<String>, Option<i64>, Vec<u8>);
        loop {
            let batch: Vec<ThumbRow> = {                let mut stmt = conn
                    .prepare(
                        "SELECT file_id, thumb_key, thumb_size, thumb_data
                         FROM athumbs WHERE thumb_data IS NOT NULL LIMIT 500",
                    )
                    .map_err(|e| e.to_string())?;
                
                stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                            row.get::<_, Vec<u8>>(3)?,
                        ))
                    })
                    .map_err(|e| e.to_string())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?
            };
            if batch.is_empty() {
                break;
            }
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            for (file_id, key, size, data) in &batch {
                match key {
                    Some(key) => {
                        if crate::t_thumb_store::put(
                            &library_id,
                            key,
                            u32::try_from(size.unwrap_or(0).max(0)).unwrap_or(u32::MAX),
                            data,
                        )
                        .is_ok()
                        {
                            bytes += data.len() as u64;
                            moved += 1;
                        } else {
                            failed += 1;
                            // Leave the bytes in place so a later run retries.
                            continue;
                        }
                    }
                    // No cache key means the store cannot address it; drop it.
                    None => failed += 1,
                }
                tx.execute(
                    "UPDATE athumbs SET thumb_data = NULL WHERE file_id = ?1",
                    params![file_id],
                )
                .map_err(|e| e.to_string())?;
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        Ok(MigrateThumbsReport {
            moved,
            failed,
            bytes_moved: bytes,
        })
    }

    /// Drop every cached thumbnail of the current library and forget its keys.
    ///
    /// Pixels live in the sharded store, so this only deletes files: catalog rows
    /// stay (a thumbnail is regenerated on demand), which is exactly why clearing
    /// the cache can no longer provoke a rescan.
    pub fn purge_thumbnail_cache() -> Result<PurgeThumbsReport, String> {
        let library_id = crate::t_config::current_library_id()?;
        let freed = crate::t_thumb_store::clear(&library_id)?;
        let conn = open_conn()?;
        let cleared = conn
            .execute(
                "UPDATE athumbs SET thumb_data = NULL, thumb_key = NULL WHERE thumb_key IS NOT NULL",
                [],
            )
            .map_err(|e| e.to_string())?;
        Ok(PurgeThumbsReport {
            cleared_rows: cleared,
            freed_bytes: freed,
        })
    }

    /// Move legacy per-file thumbnail fragments (pre-sharded-store layout) into
    /// the sharded store and delete the old files. Unreferenced fragments are
    /// left for `clean_unused_cache`.
    pub fn migrate_legacy_thumbnail_fragments(
    ) -> Result<crate::t_thumb_store::LegacyFragmentMigration, String> {
        // Batch-load key → tier once instead of issuing a point query per legacy
        // file; the map stays scoped to this startup maintenance task.
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT thumb_key, thumb_size FROM athumbs
                 WHERE thumb_key IS NOT NULL AND thumb_size IS NOT NULL",
            )
            .map_err(|e| e.to_string())?;
        let mut tiers: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (key, size) = row.map_err(|e| e.to_string())?;
            tiers.entry(key).or_insert_with(|| thumb_tier(size));
        }
        let mut lookup = |key: &str| tiers.get(key).copied();
        let roots = crate::t_cache_storage::legacy_cache_roots();
        Ok(crate::t_thumb_store::migrate_legacy_fragments(
            &roots,
            &mut lookup,
        ))
    }

    /// `VACUUM` the catalog so space freed by the thumbnail migration is actually
    /// returned to the filesystem.
    #[cfg(test)]
    pub fn vacuum_catalog() -> Result<(), String> {
        let conn = open_conn()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|e| e.to_string())?;
        conn.execute_batch("VACUUM;").map_err(|e| e.to_string())?;
        // In WAL mode VACUUM rewrites the database into the WAL; without a
        // second TRUNCATE checkpoint the main file keeps its old size and the
        // reclaimed space is only recovered when the last connection closes.
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Bytes of free pages currently held inside the catalog file.
    #[cfg(test)]
    pub fn catalog_freelist_bytes() -> Result<u64, String> {
        let conn = open_conn()?;
        let page_size: i64 = conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        let freelist: i64 = conn
            .query_row("PRAGMA freelist_count", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        Ok(u64::try_from(freelist.max(0))
            .unwrap_or(0)
            .saturating_mul(u64::try_from(page_size.max(0)).unwrap_or(0)))
    }

    /// Update embedding for a file
    pub fn update_embedding(file_id: i64, embedding: Vec<f32>) -> Result<usize, String> {
        // Convert Vec<f32> to Vec<u8>
        let mut bytes = Vec::with_capacity(embedding.len() * 4);
        for val in embedding {
            bytes.extend_from_slice(&val.to_le_bytes());
        }

        let conn = open_conn()?;
        let result = conn
            .execute(
                "UPDATE afiles SET embeds = ?1 WHERE id = ?2",
                params![bytes, file_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    pub fn get_embedding_by_id(file_id: i64) -> Result<Vec<f32>, String> {
        let conn = open_conn()?;
        let embeds_blob: Vec<u8> = conn
            .query_row(
                "SELECT embeds FROM afiles WHERE id = ?1 AND embeds IS NOT NULL",
                params![file_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Image embedding not found".to_string())?;

        let embedding: Vec<f32> = embeds_blob
            .as_chunks::<4>().0.iter()
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();

        Ok(embedding)
    }

    pub(super) fn image_search_scope_condition(scope_file_ids: Option<&[i64]>) -> Result<(String, Option<String>), String> {
        let scope_json = scope_file_ids
            .map(|ids| serde_json::to_string(ids).map_err(|error| error.to_string()))
            .transpose()?;
        let clause = if scope_json.is_some() {
            " AND a.id IN (SELECT value FROM json_each(?))".to_string()
        } else {
            String::new()
        };
        Ok((clause, scope_json))
    }

    /// search similar images
    pub fn search_similar_images(
        app: &tauri::AppHandle,
        state: &State<t_ai::AiState>,
        params: ImageSearchParams,
    ) -> Result<Vec<Self>, String> {
        if params.scope_file_ids.as_ref().is_some_and(Vec::is_empty) { return Ok(Vec::new()); }
        // 1. Determine Target Embedding
        let embedding_opt = Self::get_query_embedding(app, state, &params)?;
        let embedding =
            embedding_opt.ok_or_else(|| "No file_id or search_text provided".to_string())?;

        // 2. Perform Vector Search
        let conn = open_conn()?;

        let mut query = "SELECT a.id, a.embeds
            FROM afiles a
            LEFT JOIN afolders b ON a.folder_id = b.id
            WHERE a.embeds IS NOT NULL"
            .to_string();

        query.push_str(" AND ");
        query.push_str(&Self::search_exclusion_condition("b"));

        query.push_str(&Self::album_filter_sql("a"));

        if let Some(ft_condition) = Self::build_browser_file_type_condition(params.file_type) {
            query.push_str(" AND ");
            query.push_str(&ft_condition);
        }

        let (scope_clause, scope_json) = Self::image_search_scope_condition(params.scope_file_ids.as_deref())?;
        query.push_str(&scope_clause);
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(rusqlite::params_from_iter(scope_json.iter()), |row| {
                let id: i64 = row.get(0)?;
                let embeds_blob: Vec<u8> = row.get(1)?;
                Ok((id, embeds_blob))
            })
            .map_err(|e| e.to_string())?;

        let mut scores: Vec<(i64, f32)> = Vec::new();

        let threshold = params.threshold.clamp(0.0, 1.0);
        let query_norm = embedding
            .iter()
            .map(|value| value * value)
            .sum::<f32>()
            .sqrt();

        // Calculate similarity
        for row in rows {
            let (id, embeds_blob) = row.map_err(|e| e.to_string())?;
            let score = Self::cosine_similarity_blob(&embedding, query_norm, &embeds_blob);

            if score > threshold {
                scores.push((id, score));
            }
        }

        // Sort by score descending
        scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        // Fetch full file info in batches, then restore similarity order.
        let result_ids = scores.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let files = Self::get_files_by_ids(&result_ids)?;
        let mut files_by_id = files
            .into_iter()
            .filter_map(|file| file.id.map(|id| (id, file)))
            .collect::<HashMap<_, _>>();
        let results = result_ids
            .into_iter()
            .filter_map(|id| files_by_id.remove(&id))
            .collect::<Vec<_>>();

        println!("Returning {} files", results.len());

        Ok(results)
    }

    fn cosine_similarity_blob(query: &[f32], query_norm: f32, blob: &[u8]) -> f32 {
        if query_norm == 0.0 || !blob.len().is_multiple_of(4) {
            return 0.0;
        }

        let file_len = blob.len() / 4;
        if file_len != query.len() {
            return 0.0;
        }

        let mut dot_product = 0.0_f32;
        let mut file_norm_squared = 0.0_f32;
        for (index, chunk) in blob.as_chunks::<4>().0.iter().enumerate() {
            let value = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            dot_product += query[index] * value;
            file_norm_squared += value * value;
        }

        let file_norm = file_norm_squared.sqrt();
        if file_norm == 0.0 {
            0.0
        } else {
            dot_product / (query_norm * file_norm)
        }
    }
}
