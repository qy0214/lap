//! Read-only catalog queries, split out of `t_sqlite` (audit item M6).
//!
//! These are the builders the browser asks for on every navigation: list ids,
//! group rows, counts, timelines and positions, plus the camera/lens/location
//! facets. They only ever run `SELECT`, so they can be read and reviewed
//! without the write paths in `t_sqlite`. Bodies are moved verbatim; the
//! private helpers they share with `t_sqlite` stay there and are `pub(crate)`.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use rusqlite::{params, OptionalExtension, ToSql};
use serde::{Deserialize, Serialize};

use crate::t_sqlite::{
    open_conn, subtree_like_pattern, AFile, ATimeLine, QueryGroup, QueryParams, SmartQueryParams,
};

/// Which predicates a scoped search builder should emit. `FolderOnly` and
/// `FileOnly` remain for the legacy builder used as the equivalence oracle.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchScope {
    /// Legacy combined file + folder query.
    Full,
    /// Folder-level visibility/path predicates, evaluated once over `afolders`.
    FolderOnly,
    /// Per-file metadata/filter predicates.
    FileOnly,
}

impl SearchScope {
    fn includes_file(self) -> bool {
        matches!(self, Self::Full | Self::FileOnly)
    }

    fn includes_folder(self) -> bool {
        matches!(self, Self::Full | Self::FolderOnly)
    }

    fn includes_album_filter(self) -> bool {
        matches!(self, Self::Full)
    }

    fn includes_search_exclusion(self) -> bool {
        matches!(self, Self::Full | Self::FolderOnly)
    }
}

/// One timeline bucket row: (year, month, day, file count).
type TimelineDayCount = (Option<i32>, Option<i32>, Option<i32>, i64);

