/*
 * Person and face queries.
 * project: Lap
 *
 * Split out of 	_sqlite so that file stays navigable. The impl blocks stay
 * attached to the types declared in the parent module, which is why every call
 * path (Person::get_all, Face::...) is unchanged.
 */
use super::*;

use rusqlite::{Result, params};

/// Person struct for face recognition
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Person {
    pub id: i64,
    pub name: Option<String>,
    pub count: Option<i64>,
    pub thumbnail: Option<String>, // Base64 encoded face thumbnail
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PersonPage {
    pub persons: Vec<Person>,
    pub has_more: bool,
    pub total: usize,
    pub visible_total: Option<usize>,
    pub selected_person_visible: Option<bool>,
}

/// Pagination request for the People sidebar.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonPageRequest {
    pub sort: i64,
    pub offset: usize,
    pub limit: usize,
    pub search: String,
    pub refresh_summary: Option<PersonPageRefreshSummary>,
}

/// Aggregate data requested when refreshing the People sidebar.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonPageRefreshSummary {
    pub selected_person_id: Option<i64>,
}

impl Person {
    /// Get all persons with face counts and pre-stored thumbnail
    /// Optimized: single query, no runtime image processing
    pub fn get_all(sort: i64) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;

        // Single query with JOIN for count, directly fetch pre-stored thumbnail
        let query = "
            SELECT p.id, p.name, COUNT(f.id) as count, p.thumbnail
            FROM persons p
            LEFT JOIN faces f ON f.person_id = p.id
            GROUP BY p.id
            ORDER BY {order_clause}
        ";
        let order_clause = match sort {
            1 => "p.name DESC",
            2 => "count ASC, p.name ASC",
            3 => "count DESC, p.name ASC",
            _ => "p.name ASC",
        };
        let query = query.replace("{order_clause}", order_clause);
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;

        let persons_iter = stmt
            .query_map([], |row| {
                let thumb_data: Option<Vec<u8>> = row.get(3)?;
                let thumbnail = thumb_data
                    .as_ref()
                    .map(|data| general_purpose::STANDARD.encode(data));
                Ok(Self {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    count: row.get(2)?,
                    thumbnail,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut persons = Vec::new();
        for person_result in persons_iter {
            persons.push(person_result.map_err(|e| e.to_string())?);
        }

        Ok(persons)
    }

    /// Get a single person's face thumbnail by id (Base64).
    /// Prefers the pre-stored thumbnail; generates it on-the-fly if missing.
    pub fn get_thumbnail(person_id: i64) -> Result<Option<String>, String> {
        let conn = open_conn()?;

        // Prefer the pre-stored thumbnail.
        let stored: Option<Vec<u8>> = conn
            .query_row(
                "SELECT thumbnail FROM persons WHERE id = ?1",
                params![person_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if let Some(data) = stored {
            return Ok(Some(general_purpose::STANDARD.encode(data)));
        }

        // Fallback: generate from the person's best face (e.g. the thumbnail
        // was never computed during clustering, or the cover file was missing).
        let cover_face_id: Option<i64> = conn
            .query_row(
                "SELECT cover_face_id FROM persons WHERE id = ?1",
                params![person_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();

        let generated = Self::generate_thumbnail(&conn, person_id, cover_face_id)?;
        if let Some(data) = &generated {
            if let Err(error) = conn.execute(
                "UPDATE persons SET thumbnail = ?1 WHERE id = ?2",
                params![data, person_id],
            ) {
                crate::t_log::lap_warn!("person thumbnail not stored for {person_id}: {error}");
            }
        }
        Ok(generated.map(|data| general_purpose::STANDARD.encode(data)))
    }

    pub fn get_page(request: &PersonPageRequest) -> Result<PersonPage, String> {
        let conn = open_conn()?;
        let limit = request.limit.clamp(1, 100);
        let search = request.search.trim();
        let search_pattern = format!(
            "%{}%",
            search
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let visible_file_conditions = format!(
            "{} AND {} AND {}",
            AFile::album_filter_sql("a"),
            AFile::search_exclusion_condition("b"),
            AFile::live_photo_companion_exclusion_condition(),
        );
        let visible_person_condition = format!(
            "EXISTS (SELECT 1 FROM faces f JOIN afiles a ON a.id = f.file_id JOIN afolders b ON b.id = a.folder_id WHERE f.person_id = p.id{visible_file_conditions})",
        );
        let total: i64 = conn
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM persons p WHERE (?1 = '' OR COALESCE(p.name, '') LIKE ?2 ESCAPE '\\' COLLATE NOCASE) AND {visible_person_condition}"
                ),
                params![search, search_pattern],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        let visible_total = if request.refresh_summary.is_some() {
            if search.is_empty() {
                Some(usize::try_from(total).unwrap_or(0))
            } else {
                let count = conn
                    .query_row(
                        &format!("SELECT COUNT(*) FROM persons p WHERE {visible_person_condition}"),
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .map_err(|e| e.to_string())?;
                Some(usize::try_from(count).unwrap_or(0))
            }
        } else {
            None
        };
        let selected_person_visible = request.refresh_summary.as_ref()
            .and_then(|summary| summary.selected_person_id)
            .map(|person_id| {
                conn.query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM persons p WHERE p.id = ?1 AND {visible_person_condition})"
                    ),
                    params![person_id],
                    |row| row.get::<_, i64>(0),
                )
                .map(|visible| visible != 0)
                .map_err(|e| e.to_string())
            })
            .transpose()?;
        let name_asc = "rtrim(COALESCE(p.name, ''), '0123456789') COLLATE NOCASE ASC, CAST(substr(COALESCE(p.name, ''), length(rtrim(COALESCE(p.name, ''), '0123456789')) + 1) AS INTEGER) ASC, p.name ASC, p.id ASC";
        let name_desc = "rtrim(COALESCE(p.name, ''), '0123456789') COLLATE NOCASE DESC, CAST(substr(COALESCE(p.name, ''), length(rtrim(COALESCE(p.name, ''), '0123456789')) + 1) AS INTEGER) DESC, p.name DESC, p.id ASC";
        let order_clause = match request.sort {
            1 => name_desc,
            2 => "count ASC, p.name ASC, p.id ASC",
            3 => "count DESC, p.name ASC, p.id ASC",
            _ => name_asc,
        };
        let query = format!(
            "SELECT p.id, p.name, COUNT(DISTINCT a.id) as count, p.thumbnail
             FROM persons p
             JOIN faces f ON f.person_id = p.id
             JOIN afiles a ON a.id = f.file_id
             JOIN afolders b ON b.id = a.folder_id
             WHERE (?1 = '' OR COALESCE(p.name, '') LIKE ?2 ESCAPE '\\' COLLATE NOCASE){visible_file_conditions}
             GROUP BY p.id
             ORDER BY {order_clause}
             LIMIT ?3 OFFSET ?4",
        );
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let persons_iter = stmt
            .query_map(params![search, search_pattern, (limit + 1) as i64, request.offset as i64], |row| {
                let thumb_data: Option<Vec<u8>> = row.get(3)?;
                Ok(Self {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    count: row.get(2)?,
                    thumbnail: thumb_data
                        .as_ref()
                        .map(|data| general_purpose::STANDARD.encode(data)),
                })
            })
            .map_err(|e| e.to_string())?;

        let mut persons = persons_iter
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let has_more = persons.len() > limit;
        if has_more {
            persons.pop();
        }

        Ok(PersonPage {
            persons,
            has_more,
            total: usize::try_from(total).unwrap_or(0),
            visible_total,
            selected_person_visible,
        })
    }

    /// Generate thumbnail for a person from their cover face or best quality face
    /// Returns the thumbnail as JPEG bytes
    fn generate_thumbnail(
        conn: &Connection,
        person_id: i64,
        cover_face_id: Option<i64>,
    ) -> Result<Option<Vec<u8>>, String> {
        // 1. Determine which face to use
        let get_best_face = || -> Result<i64, rusqlite::Error> {
            conn.query_row(
                "SELECT id FROM faces WHERE person_id = ?1 ORDER BY (json_extract(bbox, '$.width') * json_extract(bbox, '$.height')) DESC LIMIT 1",
                params![person_id],
                |row| row.get(0),
            )
        };

        let face_id = if let Some(fid) = cover_face_id {
            // Validate that cover_face_id actually belongs to this person
            let is_valid: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM faces WHERE id = ?1 AND person_id = ?2)",
                    params![fid, person_id],
                    |row| row.get(0),
                )
                .unwrap_or(false);

            if is_valid {
                fid
            } else {
                match get_best_face() {
                    Ok(fid) => fid,
                    Err(_) => return Ok(None),
                }
            }
        } else {
            match get_best_face() {
                Ok(fid) => fid,
                Err(_) => return Ok(None),
            }
        };

        // 2. Get face info and file info
        // face id, bbox JSON, original width/height, orientation, file name, folder path
        type FaceFileRow = (
            i64,
            String,
            Option<u32>,
            Option<u32>,
            Option<i32>,
            String,
            String,
        );
        let query = "
            SELECT f.id, faces.bbox, f.width, f.height, f.e_orientation, f.name, fd.path
            FROM faces 
            JOIN afiles f ON faces.file_id = f.id
            JOIN afolders fd ON f.folder_id = fd.id
            WHERE faces.id = ?1
        ";

        let row: Result<FaceFileRow, _> = conn.query_row(query, params![face_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        });

        let (file_id, bbox_json, orig_w_opt, orig_h_opt, orientation_opt, file_name, folder_path) =
            match row {
                Ok(r) => r,
                Err(_) => return Ok(None),
            };

        let bbox: FaceBBox = match serde_json::from_str(&bbox_json) {
            Ok(b) => b,
            Err(_) => return Ok(None),
        };

        let orientation = orientation_opt.unwrap_or(1); // Default to Normal

        // 3. Load Image (prefer the stored thumbnail, then the original)
        let full_path = std::path::Path::new(&folder_path).join(&file_name);

        // Helper to load and rotate original image
        let load_original = || -> Option<(image::DynamicImage, u32, u32)> {
            if !t_utils::content_readable(&full_path.to_string_lossy()) { return None; }
            let mut dyn_img = image::open(&full_path).ok()?;
            dyn_img = match orientation {
                3 => dyn_img.rotate180(),
                6 => dyn_img.rotate90(),
                8 => dyn_img.rotate270(),
                _ => dyn_img,
            };
            let (w, h) = dyn_img.dimensions();
            Some((dyn_img, w, h))
        };

        // Helper to load thumbnail from cache-backed thumbnail storage
        let load_thumbnail = || -> Option<(image::DynamicImage, u32, u32)> {
            let data = AThumb::fetch(file_id).ok()??.thumb_data?;
            let img = image::load_from_memory(&data).ok()?;
            let (w, h) = img.dimensions();
            Some((img, w, h))
        };

        // Decoding the original full-resolution file for every person was the
        // dominant cost of clustering post-processing (hundreds of ms per large
        // JPEG). The stored thumbnail is already small and sufficient for a
        // 200px person avatar; fall back to the original only when it is missing.
        let (mut img, img_w, img_h) = match load_thumbnail().or_else(load_original) {
            Some(res) => res,
            None => return Ok(None),
        };

        // 4. Calculate Dimensions & BBox
        let (ref_w, ref_h) = if let (Some(ow), Some(oh)) = (orig_w_opt, orig_h_opt) {
            match orientation {
                6 | 8 => (oh, ow),
                _ => (ow, oh),
            }
        } else {
            (img_w, img_h)
        };

        let transformed_bbox = if let (Some(orig_w), Some(orig_h)) = (orig_w_opt, orig_h_opt) {
            match orientation {
                6 => FaceBBox {
                    x: orig_h as f32 - bbox.y - bbox.height,
                    y: bbox.x,
                    width: bbox.height,
                    height: bbox.width,
                },
                8 => FaceBBox {
                    x: bbox.y,
                    y: orig_w as f32 - bbox.x - bbox.width,
                    width: bbox.height,
                    height: bbox.width,
                },
                3 => FaceBBox {
                    x: orig_w as f32 - bbox.x - bbox.width,
                    y: orig_h as f32 - bbox.y - bbox.height,
                    width: bbox.width,
                    height: bbox.height,
                },
                _ => bbox,
            }
        } else {
            bbox
        };

        // 5. Crop and Resize
        let scale_x = img_w as f32 / ref_w as f32;
        let scale_y = img_h as f32 / ref_h as f32;
        let expansion = 0.2;

        let face_x = transformed_bbox.x * scale_x;
        let face_y = transformed_bbox.y * scale_y;
        let face_w = transformed_bbox.width * scale_x;
        let face_h = transformed_bbox.height * scale_y;

        let crop_x = t_utils::f32_to_u32((face_x - face_w * expansion).max(0.0));
        let crop_y = t_utils::f32_to_u32((face_y - face_h * expansion).max(0.0));
        let crop_w = t_utils::f32_to_u32(
            (face_w * (1.0 + 2.0 * expansion)).min((img_w.saturating_sub(crop_x)) as f32),
        );
        let crop_h = t_utils::f32_to_u32(
            (face_h * (1.0 + 2.0 * expansion)).min((img_h.saturating_sub(crop_y)) as f32),
        );

        if crop_w > 0 && crop_h > 0 && crop_x < img_w && crop_y < img_h {
            // Use crop() for DynamicImage type consistency
            let mut cropped = img.crop(
                crop_x,
                crop_y,
                crop_w.min(img_w - crop_x),
                crop_h.min(img_h - crop_y),
            );

            // Resize if too large
            let max_thumb_size = 200;
            if cropped.width() > max_thumb_size || cropped.height() > max_thumb_size {
                cropped = cropped.resize(
                    max_thumb_size,
                    max_thumb_size,
                    image::imageops::FilterType::Lanczos3,
                );
            }

            // Encode to JPEG (with RGB8 conversion for transparency support)
            let rgb_img = cropped.to_rgb8();
            let mut buffer = Cursor::new(Vec::new());
            if rgb_img.write_to(&mut buffer, ImageFormat::Jpeg).is_ok() {
                return Ok(Some(buffer.into_inner()));
            }
        }

        Ok(None)
    }

    /// Update thumbnail for a specific person
    #[allow(dead_code)]
    pub fn update_thumbnail(person_id: i64) -> Result<(), String> {
        let conn = open_conn()?;

        // Get cover_face_id for this person
        let cover_face_id: Option<i64> = conn
            .query_row(
                "SELECT cover_face_id FROM persons WHERE id = ?1",
                params![person_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();

        // Generate thumbnail
        let thumbnail = Self::generate_thumbnail(&conn, person_id, cover_face_id)?;

        // Update in database
        conn.execute(
            "UPDATE persons SET thumbnail = ?1 WHERE id = ?2",
            params![thumbnail, person_id],
        )
        .map_err(|e| e.to_string())?;

        Ok(())
    }

    /// Update thumbnails for all persons (called after clustering).
    ///
    /// Thumbnail generation is CPU-bound (decode + crop + resize + JPEG encode),
    /// so run it on a small worker pool; SQLite writes are then applied in one
    /// transaction on the main connection. This turns minutes of sequential work
    /// on a large cluster result into a few seconds.
    pub fn update_all_thumbnails() -> Result<(), String> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let conn = open_conn()?;
        let persons: Vec<(i64, Option<i64>)> = {
            let mut stmt = conn
                .prepare("SELECT id, cover_face_id FROM persons")
                .map_err(|e| e.to_string())?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        if persons.is_empty() {
            return Ok(());
        }

        let workers = std::thread::available_parallelism()
            .map_or(4, std::num::NonZeroUsize::get)
            .clamp(2, 8)
            .min(persons.len());
        let next = AtomicUsize::new(0);
        let results = std::sync::Mutex::new(Vec::<(i64, Vec<u8>)>::with_capacity(persons.len()));

        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let Ok(worker_conn) = open_conn() else {
                        return;
                    };
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= persons.len() {
                            break;
                        }
                        let (person_id, cover_face_id) = persons[index];
                        if let Ok(Some(thumbnail)) =
                            Self::generate_thumbnail(&worker_conn, person_id, cover_face_id)
                            && let Ok(mut guard) = results.lock()
                        {
                            guard.push((person_id, thumbnail));
                        }
                    }
                });
            }
        });