impl AFile {
    /// Exclude files whose folder path is the excluded folder itself or one of its children.
    /// The caller must pass the alias for the file's joined afolders row.
    pub(crate) fn search_exclusion_condition(folder_alias: &str) -> String {
        let sep = std::path::MAIN_SEPARATOR_STR.replace('\'', "''");
        format!(
            "(CASE
                WHEN NOT EXISTS (
                    SELECT 1 FROM afolders
                    WHERE is_excluded_from_search = 1
                )
                THEN 1
                ELSE NOT EXISTS (
                    SELECT 1 FROM afolders xf
                    WHERE xf.is_excluded_from_search = 1
                    AND xf.album_id = {folder_alias}.album_id
                    AND (
                        {folder_alias}.path = xf.path
                        OR instr({folder_alias}.path, xf.path || '{sep}') = 1
                    )
                )
            END)"
        )
    }

    pub(crate) fn build_base_query() -> String {
        format!(
            "SELECT a.id, a.folder_id,
                a.name, a.name_pinyin, a.size, a.file_type, a.format_label, a.created_at, a.modified_at, a.inode, a.taken_date,
                a.width, a.height, a.duration, a.icc_profile, a.color_space, a.bit_depth,
                a.is_favorite, a.rating, a.culling_flag, a.rotate, a.comments, a.has_tags, a.has_faces,
                a.e_make, a.e_model, a.e_lens_make, a.e_lens_model,
                a.e_date_time, a.e_exposure_bias, a.e_exposure_time, a.e_f_number, a.e_focal_length, a.e_iso_speed, a.e_flash, a.e_orientation,
                a.e_title, a.e_headline, a.e_description, a.e_artist, a.e_copyright,
                a.e_software,
                a.gps_latitude, a.gps_longitude, a.gps_altitude,
                a.geo_name, a.geo_admin1, a.geo_admin2, a.geo_cc,
                b.path,
                c.id AS album_id,
                c.name AS album_name,
                EXISTS(SELECT 1 FROM athumbs t WHERE t.file_id = a.id) AS has_thumbnail,
                EXISTS(SELECT 1 FROM acollections_files cf WHERE cf.file_id = a.id) AS has_collections,
                CASE WHEN a.embeds IS NOT NULL THEN 1 ELSE 0 END AS has_embedding,
                a.last_scan_time,
                a.content_identifier,
                a.media_subtype,
                a.live_photo_video_id,
                lpf.path AS live_photo_video_folder,
                {} AS album_visible,
                a.motion_photo_offset,
                a.cloud_only,
                a.metadata_pending,
                COALESCE(lpv.size, 0),
                lpv.name AS live_photo_video_name,
                a.e_sublocation,
                a.e_city,
                a.e_state,
                a.e_country,
                a.e_country_code
            FROM afiles a
            LEFT JOIN afolders b ON a.folder_id = b.id
            LEFT JOIN albums c ON b.album_id = c.id
            LEFT JOIN afiles lpv ON a.live_photo_video_id = lpv.id
            LEFT JOIN afolders lpf ON lpv.folder_id = lpf.id",
            Self::album_joined_filter_predicate("a", "b", "c")
        )
    }

    /// See [`crate::t_sqlite_paging::defer_page_join`].
    pub(crate) fn defer_page_join(sql: &str) -> Option<String> {
        crate::t_sqlite_paging::defer_page_join(sql)
    }

    pub fn get_collection_count_and_sum(
        collection_id: i64,
        params: &QueryParams,
    ) -> Result<(i64, i64), String> {
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let where_clause = Self::append_condition(where_clause, "cf.collection_id = ?");
        let collection_join = " INNER JOIN acollections_files cf ON a.id = cf.file_id";

        let sql = if params.person_id > 0 {
            format!(
                "SELECT COUNT(*), SUM(size) FROM (SELECT a.id, {item_size} AS size FROM afiles a
                LEFT JOIN afolders b ON a.folder_id = b.id
                LEFT JOIN albums c ON b.album_id = c.id
                {}{}{} GROUP BY a.id)",
                collection_join, joins, where_clause,
                item_size = Self::ITEM_SIZE_SQL
            )
        } else {
            format!(
                "{}{}{}{}",
                Self::build_count_query(),
                collection_join,
                joins,
                where_clause
            )
        };

        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&collection_id);
        Self::query_count_and_sum(&sql, &final_params)
    }

    pub(crate) fn query_collection_groups(
        collection_id: i64,
        params: &QueryParams,
    ) -> Result<Vec<QueryGroup>, String> {
        let Some((group_id_expr, sort_expr)) =
            Self::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Ok(Vec::new());
        };
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let where_clause = Self::append_condition(where_clause, "cf.collection_id = ?");
        let sql = format!(
            "SELECT group_id, group_id AS label, COUNT(*), COALESCE(SUM(size), 0)
             FROM (
                SELECT DISTINCT a.id, {item_size} AS size, {group_id_expr} AS group_id, {sort_expr} AS group_sort
                FROM afiles a
                LEFT JOIN afolders b ON a.folder_id = b.id
                LEFT JOIN albums c ON b.album_id = c.id
                INNER JOIN acollections_files cf ON a.id = cf.file_id
                {joins}{where_clause}
             )
             GROUP BY group_id
             ORDER BY {}",
            Self::group_order_clause(params),
            item_size = Self::ITEM_SIZE_SQL
        );
        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&collection_id);
        let conn = open_conn()?;
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(&final_params[..], |row| {
                Ok(QueryGroup {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    count: row.get(2)?,
                    size: row.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut groups = Vec::new();
        for group in rows {
            groups.push(group.map_err(|e| e.to_string())?);
        }
        Ok(groups)
    }

    pub fn get_collection_group_file_ids(
        collection_id: i64,
        params: &QueryParams,
        group_id: &str,
    ) -> Result<Vec<i64>, String> {
        let Some((group_id_expr, _)) =
            Self::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Ok(Vec::new());
        };
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let where_clause = Self::append_condition(where_clause, "cf.collection_id = ?");
        let query = format!(
            "SELECT a.id
             FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             INNER JOIN acollections_files cf ON a.id = cf.file_id
             {joins}{where_clause} AND {group_id_expr} = ?
             GROUP BY a.id
             ORDER BY {}",
            Self::build_order_clause(params)
        );
        let group_id = group_id.to_string();
        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&collection_id);
        final_params.push(&group_id);
        Self::query_file_ids(&query, &final_params)
    }

    pub fn get_collection_query_file_ids(
        collection_id: i64,
        params: &QueryParams,
    ) -> Result<Vec<i64>, String> {
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let where_clause = Self::append_condition(where_clause, "cf.collection_id = ?");
        let query = format!(
            "SELECT a.id
             FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             INNER JOIN acollections_files cf ON a.id = cf.file_id
             {joins}{where_clause}
             GROUP BY a.id
             ORDER BY {}",
            Self::build_order_clause(params)
        );
        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&collection_id);
        Self::query_file_ids(&query, &final_params)
    }

    pub(crate) fn build_search_query_parts(params: &QueryParams) -> (String, String, Vec<Box<dyn ToSql>>) {
        Self::build_search_query_parts_with_index(params, Self::search_index_available())
    }

    /// Build the search clause with an explicit FTS availability flag so callers
    /// (and tests) do not depend on the ambient catalog profile's schema state.
    pub(crate) fn build_search_query_parts_with_index(
        params: &QueryParams,
        search_index: bool,
    ) -> (String, String, Vec<Box<dyn ToSql>>) {
        // Round2 Task 2: bulk queries evaluate folder visibility through the
        // derived-table join (per-folder) instead of per-file subqueries.
        // Equivalence is locked by visibility_equivalence_tests.
        let (joins, conditions, sql_params) =
            Self::build_scoped_search_parts_visibility(params, search_index, SearchScope::Full);
        let joins_clause = if !joins.is_empty() {
            format!(" {}", joins.join(" "))
        } else {
            String::new()
        };
        let where_clause = if !conditions.is_empty() {
            format!(" WHERE {}", conditions.join(" AND "))
        } else {
            String::new()
        };
        (joins_clause, where_clause, sql_params)
    }

    /// Build only the requested slice of the search conditions. Folder-scoped
    /// group queries evaluate folder-only predicates once over `afolders` and
    /// keep the per-file predicates in the aggregation query, while preserving
    /// the exact predicate semantics of the legacy combined builder.
    ///
    /// Visibility as a derived-table join (round2 Task 2).
    ///
    /// The album scan predicate mixes folder-level checks (the album exists,
    /// the folder is not in the album's excluded_folders list) with file-level
    /// checks (media type and the small-image filter). The derived table below
    /// evaluates the folder-level parts once per folder — they only read
    /// folder columns, so per-folder evaluation equals the previous per-file
    /// correlated subqueries — and carries the owning album's
    /// `file_types` / `small_image_filter` columns so the file-level media
    /// predicate can be recombined through `vf`.
    ///
    /// A derived join was chosen over a WITH prefix on purpose: the statement
    /// stays a plain SELECT, so [`crate::t_sqlite_paging::defer_page_join`]
    /// keeps working unchanged. The subquery carries `LIMIT -1` to stop the
    /// planner flattening it back into per-row expressions (see
    /// [`crate::t_sqlite_paging::visibility_folder_subquery`]).
    pub(crate) fn visibility_folder_join() -> String {
        crate::t_sqlite_paging::visibility_folder_join()
    }

    /// Scope-wide visibility predicates that only depend on the visibility
    /// join, not on `QueryParams`. Used by the library-wide counts query,
    /// which has no user filter at all.
    pub(crate) fn visibility_core_conditions(scope: SearchScope) -> Vec<String> {
        let mut conditions: Vec<String> = Vec::new();
        if scope.includes_file() {
            if let Some(condition) = Self::visibility_live_photo_companion_condition() {
                conditions.push(condition);
            }
        }

        if scope.includes_album_filter() {
            conditions.push(format!(
                "vf.album_exists = 1 AND vf.folder_allowed = 1 AND {media}",
                media = Self::album_media_predicate("a", "vf"),
            ));
        }

        if scope.includes_search_exclusion() {
            conditions.push("vf.search_ok = 1".to_string());
        }
        conditions
    }

    const LIVE_PHOTO_COMPANION_INLINE_LIMIT: usize = 128;

    fn live_photo_companion_subquery_condition() -> String {
        format!(
            "a.id NOT IN (
                SELECT a.live_photo_video_id
                FROM afiles a
                {folder_join}
                WHERE a.live_photo_video_id IS NOT NULL
                  AND vf.album_exists = 1
                  AND vf.folder_allowed = 1
                  AND {media}
            )",
            folder_join = Self::visibility_folder_join(),
            media = Self::album_media_predicate("a", "vf"),
        )
    }

    /// Companion ids excluded by the visibility rule: the visible paired
    /// `live_photo_video_id` values. The set only depends on catalog state, so
    /// it is cached per `(db_key, revision)`; small sets are inlined as a
    /// literal NOT IN list instead of re-running the join per query. Large
    /// sets fall back to the uncorrelated NOT IN subquery.
    pub(crate) fn visibility_live_photo_companion_condition() -> Option<String> {
        let db_key = crate::t_sqlite::catalog_db_key();
        let revision = crate::t_sqlite::catalog_revision();
        let ids = match crate::t_sqlite::cached_live_companions_at(&db_key, revision) {
            Some(ids) => ids,
            None => {
                let query = format!(
                    "SELECT DISTINCT a.live_photo_video_id
                     FROM afiles a
                     {folder_join}
                     WHERE a.live_photo_video_id IS NOT NULL
                       AND vf.album_exists = 1
                       AND vf.folder_allowed = 1
                       AND {media}",
                    folder_join = Self::visibility_folder_join(),
                    media = Self::album_media_predicate("a", "vf"),
                );
                let Ok(conn) = open_conn() else {
                    return Some(Self::live_photo_companion_subquery_condition());
                };
                let collected = conn
                    .prepare(&query)
                    .and_then(|mut stmt| {
                        let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
                        rows.collect::<Result<Vec<_>, _>>()
                    });
                let Ok(ids) = collected else {
                    return Some(Self::live_photo_companion_subquery_condition());
                };
                let ids = Arc::new(ids);
                crate::t_sqlite::store_live_companions_at(&db_key, revision, ids.clone());
                ids
            }
        };
        if ids.is_empty() {
            return None;
        }
        if ids.len() <= Self::LIVE_PHOTO_COMPANION_INLINE_LIMIT {
            let list = ids
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            return Some(format!("a.id NOT IN ({list})"));
        }
        Some(Self::live_photo_companion_subquery_condition())
    }

    /// File-level conditions that recombine the visibility pieces for one
    /// scope. Companion exclusion uses the same derived folder table inside
    /// its NOT IN, so primaries that pass the album scan predicate mark their
    /// live-photo video files exactly like the legacy rule did.
    pub(crate) fn build_visibility_conditions(
        params: &QueryParams,
        scope: SearchScope,
    ) -> (Vec<String>, Vec<Box<dyn ToSql>>) {
        let mut conditions = Self::visibility_core_conditions(scope);
        let mut sql_params: Vec<Box<dyn ToSql>> = Vec::new();

        if scope.includes_folder() && !params.search_all_subfolders.is_empty() {
            conditions.push("(vf.path = ? OR vf.path LIKE ? ESCAPE '\\')".to_string());
            sql_params.push(Box::new(params.search_all_subfolders.clone()));
            sql_params.push(Box::new(subtree_like_pattern(&params.search_all_subfolders)));
        }

        if scope.includes_folder() && !params.search_folder.is_empty() {
            conditions.push("(vf.path = ?)".to_string());
            sql_params.push(Box::new(params.search_folder.clone()));
        }

        (conditions, sql_params)
    }

    /// Scoped conditions composed from the visibility derived join: the same
    /// tuple shape as [`Self::build_scoped_search_parts`], with the folder-
    /// level subqueries replaced by the per-folder derived table.
    pub(crate) fn build_scoped_search_parts_visibility(
        params: &QueryParams,
        search_index: bool,
        scope: SearchScope,
    ) -> (Vec<String>, Vec<String>, Vec<Box<dyn ToSql>>) {
        let mut joins = vec![Self::visibility_folder_join()];
        let mut conditions: Vec<String> = Vec::new();
        let (visibility_conditions, mut sql_params) =
            Self::build_visibility_conditions(params, scope);
        conditions.extend(visibility_conditions);

        let include_file = scope.includes_file();
        let (file_joins, file_conditions, file_params) =
            Self::build_file_level_conditions(params, search_index, include_file);
        joins.extend(file_joins);
        conditions.extend(file_conditions);
        sql_params.extend(file_params);

        (joins, conditions, sql_params)
    }

    /// Conditions that only read `a.*` columns (plus their own private sub-
    /// queries) and the optional `faces` join: text search, media kind,
    /// dates, gear, location, GPS, favourite/rating/culling, tags, person
    /// and scene. Shared by the legacy scoped builder and the visibility
    /// builder so the two paths cannot drift.
    pub(crate) fn build_file_level_conditions(
        params: &QueryParams,
        search_index: bool,
        include_file: bool,
    ) -> (Vec<String>, Vec<String>, Vec<Box<dyn ToSql>>) {
        let mut joins = Vec::new();
        let mut conditions: Vec<String> = Vec::new();
        let mut sql_params: Vec<Box<dyn ToSql>> = Vec::new();
        let _ = search_index;
        let _ = include_file;

        if include_file && !params.search_file_name.is_empty() {
            let columns = [
                "a.name",
                "a.comments",
                "a.e_title",
                "a.e_headline",
                "a.e_artist",
                "a.e_copyright",
                "a.e_software",
                "a.e_sublocation",
                "a.e_city",
                "a.e_state",
                "a.e_country",
                "a.e_country_code",
            ];
            // The trigram FTS index answers substring queries from an index. The
            // LIKE predicates stay as the fallback for catalogs that have not
            // been migrated yet and for 1-2 character queries, which a trigram
            // index cannot match.
            if params.search_file_name.chars().count() >= 3 && search_index {
                conditions.push(
                    "a.id IN (SELECT rowid FROM afiles_fts WHERE afiles_fts MATCH ?)".to_string(),
                );
                let quoted = format!("\"{}\"", params.search_file_name.replace('"', "\"\""));
                sql_params.push(Box::new(quoted));
            } else {
                let matches = columns.map(|column| format!("{column} LIKE ? COLLATE NOCASE"));
                conditions.push(format!("({})", matches.join(" OR ")));
                let pattern = format!("%{}%", params.search_file_name);
                for _ in columns {
                    sql_params.push(Box::new(pattern.clone()));
                }
            }
        }

        if include_file {
            if let Some(condition) = Self::build_browser_file_type_condition(params.search_file_type) {
                conditions.push(condition);
            }
        }

        if include_file {
        if params.added_since > 0 {
            conditions.push("a.added_at >= ?".to_string());
            sql_params.push(Box::new(params.added_since));
        }

        if params.start_date > 0 && params.end_date > 0 {
            let date_col = match params.calendar_sort / 2 {
                0 => "a.taken_date",
                1 => "a.created_at",
                2 => "a.modified_at",
                _ => "a.taken_date",
            };
            conditions.push(format!("{date_col} >= ? AND {date_col} < ?"));
            sql_params.push(Box::new(params.start_date));
            sql_params.push(Box::new(params.end_date));
        } else if params.start_date == -1 && params.end_date == -1 {
            // "On This Day" feature: find all photos taken on the same month and day as today
            let now = chrono::Local::now();
            let today_month_day = now.format("%m-%d").to_string();
            conditions
                .push("strftime('%m-%d', a.taken_date, 'unixepoch', 'localtime') = ?".to_string());
            sql_params.push(Box::new(today_month_day));
        }

        if !params.make.is_empty() {
            conditions.push("UPPER(a.e_make) = UPPER(?)".to_string());
            sql_params.push(Box::new(params.make.clone()));
            if !params.model.is_empty() {
                conditions.push("a.e_model = ?".to_string());
                sql_params.push(Box::new(params.model.clone()));
            }
        }

        if !params.lens_make.is_empty() {
            conditions.push("UPPER(a.e_lens_make) = UPPER(?)".to_string());
            sql_params.push(Box::new(params.lens_make.clone()));
            if !params.lens_model.is_empty() {
                conditions.push("a.e_lens_model = ?".to_string());
                sql_params.push(Box::new(params.lens_model.clone()));
            }
        }

        if let Some(cc) = &params.location_cc {
            conditions.push("COALESCE(a.geo_cc, '') = ?".to_string());
            sql_params.push(Box::new(cc.clone()));
            // Match the sidebar's location-bearing records for unknown countries.
            if cc.is_empty() {
                conditions.push("(COALESCE(a.geo_admin1, '') <> '' OR COALESCE(a.geo_name, '') <> '')".to_string());
            }
        }

        if params.location_depth >= 2 || !params.location_admin1.is_empty() {
            conditions.push("COALESCE(a.geo_admin1, '') = ?".to_string());
            sql_params.push(Box::new(params.location_admin1.clone()));
            if params.location_depth >= 3 || !params.location_name.is_empty() {
                conditions.push("COALESCE(a.geo_name, '') = ?".to_string());
                sql_params.push(Box::new(params.location_name.clone()));
            }
        }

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
                // map view crosses the antimeridian (e.g. min=170, max=-170)
                conditions.push("(a.gps_longitude >= ? OR a.gps_longitude <= ?)".to_string());
                sql_params.push(Box::new(min_lon));
                sql_params.push(Box::new(max_lon));
            }
        }

        Self::append_browser_filters(&params.browser_filters, &mut conditions);
        if params.is_favorite {
            conditions.push("a.is_favorite = 1".to_string());
        }

        if params.rating == -2 {
            conditions.push("a.rating > 0".to_string());
        } else if params.rating == 0 {
            conditions.push("(a.rating = 0 OR a.rating IS NULL)".to_string());
        } else if params.rating > 0 {
            conditions.push("a.rating = ?".to_string());
            sql_params.push(Box::new(params.rating));
        }

        if (0..=2).contains(&params.culling_flag) {
            conditions.push("COALESCE(a.culling_flag, 0) = ?".to_string());
            sql_params.push(Box::new(params.culling_flag));
        }

        const TAG_SUBTREE_MATCH: &str = "EXISTS (WITH RECURSIVE descendants(id) AS (SELECT id FROM atags WHERE id=? UNION ALL SELECT t.id FROM atags t JOIN descendants d ON t.parent_id=d.id) SELECT 1 FROM afile_tags ft JOIN descendants d ON d.id=ft.tag_id WHERE ft.file_id=a.id)";
        if let Some(filter) = &params.tag_filter {
            let ids: std::collections::BTreeSet<i64> = filter.ids.iter().copied().filter(|id| *id > 0).collect();
            if ids.is_empty() {
                conditions.push("0".to_string());
            } else {
                let parts: Vec<&str> = ids.iter().map(|id| {
                    sql_params.push(Box::new(*id));
                    TAG_SUBTREE_MATCH
                }).collect();
                conditions.push(format!("({})", parts.join(if filter.any { " OR " } else { " AND " })));
            }
        } else if params.tag_id > 0 {
            conditions.push(TAG_SUBTREE_MATCH.to_string());
            sql_params.push(Box::new(params.tag_id));
        }


        if params.person_id > 0 {
            joins.push("INNER JOIN faces f ON a.id = f.file_id".to_string());
            conditions.push("f.person_id = ?".to_string());
            sql_params.push(Box::new(params.person_id));
        }

        if params.scene_id > 0 {
            // Scene membership lives in `scene_members`: a photo can belong
            // to several scenes at once (multi-label scene classification).
            conditions.push(
                "EXISTS (SELECT 1 FROM scene_members m WHERE m.file_id = a.id AND m.scene_id = ?)"
                    .to_string(),
            );
            sql_params.push(Box::new(params.scene_id));
        }
        }


        (joins, conditions, sql_params)
    }

    #[cfg(test)]
    pub(crate) fn build_scoped_search_parts(
        params: &QueryParams,
        search_index: bool,
        scope: SearchScope,
        folder_alias: &str,
    ) -> (Vec<String>, Vec<String>, Vec<Box<dyn ToSql>>) {
        let mut joins = Vec::new();
        let mut conditions: Vec<String> = Vec::new();
        let mut sql_params: Vec<Box<dyn ToSql>> = Vec::new();
        let include_file = scope.includes_file();
        let include_folder = scope.includes_folder();

        if include_file {
            conditions.push(Self::live_photo_companion_exclusion_condition());
        }

        let (file_joins, file_conditions, file_sql_params) =
            Self::build_file_level_conditions(params, search_index, include_file);
        joins.extend(file_joins);
        conditions.extend(file_conditions);
        sql_params.extend(file_sql_params);

        if scope.includes_album_filter() {
            Self::append_album_filter(&mut conditions);
        }

        if include_folder && !params.search_all_subfolders.is_empty() {
            conditions.push(format!(
                "({folder_alias}.path = ? OR {folder_alias}.path LIKE ? ESCAPE '\\')"
            ));
            sql_params.push(Box::new(params.search_all_subfolders.clone()));
            sql_params.push(Box::new(subtree_like_pattern(&params.search_all_subfolders)));
        }

        if include_folder && !params.search_folder.is_empty() {
            conditions.push(format!("({folder_alias}.path = ?)"));
            sql_params.push(Box::new(params.search_folder.clone()));
        }

        if scope.includes_search_exclusion() {
            conditions.push(Self::search_exclusion_condition(folder_alias));
        }

        (joins, conditions, sql_params)
    }

    /// One canonical cache-key builder for count, timeline, overview and
    /// ordered-id caches so a future parameter change cannot make one cache
    /// domain drift from the others.
    fn query_params_cache_key(params: &QueryParams) -> String {
        serde_json::to_string(params).unwrap_or_default()
    }

    fn smart_query_params_cache_key(params: &SmartQueryParams) -> String {
        format!("smart|{}", serde_json::to_string(params).unwrap_or_default())
    }

    #[allow(dead_code)]
    pub fn get_query_count_and_sum(params: &QueryParams) -> Result<(i64, i64), String> {
        Ok(Self::get_query_count_and_sum_cancellable(params, None)?.unwrap_or((0, 0)))
    }

    /// Cancellable form of [`Self::get_query_count_and_sum`]. The aggregate is
    /// a single SQL statement, so the flag is checked before and after it;
    /// `Ok(None)` means cancelled.
    pub fn get_query_count_and_sum_cancellable(
        params: &QueryParams,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Option<(i64, i64)>, String> {
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        let db_key = crate::t_sqlite::catalog_db_key();
        let revision = crate::t_sqlite::catalog_revision();
        let cache_key = Self::query_params_cache_key(params);
        if let Some(value) =
            crate::t_sqlite::cached_query_count_at(&db_key, revision, &cache_key)
        {
            return Ok(Some(value));
        }
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);

        let sql = if params.person_id > 0 {
            // Use subquery with GROUP BY to handle potential duplicate rows when joining faces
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
        let value = Self::query_count_and_sum(&sql, &final_params)?;
        crate::t_sqlite::store_query_count_at(&db_key, revision, cache_key, value);
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        Ok(Some(value))
    }

    pub(crate) fn query_groups(params: &QueryParams) -> Result<Vec<QueryGroup>, String> {
        crate::t_sqlite::group_queries::cached_query_groups(params)
    }

    pub fn get_group_file_ids(params: &QueryParams, group_id: &str) -> Result<Vec<i64>, String> {
        let conn = open_conn()?;
        crate::t_sqlite::group_queries::grouped_file_ids_on(&conn, params, group_id)
    }

    /// Resolve a file's index in the flattened grouped result without loading
    /// the ID list for every preceding group.
    #[allow(dead_code)]
    pub fn get_grouped_file_position(
        params: &QueryParams,
        file_id: i64,
    ) -> Result<Option<i64>, String> {
        Ok(Self::get_grouped_file_position_cancellable(params, file_id, None)?.flatten())
    }

    /// Cancellable form of [`Self::get_grouped_file_position`]: the outer
    /// `None` means cancelled, `Some(None)` means the file is not in the query.
    pub fn get_grouped_file_position_cancellable(
        params: &QueryParams,
        file_id: i64,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Option<Option<i64>>, String> {
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        if file_id <= 0 {
            return Ok(Some(None));
        }
        let Some((group_id_expr, _)) =
            Self::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Ok(Some(None));
        };

        let (joins, where_clause, mut sql_params) = Self::build_search_query_parts(params);
        let mut query = format!(
            "SELECT {group_id_expr}
             FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             {joins}{where_clause}"
        );
        if where_clause.is_empty() {
            query.push_str(" WHERE a.id = ?");
        } else {
            query.push_str(" AND a.id = ?");
        }
        sql_params.push(Box::new(file_id));

        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let conn = open_conn()?;
        let group_id = conn
            .query_row(&query, &final_params[..], |row| row.get::<_, String>(0))
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(group_id) = group_id else {
            return Ok(Some(None));
        };
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }

        let groups = Self::query_groups(params)?;
        let Some(group_index) = groups.iter().position(|group| group.id == group_id) else {
            return Ok(Some(None));
        };
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        let preceding_count = groups[..group_index]
            .iter()
            .map(|group| group.count)
            .sum::<i64>();
        let group_file_ids = Self::get_group_file_ids(params, &group_id)?;
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        Ok(Some(group_file_ids
            .iter()
            .position(|id| *id == file_id)
            .map(|index| preceding_count + index as i64)))
    }

    #[allow(dead_code)]
    pub fn get_query_file_ids(params: &QueryParams) -> Result<Vec<i64>, String> {
        Ok(Self::get_query_file_ids_cancellable(params, None)?.unwrap_or_default())
    }

    /// Cancellable form of [`Self::get_query_file_ids`]; the row loop checks
    /// the flag so a superseded request stops early and returns `Ok(None)`.
    pub fn get_query_file_ids_cancellable(
        params: &QueryParams,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Option<Vec<i64>>, String> {
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        match Self::query_file_ids_index(params, &cancel)? {
            Some(ids) => Ok(Some(ids.as_ref().clone())),
            None => Ok(None),
        }
    }

    fn get_query_file_ids_uncached(
        params: &QueryParams,
        cancel: &Option<Arc<AtomicBool>>,
    ) -> Result<Vec<i64>, String> {
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let mut query = format!(
            "SELECT a.id
             FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             {joins}{where_clause}"
        );
        if params.person_id > 0 {
            query.push_str(" GROUP BY a.id");
        }
        query.push_str(&format!(" ORDER BY {}", Self::build_order_clause(params)));

        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let conn = open_conn()?;
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(&final_params[..], |row| row.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;

        let mut ids = Vec::new();
        for (index, id) in rows.enumerate() {
            // Cooperative cancellation during large id-list construction. The
            // caller (`cached_ordered_ids`) checks the flag again before storing
            // so a partial list is never cached.
            if index & 255 == 0 && Self::cancel_requested(cancel) {
                break;
            }
            ids.push(id.map_err(|e| e.to_string())?);
        }
        Ok(ids)
    }

    pub(crate) fn query_smart_groups(params: &SmartQueryParams) -> Result<Vec<QueryGroup>, String> {
        let Some((group_id_expr, sort_expr)) =
            Self::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Ok(Vec::new());
        };
        let (joins, where_clause, sql_params, _needs_group) =
            Self::build_smart_query_parts(params)?;
        let sql = format!(
            "SELECT group_id, group_id AS label, COUNT(*), COALESCE(SUM(size), 0)
             FROM (
                SELECT DISTINCT a.id, {item_size} AS size, {group_id_expr} AS group_id, {sort_expr} AS group_sort
                FROM afiles a
                LEFT JOIN afolders b ON a.folder_id = b.id
                LEFT JOIN albums c ON b.album_id = c.id
                {joins}{where_clause}
             )
             GROUP BY group_id
             ORDER BY {}",
            Self::smart_group_order_clause(params),
            item_size = Self::ITEM_SIZE_SQL
        );
        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let conn = open_conn()?;
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(&final_params[..], |row| {
                Ok(QueryGroup {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    count: row.get(2)?,
                    size: row.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut groups = Vec::new();
        for group in rows {
            groups.push(group.map_err(|e| e.to_string())?);
        }
        Ok(groups)
    }

    pub fn get_smart_group_file_ids(
        params: &SmartQueryParams,
        group_id: &str,
    ) -> Result<Vec<i64>, String> {
        let Some((group_id_expr, _)) =
            Self::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Ok(Vec::new());
        };
        let (joins, where_clause, mut sql_params, _needs_group) =
            Self::build_smart_query_parts(params)?;
        let mut query = format!(
            "SELECT a.id
             FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             {joins}{where_clause}"
        );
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

        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let conn = open_conn()?;
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(&final_params[..], |row| row.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;

        let mut ids = Vec::new();
        for id in rows {
            ids.push(id.map_err(|e| e.to_string())?);
        }
        Ok(ids)
    }

    pub fn get_smart_query_file_ids(params: &SmartQueryParams) -> Result<Vec<i64>, String> {
        let (joins, where_clause, sql_params, needs_group) = Self::build_smart_query_parts(params)?;
        let mut query = format!(
            "SELECT a.id
             FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             {joins}{where_clause}"
        );
        if needs_group {
            query.push_str(" GROUP BY a.id");
        }
        query.push_str(&format!(
            " ORDER BY {}",
            Self::build_order_clause_values(params.sort_type, params.sort_order, params.random_seed)
        ));

        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let conn = open_conn()?;
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(&final_params[..], |row| row.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;

        let mut ids = Vec::new();
        for id in rows {
            ids.push(id.map_err(|e| e.to_string())?);
        }
        Ok(ids)
    }

    pub fn get_smart_query_file_position(
        params: &SmartQueryParams,
        file_id: i64,
    ) -> Result<Option<i64>, String> {
        if file_id <= 0 {
            return Ok(None);
        }
        // Reuse the cached ordered id list; falls back to the windowed query
        // only when the id is absent (should not happen for valid params).
        if let Some(ids) = Self::smart_query_file_ids_index(params, &None)? {
            return Ok(ids.iter().position(|&id| id == file_id).map(|index| index as i64));
        }
        let (joins, where_clause, sql_params, needs_group) = Self::build_smart_query_parts(params)?;
        let query = format!(
            "WITH ranked_files AS (
                SELECT
                    a.id,
                    ROW_NUMBER() OVER (ORDER BY {}) - 1 AS position
                FROM afiles a
                LEFT JOIN afolders b ON a.folder_id = b.id
                LEFT JOIN albums c ON b.album_id = c.id
                {}
                {}
                {}
            )
            SELECT position FROM ranked_files WHERE id = ?",
            Self::build_order_clause_values(params.sort_type, params.sort_order, params.random_seed),
            joins,
            where_clause,
            if needs_group { " GROUP BY a.id" } else { "" }
        );

        let conn = open_conn()?;
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let mut final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        final_params.push(&file_id);

        stmt.query_row(final_params.as_slice(), |row| row.get(0))
            .optional()
            .map_err(|e| e.to_string())
    }

    #[allow(dead_code)]
    pub fn get_smart_query_time_line(params: &SmartQueryParams) -> Result<Vec<ATimeLine>, String> {
        Ok(Self::get_smart_query_time_line_cancellable(params, None)?.unwrap_or_default())
    }

    pub fn get_smart_query_time_line_cancellable(
        params: &SmartQueryParams,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Option<Vec<ATimeLine>>, String> {
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        if params.sort_type > 2 {
            return Ok(Some(Vec::new()));
        }
        let db_key = crate::t_sqlite::catalog_db_key();
        let revision = crate::t_sqlite::catalog_revision();
        let cache_key = Self::smart_query_params_cache_key(params);
        if let Some(cached) = crate::t_sqlite::cached_timeline_at(&db_key, revision, &cache_key) {
            return Ok(Some(cached));
        }
        let Some((year_expr, month_expr, date_expr)) = Self::timeline_expressions(params.sort_type) else {
            return Ok(Some(Vec::new()));
        };
        let (joins, where_clause, sql_params, needs_group) = Self::build_smart_query_parts(params)?;
        let Some(rows) = Self::fetch_timeline_counts(
            &joins,
            &where_clause,
            &sql_params,
            year_expr,
            month_expr,
            date_expr,
            needs_group,
            params.sort_order != 0,
            &cancel,
        )? else {
            return Ok(None);
        };
        let timelines = Self::timeline_from_counts(rows);
        crate::t_sqlite::store_timeline_at(&db_key, revision, cache_key, timelines.clone());
        Ok(Some(timelines))
    }

    #[allow(dead_code)]
    pub fn get_query_file_position(
        params: &QueryParams,
        file_id: i64,
    ) -> Result<Option<i64>, String> {
        Ok(Self::get_query_file_position_cancellable(params, file_id, None)?.flatten())
    }

    /// Cancellable file-position lookup. Outer `None` means the request was
    /// cancelled; inner `None` means the file is not part of the query.
    pub fn get_query_file_position_cancellable(
        params: &QueryParams,
        file_id: i64,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Option<Option<i64>>, String> {
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        if file_id <= 0 {
            return Ok(Some(None));
        }

        // Ordered id index replaces the per-call window sort: the first lookup
        // builds (and caches) the sorted id list, later lookups are O(1).
        let Some(ids) = Self::query_file_ids_index(params, &cancel)? else {
            return Ok(None);
        };
        Ok(Some(ids.iter().position(|&id| id == file_id).map(|index| index as i64)))
    }

    /// Date-bucket extraction expressions for the supported timeline sorts:
    /// 0 = taken_date, 1 = created_at, 2 = modified_at.
    fn timeline_expressions(sort_type: i64) -> Option<(&'static str, &'static str, &'static str)> {
        match sort_type {
            0 => Some((
                "CAST(strftime('%Y', a.taken_date, 'unixepoch', 'localtime') AS INTEGER)",
                "CAST(strftime('%m', a.taken_date, 'unixepoch', 'localtime') AS INTEGER)",
                "CAST(strftime('%d', a.taken_date, 'unixepoch', 'localtime') AS INTEGER)",
            )),
            1 => Some((
                "CAST(strftime('%Y', a.created_at, 'unixepoch', 'localtime') AS INTEGER)",
                "CAST(strftime('%m', a.created_at, 'unixepoch', 'localtime') AS INTEGER)",
                "CAST(strftime('%d', a.created_at, 'unixepoch', 'localtime') AS INTEGER)",
            )),
            2 => Some((
                "CAST(strftime('%Y', a.modified_at, 'unixepoch', 'localtime') AS INTEGER)",
                "CAST(strftime('%m', a.modified_at, 'unixepoch', 'localtime') AS INTEGER)",
                "CAST(strftime('%d', a.modified_at, 'unixepoch', 'localtime') AS INTEGER)",
            )),
            _ => None,
        }
    }

    /// Aggregate per-day file counts instead of ranking every row. Positions
    /// are reconstructed in Rust as prefix sums so the query stays a plain
    /// GROUP BY scan (no window sort over the entire result).
    #[allow(clippy::too_many_arguments)]
    fn fetch_timeline_counts(
        joins: &str,
        where_clause: &str,
        sql_params: &[Box<dyn ToSql>],
        year_expr: &str,
        month_expr: &str,
        date_expr: &str,
        group_by_id: bool,
        descending: bool,
        cancel: &Option<Arc<AtomicBool>>,
    ) -> Result<Option<Vec<TimelineDayCount>>, String> {
        if Self::cancel_requested(cancel) {
            return Ok(None);
        }
        let direction = if descending { "DESC" } else { "ASC" };
        let inner = format!(
            "SELECT a.id AS file_id, {year_expr} AS year, {month_expr} AS month, {date_expr} AS date
             FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             {joins}
             {where_clause}
             {group_by}"
            ,
            group_by = if group_by_id { " GROUP BY a.id" } else { "" },
        );
        let query = if group_by_id {
            format!(
                "SELECT year, month, date, COUNT(*) AS count
                 FROM ({inner}) timeline_rows
                 GROUP BY year, month, date
                 ORDER BY year {direction}, month {direction}, date {direction}"
            )
        } else {
            format!(
                "SELECT {year_expr} AS year, {month_expr} AS month, {date_expr} AS date, COUNT(*) AS count
                 FROM afiles a
                 LEFT JOIN afolders b ON a.folder_id = b.id
                 {joins}
                 {where_clause}
                 GROUP BY year, month, date
                 ORDER BY year {direction}, month {direction}, date {direction}"
            )
        };
        let pooled = open_conn()?;
        let conn = pooled.foreground();
        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map(final_params.as_slice(), |row| {
                Ok((
                    row.get::<_, Option<i32>>(0)?,
                    row.get::<_, Option<i32>>(1)?,
                    row.get::<_, Option<i32>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut rows = Vec::new();
        for row in mapped {
            if Self::cancel_requested(cancel) {
                return Ok(None);
            }
            rows.push(row.map_err(|e| e.to_string())?);
        }
        if Self::cancel_requested(cancel) {
            return Ok(None);
        }
        Ok(Some(rows))
    }

    /// Turn ordered per-day counts into (year, month, day, first row position)
    /// markers. SQLite sorts NULL date buckets first for ASC and last for DESC,
    /// which matches the old ROW_NUMBER order over the raw date column.
    fn timeline_from_counts(
        rows: Vec<TimelineDayCount>,
    ) -> Vec<ATimeLine> {
        let mut position = 0i64;
        let mut timelines = Vec::new();
        for (year, month, date, count) in rows {
            if let (Some(year), Some(month), Some(date)) = (year, month, date) {
                timelines.push(ATimeLine {
                    year: Some(year),
                    month: Some(month),
                    date: Some(date),
                    position,
                });
            }
            position = position.saturating_add(count);
        }
        timelines
    }

    /// One scan for count + size + timeline buckets. The per-day counts and
    /// sizes aggregate over exactly the same rows/joins as the count query, so
    /// the totals are identical while the timeline comes from the same pass.
    pub fn get_query_overview_cancellable(
        params: &QueryParams,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Option<(i64, i64, Vec<ATimeLine>)>, String> {
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        // Timeline markers only exist for date-based sorts; reuse the cached
        // count query and an empty marker list otherwise.
        if params.sort_type > 2 {
            let count = Self::get_query_count_and_sum_cancellable(params, cancel)?;
            return Ok(count.map(|(count, size)| (count, size, Vec::new())));
        }
        let db_key = crate::t_sqlite::catalog_db_key();
        let revision = crate::t_sqlite::catalog_revision();
        let cache_key = Self::query_params_cache_key(params);
        let cached_timelines =
            crate::t_sqlite::cached_timeline_at(&db_key, revision, &cache_key);
        let cached_count = crate::t_sqlite::cached_query_count_at(&db_key, revision, &cache_key);
        if let (Some(timelines), Some(count)) = (cached_timelines, cached_count) {
            return Ok(Some((count.0, count.1, timelines)));
        }
        let Some((year_expr, month_expr, date_expr)) = Self::timeline_expressions(params.sort_type) else {
            return Ok(Some((0, 0, Vec::new())));
        };
        let direction = if params.sort_order != 0 { "DESC" } else { "ASC" };
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        // Reuse the exact item-size expression of the count query so overview
        // totals can never drift from get_query_count_and_sum.
        let item_size = Self::ITEM_SIZE_SQL;
        let sql = if params.person_id > 0 {
            format!(
                "SELECT year, month, date, COUNT(*) AS count, COALESCE(SUM(size), 0) AS size FROM (
                    SELECT a.id, {item_size} AS size, {year_expr} AS year, {month_expr} AS month, {date_expr} AS date
                    FROM afiles a
                    LEFT JOIN afolders b ON a.folder_id = b.id
                    LEFT JOIN albums c ON b.album_id = c.id
                    {joins}{where_clause}
                    GROUP BY a.id
                 )
                 GROUP BY year, month, date
                 ORDER BY year {direction}, month {direction}, date {direction}"
            )
        } else {
            format!(
                "SELECT {year_expr} AS year, {month_expr} AS month, {date_expr} AS date,
                        COUNT(*) AS count, COALESCE(SUM({item_size}), 0) AS size
                 FROM afiles a
                 LEFT JOIN afolders b ON a.folder_id = b.id
                 LEFT JOIN albums c ON b.album_id = c.id
                 {joins}{where_clause}
                 GROUP BY year, month, date
                 ORDER BY year {direction}, month {direction}, date {direction}"
            )
        };
        let pooled = open_conn()?;
        let conn = pooled.foreground();
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map(final_params.as_slice(), |row| {
                Ok((
                    row.get::<_, Option<i32>>(0)?,
                    row.get::<_, Option<i32>>(1)?,
                    row.get::<_, Option<i32>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut rows = Vec::new();
        for row in mapped {
            if Self::cancel_requested(&cancel) {
                return Ok(None);
            }
            rows.push(row.map_err(|e| e.to_string())?);
        }
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        let mut total_count = 0i64;
        let mut total_size = 0i64;
        let mut timelines = Vec::new();
        let mut position = 0i64;
        for (year, month, date, count, size) in rows {
            total_count = total_count.saturating_add(count);
            total_size = total_size.saturating_add(size);
            if let (Some(year), Some(month), Some(date)) = (year, month, date) {
                timelines.push(ATimeLine { year: Some(year), month: Some(month), date: Some(date), position });
            }
            position = position.saturating_add(count);
        }
        crate::t_sqlite::store_timeline_at(&db_key, revision, cache_key.clone(), timelines.clone());
        crate::t_sqlite::store_query_count_at(&db_key, revision, cache_key, (total_count, total_size));
        Ok(Some((total_count, total_size, timelines)))
    }

    /// Smart-album variant of [`Self::get_query_overview_cancellable`]: one
    /// scan produces count, size and the timeline markers.
    pub fn get_smart_query_overview_cancellable(
        params: &SmartQueryParams,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Option<(i64, i64, Vec<ATimeLine>)>, String> {
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        if params.sort_type > 2 {
            let (count, size) = Self::get_smart_query_count_and_sum(params)?;
            return Ok(Some((count, size, Vec::new())));
        }
        let db_key = crate::t_sqlite::catalog_db_key();
        let revision = crate::t_sqlite::catalog_revision();
        let cache_key = Self::smart_query_params_cache_key(params);
        let cached_timelines = crate::t_sqlite::cached_timeline_at(&db_key, revision, &cache_key);
        let cached_count = crate::t_sqlite::cached_query_count_at(&db_key, revision, &cache_key);
        if let (Some(timelines), Some(count)) = (cached_timelines, cached_count) {
            return Ok(Some((count.0, count.1, timelines)));
        }
        let Some((year_expr, month_expr, date_expr)) = Self::timeline_expressions(params.sort_type) else {
            return Ok(Some((0, 0, Vec::new())));
        };
        let (joins, where_clause, sql_params, needs_group) = Self::build_smart_query_parts(params)?;
        let direction = if params.sort_order != 0 { "DESC" } else { "ASC" };
        let inner = format!(
            "SELECT a.id, {item_size} AS size,
                    {year_expr} AS year, {month_expr} AS month, {date_expr} AS date
             FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             {joins}{where_clause}
             {group_by}",
            item_size = Self::ITEM_SIZE_SQL,
            group_by = if needs_group { " GROUP BY a.id" } else { "" },
        );
        let sql = format!(
            "SELECT year, month, date, COUNT(*) AS count, COALESCE(SUM(size), 0) AS size
             FROM ({inner})
             GROUP BY year, month, date
             ORDER BY year {direction}, month {direction}, date {direction}"
        );
        let conn = open_conn()?;
        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map(final_params.as_slice(), |row| {
                Ok((
                    row.get::<_, Option<i32>>(0)?,
                    row.get::<_, Option<i32>>(1)?,
                    row.get::<_, Option<i32>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut rows = Vec::new();
        for row in mapped {
            if Self::cancel_requested(&cancel) {
                return Ok(None);
            }
            rows.push(row.map_err(|e| e.to_string())?);
        }
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        let mut total_count = 0i64;
        let mut total_size = 0i64;
        let mut timelines = Vec::new();
        let mut position = 0i64;
        for (year, month, date, count, size) in rows {
            total_count = total_count.saturating_add(count);
            total_size = total_size.saturating_add(size);
            if let (Some(year), Some(month), Some(date)) = (year, month, date) {
                timelines.push(ATimeLine { year: Some(year), month: Some(month), date: Some(date), position });
            }
            position = position.saturating_add(count);
        }
        crate::t_sqlite::store_timeline_at(&db_key, revision, cache_key.clone(), timelines.clone());
        crate::t_sqlite::store_query_count_at(&db_key, revision, cache_key, (total_count, total_size));
        Ok(Some((total_count, total_size, timelines)))
    }

    /// Shared ordered-id cache: Select All and file-position lookups reuse the
    /// same revision-keyed id list instead of re-sorting the whole query.
    fn cached_ordered_ids(
        db_key: &str,
        revision: u64,
        cache_key: String,
        compute: impl FnOnce() -> Result<Vec<i64>, String>,
        cancel: &Option<Arc<AtomicBool>>,
    ) -> Result<Option<Arc<Vec<i64>>>, String> {
        if let Some(ids) = crate::t_sqlite::cached_file_ids_at(db_key, revision, &cache_key) {
            return Ok(Some(ids));
        }
        let ids = compute()?;
        if Self::cancel_requested(cancel) {
            return Ok(None);
        }
        let ids = Arc::new(ids);
        crate::t_sqlite::store_file_ids_at(db_key, revision, cache_key, ids.clone());
        Ok(Some(ids))
    }

    fn query_file_ids_index(
        params: &QueryParams,
        cancel: &Option<Arc<AtomicBool>>,
    ) -> Result<Option<Arc<Vec<i64>>>, String> {
        let db_key = crate::t_sqlite::catalog_db_key();
        let revision = crate::t_sqlite::catalog_revision();
        let cache_key = Self::query_params_cache_key(params);
        Self::cached_ordered_ids(&db_key, revision, cache_key, || {
            Self::get_query_file_ids_uncached(params, cancel)
        }, cancel)
    }

    fn smart_query_file_ids_index(
        params: &SmartQueryParams,
        cancel: &Option<Arc<AtomicBool>>,
    ) -> Result<Option<Arc<Vec<i64>>>, String> {
        let db_key = crate::t_sqlite::catalog_db_key();
        let revision = crate::t_sqlite::catalog_revision();
        let cache_key = Self::smart_query_params_cache_key(params);
        Self::cached_ordered_ids(&db_key, revision, cache_key, || {
            Self::get_smart_query_file_ids(params)
        }, cancel)
    }

    #[allow(dead_code)]
    pub fn get_query_time_line(params: &QueryParams) -> Result<Vec<ATimeLine>, String> {
        Ok(Self::get_query_time_line_cancellable(params, None)?.unwrap_or_default())
    }

    pub fn get_query_time_line_cancellable(
        params: &QueryParams,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Option<Vec<ATimeLine>>, String> {
        // Only process for time-based sorts (0=taken_date, 1=created_at, 2=modified_at)
        if Self::cancel_requested(&cancel) {
            return Ok(None);
        }
        if params.sort_type > 2 {
            return Ok(Some(Vec::new()));
        }
        let db_key = crate::t_sqlite::catalog_db_key();
        let revision = crate::t_sqlite::catalog_revision();
        let cache_key = Self::query_params_cache_key(params);
        if let Some(cached) = crate::t_sqlite::cached_timeline_at(&db_key, revision, &cache_key) {
            return Ok(Some(cached));
        }
        let Some((year_expr, month_expr, date_expr)) = Self::timeline_expressions(params.sort_type) else {
            return Ok(Some(Vec::new()));
        };
        let (joins, where_clause, sql_params) = Self::build_search_query_parts(params);
        let Some(rows) = Self::fetch_timeline_counts(
            &joins,
            &where_clause,
            &sql_params,
            year_expr,
            month_expr,
            date_expr,
            false,
            params.sort_order != 0,
            &cancel,
        )? else {
            return Ok(None);
        };
        let timelines = Self::timeline_from_counts(rows);
        crate::t_sqlite::store_timeline_at(&db_key, revision, cache_key, timelines.clone());
        Ok(Some(timelines))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ACamera {
    pub make: String,
    pub models: Vec<String>,
    pub counts: Vec<i64>,
}

fn sort_labeled_counts(labels: &mut Vec<String>, counts: &mut Vec<i64>, sort: i64) {
    let mut pairs: Vec<(String, i64)> = labels.drain(..).zip(counts.drain(..)).collect();

    match sort {
        1 => pairs.sort_by(|a, b| b.0.cmp(&a.0)),
        2 => pairs.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0))),
        3 => pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0))),
        _ => pairs.sort_by(|a, b| a.0.cmp(&b.0)),
    }

    for (label, count) in pairs {
        labels.push(label);
        counts.push(count);
    }
}

impl ACamera {
    // get all camera makes and models from db
    pub fn get_from_db(sort: i64) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let query = format!("SELECT UPPER(a.e_make), a.e_model, count(a.id) as count
            FROM afiles a
            JOIN afolders b ON a.folder_id = b.id
            WHERE a.e_make IS NOT NULL AND a.e_model IS NOT NULL
                AND a.id NOT IN (
                    SELECT live_photo_video_id FROM afiles WHERE live_photo_video_id IS NOT NULL
                ){} AND {}
            GROUP BY UPPER(a.e_make), a.e_model
            ORDER BY UPPER(a.e_make), a.e_model", AFile::album_filter_sql("a"), AFile::search_exclusion_condition("b"));

        let mut stmt = conn.prepare(query.as_str()).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![], |row| {
                let make: String = row.get(0)?;
                let model: String = row.get(1)?;
                let count: i64 = row.get(2)?;
                Ok((make, model, count))
            })
            .map_err(|e| e.to_string())?;

        let mut hash_map: HashMap<String, (Vec<String>, Vec<i64>)> = HashMap::new();

        for row_result in rows {
            let (make, model, count) = row_result.map_err(|e| e.to_string())?;
            let entry = hash_map
                .entry(make)
                .or_insert_with(|| (Vec::new(), Vec::new()));
            entry.0.push(model); // Push model to Vec<String>
            entry.1.push(count); // Push count to Vec<i64>
        }

        let mut cameras: Vec<Self> = hash_map
            .into_iter()
            .map(|(make, (mut models, mut counts))| {
                sort_labeled_counts(&mut models, &mut counts, sort);
                Self {
                    make,
                    models,
                    counts,
                }
            })
            .collect();

        match sort {
            1 => cameras.sort_by(|a, b| b.make.cmp(&a.make)),
            2 => cameras.sort_by(|a, b| {
                a.counts
                    .iter()
                    .sum::<i64>()
                    .cmp(&b.counts.iter().sum::<i64>())
                    .then_with(|| a.make.cmp(&b.make))
            }),
            3 => cameras.sort_by(|a, b| {
                b.counts
                    .iter()
                    .sum::<i64>()
                    .cmp(&a.counts.iter().sum::<i64>())
                    .then_with(|| a.make.cmp(&b.make))
            }),
            _ => cameras.sort_by(|a, b| a.make.cmp(&b.make)),
        }

        Ok(cameras)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ALens {
    pub make: String,
    pub models: Vec<String>,
    pub counts: Vec<i64>,
}

impl ALens {
    // get all lens makes and models from db
    pub fn get_from_db(sort: i64) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let query = format!("SELECT UPPER(a.e_lens_make), a.e_lens_model, count(a.id) as count
            FROM afiles a
            JOIN afolders b ON a.folder_id = b.id
            WHERE a.e_lens_make IS NOT NULL AND a.e_lens_model IS NOT NULL
                AND a.id NOT IN (
                    SELECT live_photo_video_id FROM afiles WHERE live_photo_video_id IS NOT NULL
                ){} AND {}
            GROUP BY UPPER(a.e_lens_make), a.e_lens_model
            ORDER BY UPPER(a.e_lens_make), a.e_lens_model", AFile::album_filter_sql("a"), AFile::search_exclusion_condition("b"));

        let mut stmt = conn.prepare(query.as_str()).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![], |row| {
                let make: String = row.get(0)?;
                let model: String = row.get(1)?;
                let count: i64 = row.get(2)?;
                Ok((make, model, count))
            })
            .map_err(|e| e.to_string())?;

        let mut hash_map: HashMap<String, (Vec<String>, Vec<i64>)> = HashMap::new();

        for row_result in rows {
            let (make, model, count) = row_result.map_err(|e| e.to_string())?;
            let entry = hash_map
                .entry(make)
                .or_insert_with(|| (Vec::new(), Vec::new()));
            entry.0.push(model);
            entry.1.push(count);
        }

        let mut lenses: Vec<Self> = hash_map
            .into_iter()
            .map(|(make, (mut models, mut counts))| {
                sort_labeled_counts(&mut models, &mut counts, sort);
                Self {
                    make,
                    models,
                    counts,
                }
            })
            .collect();

        match sort {
            1 => lenses.sort_by(|a, b| b.make.cmp(&a.make)),
            2 => lenses.sort_by(|a, b| {
                a.counts
                    .iter()
                    .sum::<i64>()
                    .cmp(&b.counts.iter().sum::<i64>())
                    .then_with(|| a.make.cmp(&b.make))
            }),
            3 => lenses.sort_by(|a, b| {
                b.counts
                    .iter()
                    .sum::<i64>()
                    .cmp(&a.counts.iter().sum::<i64>())
                    .then_with(|| a.make.cmp(&b.make))
            }),
            _ => lenses.sort_by(|a, b| a.make.cmp(&b.make)),
        }

        Ok(lenses)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ALocation {
    pub cc: String,
    pub admin1: String,
    pub names: Vec<String>,
    pub counts: Vec<i64>,
}

impl ALocation {
    // get all location admin1 and names from db
    pub fn get_from_db(sort: i64) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;

        let query = format!("SELECT COALESCE(a.geo_cc, ''), COALESCE(a.geo_admin1, ''), COALESCE(a.geo_name, ''), count(a.id) as count
            FROM afiles a
            JOIN afolders b ON a.folder_id = b.id
            WHERE (COALESCE(a.geo_cc, '') <> ''
                OR COALESCE(a.geo_admin1, '') <> ''
                OR COALESCE(a.geo_name, '') <> '')
                AND a.id NOT IN (
                    SELECT live_photo_video_id FROM afiles WHERE live_photo_video_id IS NOT NULL
                ){} AND {}
            GROUP BY COALESCE(a.geo_cc, ''), COALESCE(a.geo_admin1, ''), COALESCE(a.geo_name, '')
            ORDER BY a.geo_cc, a.geo_admin1, a.geo_name", AFile::album_filter_sql("a"), AFile::search_exclusion_condition("b"));

        let mut stmt = conn.prepare(query.as_str()).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![], |row| {
                let cc: String = row.get(0)?;
                let admin1: String = row.get(1)?;
                let name: String = row.get(2)?;
                let count: i64 = row.get(3)?;
                Ok((cc, admin1, name, count))
            })
            .map_err(|e| e.to_string())?;

        let mut hash_map: HashMap<(String, String), (Vec<String>, Vec<i64>)> = HashMap::new();

        for row in rows {
            let (cc, admin1, name, count) = row.map_err(|e| e.to_string())?;
            let entry = hash_map
                .entry((cc, admin1))
                .or_insert_with(|| (Vec::new(), Vec::new()));
            entry.0.push(name); // Push name to Vec<String>
            entry.1.push(count); // Push count to Vec<i64>
        }

        let mut locations: Vec<Self> = hash_map
            .into_iter()
            .map(|((cc, admin1), (mut names, mut counts))| {
                sort_labeled_counts(&mut names, &mut counts, sort);
                Self {
                    cc,
                    admin1,
                    names,
                    counts,
                }
            })
            .collect();

        // Sort the locations by admin1
        match sort {
            1 => locations.sort_by(|a, b| b.admin1.cmp(&a.admin1)),
            2 => locations.sort_by(|a, b| {
                a.counts
                    .iter()
                    .sum::<i64>()
                    .cmp(&b.counts.iter().sum::<i64>())
                    .then_with(|| a.admin1.cmp(&b.admin1))
            }),
            3 => locations.sort_by(|a, b| {
                b.counts
                    .iter()
                    .sum::<i64>()
                    .cmp(&a.counts.iter().sum::<i64>())
                    .then_with(|| a.admin1.cmp(&b.admin1))
            }),
            _ => locations.sort_by(|a, b| a.admin1.cmp(&b.admin1)),
        }

        Ok(locations)
    }
}

/// A map thumbnail cluster. `file_id` identifies a representative image for
/// the cluster, while `count` contains every matching photo in the cell.
#[derive(Debug, Serialize, Deserialize)]
pub struct AGpsMapPoint {
    pub rank: i64,
    pub lat: f64,
    pub lon: f64,
    pub count: i64,
    pub file_id: i64,
}

impl AGpsMapPoint {
    pub fn get_map_points_from_db(params: &QueryParams) -> Result<Vec<Self>, String> {
        let conn = open_conn()?;
        let (joins, where_clause, sql_params) = AFile::build_search_query_parts(params);
        let query = format!(
            "SELECT AVG(gps_latitude) AS lat, AVG(gps_longitude) AS lon, COUNT(*) AS cnt, id AS file_id, MIN(query_rank) AS query_rank
             FROM (
                 SELECT a.id, a.gps_latitude, a.gps_longitude, ROW_NUMBER() OVER (ORDER BY {}) AS query_rank
                 FROM afiles a
                 LEFT JOIN afolders b ON a.folder_id = b.id
                 LEFT JOIN albums c ON b.album_id = c.id
                 {}{} AND a.gps_latitude IS NOT NULL AND a.gps_longitude IS NOT NULL
                 GROUP BY a.id
             )
             GROUP BY ROUND(gps_latitude, 2), ROUND(gps_longitude, 2)",
            AFile::build_order_clause(params), joins, where_clause,
        );
        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let mut stmt = conn.prepare(&query).map_err(|e| e.to_string())?;
        let points = stmt
            .query_map(final_params.as_slice(), |row| {
                Ok(Self {
                    lat: row.get(0)?,
                    lon: row.get(1)?,
                    count: row.get(2)?,
                    file_id: row.get(3)?,
                    rank: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?
            .filter_map(std::result::Result::ok)
            .collect();
        Ok(points)
    }
}

#[cfg(test)]
mod visibility_equivalence_tests {
    use super::*;
    use crate::t_sqlite::TEST_DB_PATH;
    use std::fs;
    use std::path::PathBuf;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("lap-vis-equiv-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            let fixture = Self(path);
            TEST_DB_PATH.with(|slot| {
                let db = fixture.0.join("default.db");
                slot.replace(Some(db.to_string_lossy().to_string()));
            });
            crate::t_sqlite::create_db().unwrap();
            fixture
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            TEST_DB_PATH.with(|slot| slot.replace(None));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn base_params() -> QueryParams {
        serde_json::from_value(serde_json::json!({
            "searchFileName": "",
            "searchFileType": 0,
            "sortType": 0,
            "sortOrder": 0,
            "searchAllSubfolders": "",
            "searchFolder": "",
            "startDate": 0,
            "endDate": 0,
            "calendarSort": 0,
            "make": "",
            "model": "",
            "lensMake": "",
            "lensModel": "",
            "locationAdmin1": "",
            "locationName": "",
            "isFavorite": false,
            "rating": 0,
            "tagId": 0,
        }))
        .unwrap()
    }

    /// Seed layout:
    /// album 1 "keep"   -> folders keep/ (visible) and keep/hidden (excluded
    ///                     through albums.excluded_folders)
    /// album 2 "small"  -> folder small/ with small_image_filter=800 (tiny
    ///                     images are filtered by the album media predicate)
    /// album 3 "nosearch" -> folder nosearch/ with is_excluded_from_search=1
    /// plus a live-photo pair whose primary lives in keep/.
    fn seed() {
        let conn = open_conn().unwrap();
        conn.execute_batch(
            r#"INSERT INTO albums (id, name, path, file_types, small_image_filter, excluded_folders)
               VALUES (1, 'keep', 'keep', 7, 0, '[]'),
                      (2, 'small', 'small', 7, 800, '[]'),
                      (3, 'nosearch', 'nosearch', 7, 0, '[]');
               INSERT INTO afolders (id, album_id, path, name, is_excluded_from_search)
               VALUES (1, 1, 'keep', 'keep', 0),
                      (2, 1, 'keep/hidden', 'hidden', 0),
                      (3, 2, 'small', 'small', 0),
                      (4, 3, 'nosearch', 'nosearch', 1);
               UPDATE albums SET excluded_folders = '["keep/hidden"]' WHERE id = 1;"#,
        )
        .unwrap();
        // Plain rows first (auto ids), then the live pair whose video row is
        // the file row 1 points at.
        let plain: [(i64, &str, i64, i64); 4] = [
            (1, "keep/a.jpg", 1200, 900),
            (2, "keep/hidden/x.jpg", 1200, 900),
            (3, "small/tiny.jpg", 400, 300),
            (4, "nosearch/n.jpg", 1200, 900),
        ];
        for (folder, name, w, h) in plain {
            conn.execute(
                "INSERT INTO afiles (folder_id, name, size, file_type, width, height,
                     added_at, cloud_only, metadata_pending)
                 VALUES (?1, ?2, 100, 1, ?3, ?4, 1000, 0, 0)",
                rusqlite::params![folder, name, w, h],
            )
            .unwrap();
        }
        let primary_id: i64 = conn.last_insert_rowid();
        // The keep/a.jpg row (first insert) becomes the live-photo primary.
        let a_id: i64 = conn
            .query_row("SELECT id FROM afiles WHERE name = 'keep/a.jpg'", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "INSERT INTO afiles (folder_id, name, size, file_type, width, height,
                 live_photo_video_id, added_at, cloud_only, metadata_pending)
             VALUES (1, 'keep/b.jpg', 100, 1, 1200, 900, ?1, 1000, 0, 0)",
            rusqlite::params![a_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO afiles (folder_id, name, size, file_type, width, height,
                 added_at, cloud_only, metadata_pending)
             VALUES (1, 'keep/video.mov', 100, 2, 0, 0, 1000, 0, 0)",
            [],
        )
        .unwrap();
        let _ = primary_id;
    }

    /// Legacy ad-hoc query: per-file correlated subqueries, composed exactly
    /// the way build_scoped_search_parts does it for a Full-scope query.
    fn legacy_ids(params: &QueryParams) -> Vec<i64> {
        let (joins, conditions, sql_params) =
            AFile::build_scoped_search_parts(params, false, SearchScope::Full, "b");
        let sql = format!(
            "SELECT a.id FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             {joins}{where_clause}",
            joins = joins.iter().map(|j| format!(" {j}")).collect::<String>(),
            where_clause = if conditions.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", conditions.join(" AND "))
            },
        );
        let final_params: Vec<&dyn rusqlite::ToSql> =
            sql_params.iter().map(|p| p.as_ref() as &dyn rusqlite::ToSql).collect();
        let conn = open_conn().unwrap();
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows = stmt
            .query_map(&final_params[..], |row| row.get::<_, i64>(0))
            .unwrap();
        let mut ids: Vec<i64> = rows.map(|r| r.unwrap()).collect();
        ids.sort();
        ids
    }

    /// New path: visibility derived join + scoped conditions.
    fn visibility_ids(params: &QueryParams) -> Vec<i64> {
        let (joins, conditions, sql_params) =
            AFile::build_scoped_search_parts_visibility(params, false, SearchScope::Full);
        let sql = format!(
            "SELECT a.id FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             {joins}{where_clause}",
            joins = joins.iter().map(|j| format!(" {j}")).collect::<String>(),
            where_clause = if conditions.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", conditions.join(" AND "))
            },
        );
        let final_params: Vec<&dyn rusqlite::ToSql> =
            sql_params.iter().map(|p| p.as_ref() as &dyn rusqlite::ToSql).collect();
        let conn = open_conn().unwrap();
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows = stmt
            .query_map(&final_params[..], |row| row.get::<_, i64>(0))
            .unwrap();
        let mut ids: Vec<i64> = rows.map(|r| r.unwrap()).collect();
        ids.sort();
        ids
    }

    #[test]
    fn full_scope_matches_legacy_paths() {
        let _f = Fixture::new();
        seed();
        let params = base_params();
        assert_eq!(legacy_ids(&params), visibility_ids(&params));
    }

    #[test]
    fn folder_scope_matches_legacy_paths() {
        let _f = Fixture::new();
        seed();
        let mut subtree = base_params();
        subtree.search_all_subfolders = "keep".to_string();
        assert_eq!(legacy_ids(&subtree), visibility_ids(&subtree));

        let mut exact = base_params();
        exact.search_folder = "small".to_string();
        assert_eq!(legacy_ids(&exact), visibility_ids(&exact));
    }

    /// Legacy bulk SQL composed from the old per-file correlated predicates.
    fn legacy_scalar_sql(select: &str, tail: &str, params: &QueryParams) -> (String, Vec<Box<dyn ToSql>>) {
        let (joins, conditions, sql_params) =
            AFile::build_scoped_search_parts(params, false, SearchScope::Full, "b");
        let sql = format!(
            "{select} FROM afiles a
             LEFT JOIN afolders b ON a.folder_id = b.id
             LEFT JOIN albums c ON b.album_id = c.id
             {joins}{where_clause}{tail}",
            joins = joins.iter().map(|j| format!(" {j}")).collect::<String>(),
            where_clause = if conditions.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", conditions.join(" AND "))
            },
        );
        (sql, sql_params)
    }

    fn matrix() -> Vec<(&'static str, QueryParams)> {
        let mut cases = vec![("all", base_params())];
        let mut p = base_params();
        p.is_favorite = true;
        cases.push(("favorite", p));
        let mut p = base_params();
        p.rating = 0;
        cases.push(("unrated", p));
        let mut p = base_params();
        p.search_file_type = 1;
        cases.push(("photos", p));
        let mut p = base_params();
        p.search_file_type = 2;
        cases.push(("videos", p));
        let mut p = base_params();
        p.search_folder = "small".to_string();
        cases.push(("folder_small", p));
        let mut p = base_params();
        p.search_all_subfolders = "keep".to_string();
        cases.push(("subtree_keep", p));
        let mut p = base_params();
        p.start_date = 1;
        p.end_date = 2_000_000_000;
        cases.push(("date_range", p));
        cases
    }

    fn legacy_count_and_sum(params: &QueryParams) -> (i64, i64) {
        let (sql, sql_params) = legacy_scalar_sql(
            "SELECT COUNT(*), COALESCE(SUM(a.size + COALESCE((SELECT size FROM afiles WHERE id = a.live_photo_video_id), 0)), 0)",
            "",
            params,
        );
        let final_params: Vec<&dyn rusqlite::ToSql> =
            sql_params.iter().map(|p| p.as_ref() as &dyn rusqlite::ToSql).collect();
        let conn = open_conn().unwrap();
        conn.query_row(&sql, &final_params[..], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
    }

    fn legacy_visible_counts() -> crate::t_sqlite::LibraryVisibleCounts {
        let conn = open_conn().unwrap();
        let today = chrono::Local::now().format("%m-%d").to_string();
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
             FROM afiles a JOIN afolders b ON b.id=a.folder_id
             WHERE {} AND {}{}",
            AFile::search_exclusion_condition("b"),
            AFile::live_photo_companion_exclusion_condition(),
            AFile::album_filter_sql("a")
        );
        conn.query_row(
            &query,
            rusqlite::params![today, chrono::Utc::now().timestamp() - 30 * 24 * 60 * 60],
            |r| {
                Ok(crate::t_sqlite::LibraryVisibleCounts {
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
        .unwrap()
    }

    #[test]
    fn count_files_and_visible_counts_match_legacy_sql() {
        let _f = Fixture::new();
        seed();
        open_conn().unwrap().execute_batch(
            "UPDATE afiles SET is_favorite = 1, rating = 4, added_at = strftime('%s','now') WHERE name = 'keep/a.jpg';
             UPDATE afiles SET rating = 2, culling_flag = 1 WHERE name = 'small/tiny.jpg';
             UPDATE afiles SET culling_flag = 2 WHERE name = 'keep/video.mov';",
        )
        .unwrap();
        for (label, params) in matrix() {
            let expected_ids = legacy_ids(&params);
            let actual_ids = AFile::get_query_file_ids(&params).unwrap();
            let mut sorted = actual_ids.clone();
            sorted.sort();
            assert_eq!(sorted, expected_ids, "{label}: file ids");

            let expected_count = legacy_count_and_sum(&params);
            let actual_count = AFile::get_query_count_and_sum(&params).unwrap();
            assert_eq!(actual_count, expected_count, "{label}: count and sum");

            let all_files = AFile::get_query_files(&params, 0, 0).unwrap();
            assert_eq!(all_files.len(), expected_ids.len(), "{label}: full list size");
            let page = AFile::get_query_files(&params, 1, 2).unwrap();
            assert!(page.len() <= 2, "{label}: page size");
            for file in &page {
                assert!(expected_ids.contains(&file.id.unwrap()), "{label}: page member");
            }
        }
        let actual_counts = AFile::get_library_visible_counts(None).unwrap();
        let expected_counts = legacy_visible_counts();
        assert_eq!(
            serde_json::to_value(&actual_counts).unwrap(),
            serde_json::to_value(&expected_counts).unwrap()
        );
    }

    #[test]
    fn bulk_query_plans_materialise_visibility_once() {
        let _f = Fixture::new();
        seed();
        // Idle planner-statistics refresh must not regress the hand-checked
        // bulk query plans below (it only runs ANALYZE where stats are stale).
        crate::t_sqlite::run_pragma_optimize().unwrap();
        let params = base_params();
        let conn = open_conn().unwrap();
        let (joins, where_clause, sql_params) =
            AFile::build_search_query_parts_with_index(&params, false);

        let count_sql = format!("{}{}{}", AFile::build_count_query(), joins, where_clause);
        let mut list_sql = AFile::build_base_query();
        list_sql.push_str(&joins);
        list_sql.push_str(&where_clause);
        list_sql.push_str(" ORDER BY a.taken_date ASC, a.id ASC LIMIT ? OFFSET ?");

        let count_binds: Vec<&dyn ToSql> = sql_params.iter().map(|p| p.as_ref() as &dyn ToSql).collect();
        let limit = -1i64;
        let offset = 0i64;
        let mut list_binds = count_binds.clone();
        list_binds.push(&limit);
        list_binds.push(&offset);

        for (label, sql, binds) in [
            ("count", count_sql.as_str(), count_binds),
            ("list", list_sql.as_str(), list_binds),
        ] {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let plan: Vec<String> = stmt
                .query_map(&binds[..], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            let plan = plan.join("\n");
            assert!(
                plan.contains("MATERIALIZE vf") || plan.contains("CO-ROUTINE vf"),
                "{label}: visibility table must be built once: {plan}"
            );
            assert!(!plan.contains("SCAN primary_file"), "{label}: {plan}");
            assert!(
                !plan.contains("CORRELATED SCALAR SUBQUERY 13"),
                "{label}: visibility join was flattened back into per-row expressions: {plan}"
            );
        }
    }


    #[test]
    fn cancelling_before_the_query_returns_none_for_every_entry_point() {
        let _f = Fixture::new();
        seed();
        let params = base_params();
        let cancelled = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)));
        assert!(AFile::get_query_files_cancellable(&params, 0, 10, cancelled.clone())
            .unwrap()
            .is_none());
        assert!(AFile::get_query_count_and_sum_cancellable(&params, cancelled.clone())
            .unwrap()
            .is_none());
        assert!(AFile::get_query_file_ids_cancellable(&params, cancelled.clone())
            .unwrap()
            .is_none());
        assert!(AFile::get_grouped_file_position_cancellable(&params, 1, cancelled.clone())
            .unwrap()
            .is_none());
        assert!(AFile::get_query_time_line_cancellable(&params, cancelled.clone())
            .unwrap()
            .is_none());
        assert!(AFile::get_query_file_position_cancellable(&params, 1, cancelled.clone())
            .unwrap()
            .is_none());
        let live = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let files = AFile::get_query_files_cancellable(&params, 0, 10, live.clone())
            .unwrap()
            .expect("uncancelled list query returns rows");
        assert!(!files.is_empty());
        assert!(AFile::get_query_count_and_sum_cancellable(&params, live.clone())
            .unwrap()
            .is_some());
        assert!(AFile::get_query_file_ids_cancellable(&params, live.clone()).unwrap().is_some());
        assert!(AFile::get_query_time_line_cancellable(&params, live.clone())
            .unwrap()
            .is_some());
        assert!(AFile::get_query_file_position_cancellable(&params, 1, live)
            .unwrap()
            .is_some());
    }

    #[test]
    fn timeline_markers_aggregate_day_counts_with_prefix_positions() {
        let _f = Fixture::new();
        let conn = open_conn().unwrap();
        conn.execute_batch(
            r#"INSERT INTO albums (id, name, path, file_types, small_image_filter, excluded_folders)
               VALUES (1, 'lib', 'lib', 7, 0, '[]');
               INSERT INTO afolders (id, album_id, path, name, is_excluded_from_search)
               VALUES (1, 1, 'lib', 'lib', 0);"#,
        )
        .unwrap();
        let t0: i64 = 1_700_000_000;
        let day: i64 = 86_400;
        for (taken, name) in [
            (Some(t0), "a.jpg"),
            (Some(t0 + 2 * day), "b.jpg"),
            (Some(t0 + 2 * day), "c.jpg"),
            (Some(t0 - 3 * day), "d.jpg"),
            (None, "e.jpg"),
        ] {
            conn.execute(
                "INSERT INTO afiles (folder_id, name, size, file_type, width, height, taken_date,
                     added_at, cloud_only, metadata_pending)
                 VALUES (1, ?1, 100, 1, 1200, 900, ?2, 1000, 0, 0)",
                rusqlite::params![name, taken],
            )
            .unwrap();
        }
        crate::t_sqlite::bump_catalog_revision();

        let mut asc = base_params();
        asc.sort_type = 0;
        asc.sort_order = 0;
        let asc_markers = AFile::get_query_time_line(&asc).unwrap();
        // NULL taken_date sorts first in ASC: the day buckets start at position 1.
        assert_eq!(
            asc_markers.iter().map(|m| m.position).collect::<Vec<_>>(),
            vec![1, 2, 3],
            "ASC positions must be prefix sums after the NULL bucket"
        );

        let mut desc = base_params();
        desc.sort_type = 0;
        desc.sort_order = 1;
        let desc_markers = AFile::get_query_time_line(&desc).unwrap();
        // NULL sorts last in DESC, so buckets start at 0: newest (2 rows),
        // middle (1 row) at 2, oldest at 3.
        assert_eq!(
            desc_markers.iter().map(|m| m.position).collect::<Vec<_>>(),
            vec![0, 2, 3],
            "DESC positions must offset by earlier (newer) buckets"
        );
    }

    #[test]
    fn overview_totals_and_cached_positions_match_queries() {
        let _f = Fixture::new();
        seed();
        crate::t_sqlite::bump_catalog_revision();
        let params = base_params();
        let overview = AFile::get_query_overview_cancellable(&params, None)
            .unwrap()
            .expect("overview returns rows for a date-sorted query");
        let count = AFile::get_query_count_and_sum_cancellable(&params, None)
            .unwrap()
            .expect("count query returns totals");
        assert_eq!((overview.0, overview.1), count, "overview totals must equal the count query");
        let timelines = AFile::get_query_time_line_cancellable(&params, None)
            .unwrap()
            .expect("timeline markers for a date-sorted query");
        let overview_positions: Vec<i64> = overview.2.iter().map(|marker| marker.position).collect();
        let timeline_positions: Vec<i64> = timelines.iter().map(|marker| marker.position).collect();
        assert_eq!(overview_positions, timeline_positions, "same markers, same positions");

        // Position lookups reuse the cached ordered id list: the first id of
        // the query must map to position 0.
        let ids = AFile::get_query_file_ids_cancellable(&params, None)
            .unwrap()
            .expect("ids for a non-empty query");
        assert!(!ids.is_empty());
        let position = AFile::get_query_file_position_cancellable(&params, ids[0], None)
            .unwrap()
            .expect("uncancelled position lookup");
        assert_eq!(position, Some(0));
        assert_eq!(
            AFile::get_query_file_position_cancellable(&params, ids[ids.len() - 1], None)
                .unwrap()
                .unwrap(),
            Some((ids.len() - 1) as i64)
        );
    }

    #[test]
    fn live_photo_companion_set_is_cached_per_revision() {
        let _f = Fixture::new();
        seed();
        crate::t_sqlite::bump_catalog_revision();
        let condition = AFile::visibility_live_photo_companion_condition()
            .expect("seeded live-photo pair must produce an exclusion predicate");
        assert!(condition.starts_with("a.id NOT IN ("), "{condition}");
        assert!(!condition.contains("SELECT"), "small sets should be inlined: {condition}");
        // Second call hits the per-revision cache and returns the same SQL.
        assert_eq!(
            AFile::visibility_live_photo_companion_condition().as_deref(),
            Some(condition.as_str())
        );
    }
}