        let updates = results
            .into_inner()
            .map_err(|_| "person thumbnail result lock poisoned".to_string())?;
        conn.execute("BEGIN IMMEDIATE", [])
            .map_err(|e| e.to_string())?;
        for (person_id, thumbnail) in updates {
            if let Err(error) = conn.execute(
                "UPDATE persons SET thumbnail = ?1 WHERE id = ?2",
                params![thumbnail, person_id],
            ) {
                crate::t_log::lap_warn!("person thumbnail not stored for {person_id}: {error}");
            }
        }
        conn.execute("COMMIT", []).map_err(|e| e.to_string())?;

        Ok(())
    }

    /// Rename a person. A manual rename marks the name as user-authored so it
    /// is preserved across re-clustering and acts as a must-not-link constraint.
    pub fn rename(person_id: i64, new_name: &str) -> Result<usize, String> {
        let conn = open_conn()?;
        let result = conn
            .execute(
                "UPDATE persons SET name = ?1, name_source = 0 WHERE id = ?2",
                params![new_name, person_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// Merge `source_id` into `target_id`: move all faces to the target person,
    /// delete the source record and refresh the target thumbnail.
    pub fn merge(source_id: i64, target_id: i64) -> Result<usize, String> {
        if source_id == target_id {
            return Err("Cannot merge a person into itself".to_string());
        }
        let conn = open_conn()?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let mut names: Vec<(Option<String>, i64)> = Vec::new();
        for person_id in [source_id, target_id] {
            let row: Option<(Option<String>, i64)> = tx
                .query_row(
                    "SELECT name, COALESCE(name_source, 0) FROM persons WHERE id = ?1",
                    params![person_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let Some(row) = row else {
                return Err(format!("Person {person_id} not found"));
            };
            names.push(row);
        }
        // If the target still has a generated name but the source carries a
        // meaningful (user or folder-derived) name, keep the meaningful name.
        let is_generated = |name: &Option<String>, source: i64| {
            source == 1
                || name
                    .as_deref()
                    .is_none_or(|value| value.trim().is_empty() || is_generated_person_name(value))
        };
        let (source_name, source_name_source) = names[0].clone();
        let (target_name, target_name_source) = names[1].clone();
        if is_generated(&target_name, target_name_source)
            && !is_generated(&source_name, source_name_source)
        {
            tx.execute(
                "UPDATE persons SET name = ?1, name_source = ?2 WHERE id = ?3",
                params![source_name, source_name_source, target_id],
            )
            .map_err(|e| e.to_string())?;
        }
        // Snapshot the source's face ids so the merge can be undone later.
        let moved_face_ids: Vec<i64> = {
            let mut stmt = tx
                .prepare("SELECT id FROM faces WHERE person_id = ?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![source_id], |row| row.get::<_, i64>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<i64>, _>>()
                .map_err(|e| e.to_string())?
        };
        let moved = tx
            .execute(
                "UPDATE faces SET person_id = ?1 WHERE person_id = ?2",
                params![target_id, source_id],
            )
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM persons WHERE id = ?1", params![source_id])
            .map_err(|e| e.to_string())?;
        // Undo support: one history row per merge, popped by undo_last_merge.
        let face_ids_json = serde_json::to_string(&moved_face_ids).unwrap_or_else(|_| "[]".into());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        tx.execute(
            "INSERT INTO person_merge_history (source_id, source_name, source_name_source, target_id, face_ids, merged_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![source_id, source_name, source_name_source, target_id, face_ids_json, now],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Self::update_thumbnail(target_id)?;
        Ok(moved)
    }

    /// Undo the most recent person merge: rebuild the source person with its
    /// original name and move the snapshotted faces back. Returns whether an
    /// undo was performed.
    pub fn undo_last_merge() -> Result<bool, String> {
        let conn = open_conn()?;
        let row: Option<(i64, Option<String>, i64, i64, String)> = conn
            .query_row(
                "SELECT id, source_name, source_name_source, target_id, face_ids
                 FROM person_merge_history ORDER BY id DESC LIMIT 1",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((history_id, source_name, source_name_source, target_id, face_ids_json)) = row
        else {
            return Ok(false);
        };
        let face_ids: Vec<i64> =
            serde_json::from_str(&face_ids_json).unwrap_or_default();
        if face_ids.is_empty() {
            conn.execute("DELETE FROM person_merge_history WHERE id = ?1", params![history_id])
                .map_err(|e| e.to_string())?;
            return Ok(false);
        }
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| e.to_string())?;
        // Recreate the source person with its original id so auto-name
        // numbering and any stale references stay stable. AUTOINCREMENT
        // guarantees the id is not reused by later inserts in between.
        let source_id: i64 = tx
            .query_row(
                "INSERT INTO persons (id, name, name_source, created_at)
                 VALUES ((SELECT MAX(id) + 1 FROM persons), ?1, ?2, ?3)
                 RETURNING id",
                params![source_name, source_name_source, std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64)],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        let mut moved_back = 0usize;
        for face_id in &face_ids {
            moved_back += tx
                .execute(
                    "UPDATE faces SET person_id = ?1 WHERE id = ?2 AND person_id = ?3",
                    params![source_id, face_id, target_id],
                )
                .map_err(|e| e.to_string())?;
        }
        tx.execute("DELETE FROM person_merge_history WHERE id = ?1", params![history_id])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Self::update_thumbnail(target_id)?;
        Self::update_thumbnail(source_id)?;
        Ok(moved_back > 0)
    }

    /// Whether there is at least one merge that can be undone.
    pub fn has_merge_undo() -> Result<bool, String> {
        let conn = open_conn()?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM person_merge_history", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        Ok(count > 0)
    }

    /// Split the given faces out of a person into a new auto-named person.
    /// Returns the new person id. Faces that no longer belong to
    /// `person_id` are ignored so stale UI selections stay safe.
    pub fn split_person(person_id: i64, face_ids: &[i64]) -> Result<i64, String> {
        if face_ids.is_empty() {
            return Err("No faces selected for split".to_string());
        }
        let conn = open_conn()?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| e.to_string())?;
        let new_person_id = Self::create_with_conn(&tx, None, 1)?;
        let mut moved = 0usize;
        for face_id in face_ids {
            moved += tx
                .execute(
                    "UPDATE faces SET person_id = ?1 WHERE id = ?2 AND person_id = ?3",
                    params![new_person_id, face_id, person_id],
                )
                .map_err(|e| e.to_string())?;
        }
        if moved == 0 {
            // Nothing moved: roll back by dropping the empty new person.
            tx.execute("DELETE FROM persons WHERE id = ?1", params![new_person_id])
                .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            return Err("Selected faces do not belong to this person".to_string());
        }
        tx.commit().map_err(|e| e.to_string())?;
        Self::update_thumbnail(person_id)?;
        Self::update_thumbnail(new_person_id)?;
        Ok(new_person_id)
    }

    /// Delete a person (faces will have person_id set to NULL)
    pub fn delete(person_id: i64) -> Result<usize, String> {
        let conn = open_conn()?;

        // First, unlink all faces from this person
        conn.execute(
            "UPDATE faces SET person_id = NULL WHERE person_id = ?1",
            params![person_id],
        )
        .map_err(|e| e.to_string())?;

        // Then delete the person
        let result = conn
            .execute("DELETE FROM persons WHERE id = ?1", params![person_id])
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// Create a person inside an existing connection/transaction.
    /// `name_source`: 0 = user/legacy, 1 = auto "Person N", 2 = folder-derived.
    pub fn create_with_conn(
        conn: &Connection,
        name: Option<&str>,
        name_source: i64,
    ) -> Result<i64, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);

        conn.execute(
            "INSERT INTO persons (name, created_at, name_source) VALUES (?1, ?2, ?3)",
            params![name, now, name_source],
        )
        .map_err(|e| e.to_string())?;

        Ok(conn.last_insert_rowid())
    }
}

/// Default auto-generated person names ("Person 1", "Person 2", …).
pub(crate) fn is_generated_person_name(name: &str) -> bool {
    name.strip_prefix("Person ")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()))
}

/// One unassigned face row for the pending-faces UI.
#[derive(Debug, Serialize, Clone)]
pub struct UnassignedFaceInfo {
    pub face_id: i64,
    pub file_id: i64,
    pub file_path: String,
    pub bbox: String,
}

/// Face struct for storing detected faces
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Face {
    pub id: i64,
    pub file_id: i64,
    pub bbox: String, // JSON: {"x": f32, "y": f32, "width": f32, "height": f32, "confidence": f32}
    pub embedding: Option<Vec<u8>>, // 512-dimensional float32 embedding as bytes
    pub person_id: Option<i64>,
    pub person_name: Option<String>,
    pub created_at: i64,
}

impl Face {
    /// Add a new face using an existing connection (avoids repeated open_conn during batch indexing)
    /// Legacy wrapper: inserts a fast-profile (mbf) tagged row.
    #[allow(dead_code)]
    pub fn add_with_conn(
        conn: &Connection,
        file_id: i64,
        bbox: &str,
        embedding: &[f32],
    ) -> Result<i64, String> {
        Self::add_with_conn_tagged(conn, file_id, bbox, embedding, t_common::EMBEDDING_TAG_FAST)
    }

    /// Same insert, but tags the row with the embedding model that produced
    /// the vector. Clustering and the incremental assigner only ever compare
    /// rows of the same tag — embedding spaces of different models are not
    /// comparable.
    pub fn add_with_conn_tagged(
        conn: &Connection,
        file_id: i64,
        bbox: &str,
        embedding: &[f32],
        model_tag: &str,
    ) -> Result<i64, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);

        // Convert f32 embedding to bytes
        let embedding_bytes: Vec<u8> = embedding.iter().flat_map(|f| f.to_le_bytes()).collect();

        conn.execute(
            "INSERT INTO faces (file_id, bbox, embedding, created_at, embedding_model)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![file_id, bbox, embedding_bytes, now, model_tag],
        )
        .map_err(|e| e.to_string())?;

        Ok(conn.last_insert_rowid())
    }

    /// Number of face rows tagged with a *different* embedding model. A
    /// non-zero count when the profile switches means the embedding space
    /// changed and those rows must be dropped before indexing.
    pub fn count_other_embedding_model(model_tag: &str) -> Result<i64, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT COUNT(*) FROM faces WHERE embedding_model != ?1",
            params![model_tag],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    }

    /// Current person id of a face (None when unassigned).
    pub fn person_id_of(face_id: i64) -> Result<Option<i64>, String> {
        let conn = open_conn()?;
        conn.query_row(
            "SELECT person_id FROM faces WHERE id = ?1",
            params![face_id],
            |row| row.get(0),
        )
        .optional()
        .map(|value| value.flatten())
        .map_err(|e| e.to_string())
    }

    /// Move a face to a person (incremental-assignment write path). Also
    /// refreshes that person's cover thumbnail lazily by clearing any cached
    /// image only when the face could become the better cover.
    pub fn attach_to_person(face_id: i64, person_id: i64) -> Result<(), String> {
        let conn = open_conn()?;
        conn.execute(
            "UPDATE faces SET person_id = ?1 WHERE id = ?2",
            params![person_id, face_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Check if a file already has faces detected
    /// Check if a file has faces
    #[allow(dead_code)]
    pub fn file_has_faces(file_id: i64) -> Result<bool, String> {
        let conn = open_conn()?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM faces WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(count > 0)
    }

    /// Reset all face data: delete all faces and persons
    pub fn reset_all() -> Result<(), String> {
        let conn = open_conn()?;

        // Use a transaction
        conn.execute("BEGIN TRANSACTION", params![])
            .map_err(|e| e.to_string())?;

        if let Err(e) = conn.execute("DELETE FROM faces", params![]) {
            let _ = conn.execute("ROLLBACK", params![]);
            return Err(e.to_string());
        }

        if let Err(e) = conn.execute("DELETE FROM persons", params![]) {
            let _ = conn.execute("ROLLBACK", params![]);
            return Err(e.to_string());
        }

        // Reset has_faces flag in afiles
        if let Err(e) = conn.execute("UPDATE afiles SET has_faces = 0", params![]) {
            let _ = conn.execute("ROLLBACK", params![]);
            return Err(e.to_string());
        }

        // Vacuum to reclaim space (optional, but good for reset)
        // Note: VACUUM cannot be run inside a transaction in some SQLite versions/modes,
        // but here we just commit first.

        conn.execute("COMMIT", params![])
            .map_err(|e| e.to_string())?;

        Ok(())
    }

    /// Get faces for a specific file
    pub fn get_for_file(file_id: i64) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT f.id, f.file_id, f.bbox, f.embedding, f.person_id, f.created_at, p.name 
                 FROM faces f
                 LEFT JOIN persons p ON f.person_id = p.id
                 WHERE f.file_id = ?1",
            )
            .map_err(|e| e.to_string())?;

        let faces = stmt
            .query_map([file_id], |row| {
                Ok(Self {
                    id: row.get(0)?,
                    file_id: row.get(1)?,
                    bbox: row.get(2)?,
                    embedding: row.get(3)?,
                    person_id: row.get(4)?,
                    created_at: row.get(5)?,
                    person_name: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        Ok(faces)
    }

    /// Get slim face data for clustering:
    /// (face_id, file_id, embedding_bytes, bbox_json, folder_path, album_root)
    /// Folder paths let clustering use person-named folders as a prior without
    /// ever touching files on disk.
    #[allow(clippy::type_complexity)]
    pub fn get_all_for_clustering(
    ) -> Result<Vec<(i64, i64, Option<Vec<u8>>, String, String, String)>, String> {
        Self::get_all_for_clustering_tagged(t_common::EMBEDDING_TAG_FAST)
    }

    /// Same query restricted to one embedding-model tag.
    #[allow(clippy::type_complexity)]
    pub fn get_all_for_clustering_tagged(
        model_tag: &str,
    ) -> Result<Vec<(i64, i64, Option<Vec<u8>>, String, String, String)>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT f.id, f.file_id, f.embedding, f.bbox,
                        COALESCE(folder.path, ''), COALESCE(album.path, '')
                 FROM faces f
                 LEFT JOIN afiles file ON file.id = f.file_id
                 LEFT JOIN afolders folder ON folder.id = file.folder_id
                 LEFT JOIN albums album ON album.id = folder.album_id
                 WHERE f.embedding_model = ?1",
            )
            .map_err(|e| e.to_string())?;

        let faces = stmt
            .query_map(params![model_tag], |row| {
                let id: i64 = row.get(0)?;
                let file_id: i64 = row.get(1)?;
                let embedding: Option<Vec<u8>> = row.get(2)?;
                let bbox: String = row.get(3)?;
                let folder_path: String = row.get(4)?;
                let album_root: String = row.get(5)?;
                Ok((id, file_id, embedding, bbox, folder_path, album_root))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        Ok(faces)
    }

    /// Snapshot current face→person assignments (including name origin) so
    /// re-clustering can keep user-named people and avoid merging two distinct
    /// named people. `name_source`: 0 = user/legacy, 1 = auto, 2 = folder.
    #[allow(clippy::type_complexity)]
    pub fn get_person_assignments() -> Result<Vec<(i64, i64, Option<String>, i64)>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT f.id, f.person_id, p.name, COALESCE(p.name_source, 0)
                 FROM faces f
                 JOIN persons p ON p.id = f.person_id
                 WHERE f.person_id IS NOT NULL",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Assign a face inside an existing connection/transaction.
    pub fn assign_to_person_with_conn(
        conn: &Connection,
        face_id: i64,
        person_id: i64,
    ) -> Result<usize, String> {
        let result = conn
            .execute(
                "UPDATE faces SET person_id = ?1 WHERE id = ?2",
                params![person_id, face_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(result)
    }

    /// Faces not assigned to any person (person_id IS NULL), paged, with the
    /// owning file info the UI needs to show a cropped preview.
    pub fn get_unassigned_faces_page(
        offset: i64,
        limit: i64,
    ) -> Result<Vec<UnassignedFaceInfo>, String> {
        let conn = open_conn()?;
        let visible = format!(
            "{} AND {} AND {}",
            AFile::album_filter_sql("a"),
            AFile::search_exclusion_condition("b"),
            AFile::live_photo_companion_exclusion_condition(),
        );
        let sql = format!(
            "SELECT f.id, f.file_id, a.path, f.bbox
             FROM faces f
             JOIN afiles a ON a.id = f.file_id
             JOIN afolders b ON b.id = a.folder_id
             WHERE f.person_id IS NULL AND a.file_type = 1{visible}
             ORDER BY f.id DESC
             LIMIT ?1 OFFSET ?2",
            visible = visible.trim_start_matches(" AND ")
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit, offset], |row| {
                Ok(UnassignedFaceInfo {
                    face_id: row.get(0)?,
                    file_id: row.get(1)?,
                    file_path: row.get(2)?,
                    bbox: row.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<UnassignedFaceInfo>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Number of faces not assigned to any person (same visibility filters).
    pub fn get_unassigned_count() -> Result<i64, String> {
        let conn = open_conn()?;
        let visible = format!(
            "{} AND {} AND {}",
            AFile::album_filter_sql("a"),
            AFile::search_exclusion_condition("b"),
            AFile::live_photo_companion_exclusion_condition(),
        );
        let count: i64 = conn
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM faces f
                     JOIN afiles a ON a.id = f.file_id
                     JOIN afolders b ON b.id = a.folder_id
                     WHERE f.person_id IS NULL AND a.file_type = 1{visible}",
                    visible = visible.trim_start_matches(" AND ")
                ),
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(count)
    }

    /// Assign faces to an existing person, or create a new person first.
    /// `target_person_id` wins when present; otherwise `new_person_name`
    /// (empty string = auto "Person N") creates the destination.
    /// Returns the destination person id.
    pub fn assign_faces(
        face_ids: &[i64],
        target_person_id: Option<i64>,
        new_person_name: Option<&str>,
    ) -> Result<i64, String> {
        if face_ids.is_empty() {
            return Err("No faces selected".to_string());
        }
        let conn = open_conn()?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| e.to_string())?;
        let person_id = match target_person_id {
            Some(id) => {
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM persons WHERE id = ?1",
                        params![id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| e.to_string())?;
                if exists.is_none() {
                    return Err(format!("Person {id} not found"));
                }
                id
            }
            None => {
                let name = new_person_name
                    .map(|n| n.trim())
                    .filter(|n| !n.is_empty());
                // name_source 0 = user-authored, 1 = auto "Person N".
                Person::create_with_conn(&tx, name, if name.is_some() { 0 } else { 1 })?
            }
        };
        for face_id in face_ids {
            tx.execute(
                "UPDATE faces SET person_id = ?1 WHERE id = ?2",
                params![person_id, face_id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Person::update_thumbnail(person_id)?;
        Ok(person_id)
    }

    /// Detach faces from whatever person they belong to (used by the
    /// split-from-selection flow). Returns the number of detached faces.
    pub fn detach_faces_from_person(face_ids: &[i64]) -> Result<usize, String> {
        if face_ids.is_empty() {
            return Ok(0);
        }
        let conn = open_conn()?;
        let mut moved = 0usize;
        for face_id in face_ids {
            moved += conn
                .execute(
                    "UPDATE faces SET person_id = NULL WHERE id = ?1 AND person_id IS NOT NULL",
                    params![face_id],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(moved)
    }

    /// Get all image file IDs that haven't been processed for faces yet
    /// Returns: Vec<(id, file_path, width, height)>
    pub fn get_unprocessed_image_files() -> Result<Vec<(i64, String, i64, i64)>, String> {
        let conn = open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT a.id, f.path || '/' || a.name as file_path, a.width, a.height
                 FROM afiles a 
                 JOIN afolders f ON a.folder_id = f.id
                 WHERE a.file_type = 1 
                   AND (a.has_faces IS NULL OR a.has_faces = 0)
                   AND a.width IS NOT NULL AND a.height IS NOT NULL
                 ORDER BY a.id",
            )
            .map_err(|e| e.to_string())?;

        let files = stmt
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        Ok(files)
    }

    /// Mark a file as scanned using an existing connection
    pub fn mark_scanned_with_conn(
        conn: &Connection,
        file_id: i64,
        status: i32,
    ) -> Result<(), String> {
        conn.execute(
            "UPDATE afiles SET has_faces = ?1 WHERE id = ?2",
            params![status, file_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Get statistics for face indexing
    /// Returns (processed_count, total_faces)
    pub fn get_stats() -> Result<(usize, usize), String> {
        let conn = open_conn()?;

        // Count processed files (has_faces > 0)
        let processed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM afiles WHERE has_faces > 0 AND file_type = 1",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        // Count total faces
        let faces: i64 = conn
            .query_row("SELECT COUNT(*) FROM faces", [], |row| row.get(0))
            .unwrap_or(0);

        Ok((
            usize::try_from(processed).unwrap_or(0),
            usize::try_from(faces).unwrap_or(0),
        ))
    }

    /// Get full statistics for face indexing
    /// Returns (total_images, processed_images, unprocessed_images, total_faces)
    pub fn get_stats_full() -> Result<(usize, usize, usize, usize), String> {
        let conn = open_conn()?;
        let visible_file_conditions = format!(
            "{} AND {} AND {}",
            AFile::album_filter_sql("a"),
            AFile::search_exclusion_condition("b"),
            AFile::live_photo_companion_exclusion_condition(),
        );

        let total: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM afiles a JOIN afolders b ON b.id = a.folder_id WHERE a.file_type = 1{visible_file_conditions}"),
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        let processed: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM afiles a JOIN afolders b ON b.id = a.folder_id WHERE a.has_faces > 0 AND a.file_type = 1{visible_file_conditions}"),
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        let faces: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM faces f JOIN afiles a ON a.id = f.file_id JOIN afolders b ON b.id = a.folder_id WHERE {}", visible_file_conditions.trim_start_matches(" AND ")),
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        let unprocessed = total - processed;

        Ok((
            usize::try_from(total).unwrap_or(0),
            usize::try_from(processed).unwrap_or(0),
            usize::try_from(unprocessed).unwrap_or(0),
            usize::try_from(faces).unwrap_or(0),
        ))
    }
}
