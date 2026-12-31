//! Indexed grouping queries and folder-scoped file lookups.
//!
//! The legacy grouping SQL wrapped a `SELECT DISTINCT` over every matching
//! file (including correlated album/exclusion predicates) and grouped by a
//! path expression. This module keeps the same visible results while grouping
//! directly on indexed columns and resolving folder groups to `folder_id`.

use rusqlite::{params, Connection, OptionalExtension, ToSql};

use super::*;
use crate::t_sqlite_query::SearchScope;

type SqlWithParams = (String, Vec<Box<dyn ToSql>>);
type FileGroupLookupParts = (String, String, String, Vec<Box<dyn ToSql>>);

pub(crate) enum FolderGroupRef {
    FolderIds(Vec<i64>),
    UnknownPathGroup,
    NoMatch,
}

fn search_index_available_on(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'afiles_fts'",
        [],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

/// Folder visibility is evaluated once per folder (album media/exclusion and
/// search exclusion included) and then reused by indexed file aggregation.
fn visible_folder_cte(
    params: &QueryParams,
    search_index: bool,
) -> (String, Vec<Box<dyn ToSql>>) {
    let (_, mut conditions, sql_params) = AFile::build_scoped_search_parts(
        params,
        search_index,
        SearchScope::FolderOnly,
        "f",
    );
    conditions.push(format!(
        "NOT {}",
        AFile::album_folder_excluded_predicate("f", "al")
    ));
    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    };
    let sql = format!(
        "WITH visible_folders AS MATERIALIZED (
            SELECT f.id AS folder_id,
                   f.path AS path,
                   f.modified_at AS modified_at,
                   f.created_at AS created_at,
                   al.file_types AS album_file_types,
                   al.small_image_filter AS album_small_image_filter
            FROM afolders f
            JOIN albums al ON al.id = f.album_id
            {where_clause}
        )"
    );
    (sql, sql_params)
}

fn scoped_album_media_predicate(file: &str, folder_scope: &str) -> String {
    format!(
        "(({folder_scope}.album_file_types & CASE {file}.file_type WHEN 1 THEN 1 WHEN 2 THEN 2 WHEN 3 THEN 4 ELSE 0 END) != 0
          AND ({file}.file_type = 2 OR IFNULL({file}.width, 0) <= 0 OR IFNULL({file}.height, 0) <= 0
               OR {file}.width >= COALESCE({folder_scope}.album_small_image_filter, 0)
               OR {file}.height >= COALESCE({folder_scope}.album_small_image_filter, 0)))"
    )
}

fn file_scope_parts(
    params: &QueryParams,
    search_index: bool,
    folder_scope_alias: &str,
) -> (String, Vec<String>, Vec<Box<dyn ToSql>>) {
    let (joins, mut conditions, sql_params) = AFile::build_scoped_search_parts(
        params,
        search_index,
        SearchScope::FileOnly,
        folder_scope_alias,
    );
    conditions.push(scoped_album_media_predicate("a", folder_scope_alias));
    let joins_clause = if joins.is_empty() {
        String::new()
    } else {
        format!(" {}", joins.join(" "))
    };
    (joins_clause, conditions, sql_params)
}

fn where_from_conditions(conditions: &[String]) -> String {
    if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    }
}

fn build_group_query_parts(
    params: &QueryParams,
    search_index: bool,
) -> Option<(String, Vec<Box<dyn ToSql>>)> {
    let (group_id_expr, sort_expr) =
        AFile::group_key_and_sort_expr(params.group_by, params.calendar_sort)?;
    let (visible_sql, visible_params) = visible_folder_cte(params, search_index);
    let (file_joins, file_conditions, file_params) =
        file_scope_parts(params, search_index, "b");
    let order = rewrite_group_order_clause(&AFile::group_order_clause(params));
    let file_where = where_from_conditions(&file_conditions);
    let inner_size = "a.size + COALESCE(lpv.size, 0)";

    let sql = if params.person_id > 0 {
        let inner = format!(
            "SELECT group_id, COUNT(*) AS count, COALESCE(SUM(size), 0) AS size,
                    MAX(group_sort) AS group_sort
             FROM (
                SELECT DISTINCT a.id, {inner_size} AS size, {group_id_expr} AS group_id,
                       {sort_expr} AS group_sort
                FROM afiles a
                JOIN visible_folders b ON a.folder_id = b.folder_id
                LEFT JOIN afiles lpv ON lpv.id = a.live_photo_video_id
                {file_joins}{file_where}
             )
             GROUP BY group_id",
        );
        format!(
            "{visible_sql} SELECT group_id, group_id AS label, count, size FROM ({inner}) ORDER BY {order}"
        )
    } else if params.group_by == GROUP_BY_FOLDER_PATH {
        format!(
            "{visible_sql}
             SELECT COALESCE(path, 'unknown-folder') AS group_id,
                    COALESCE(path, 'unknown-folder') AS label,
                    SUM(cnt) AS count,
                    SUM(total_size) AS size,
                    MAX(sort_value) AS group_sort
             FROM (
                SELECT a.folder_id AS folder_id,
                       b.path AS path,
                       COALESCE(b.modified_at, b.created_at, 0) AS sort_value,
                       COUNT(*) AS cnt,
                       COALESCE(SUM({inner_size}), 0) AS total_size
                FROM afiles a
                JOIN visible_folders b ON a.folder_id = b.folder_id
                LEFT JOIN afiles lpv ON lpv.id = a.live_photo_video_id
                {file_joins}{file_where}
                GROUP BY a.folder_id
             ) agg
             GROUP BY COALESCE(path, 'unknown-folder')
             ORDER BY {order}"
        )
    } else {
        let inner = format!(
            "SELECT {group_id_expr} AS group_id, COUNT(*) AS count,
                    COALESCE(SUM({inner_size}), 0) AS size,
                    MAX({sort_expr}) AS group_sort
             FROM afiles a
             JOIN visible_folders b ON a.folder_id = b.folder_id
             LEFT JOIN afiles lpv ON lpv.id = a.live_photo_video_id
             {file_joins}{file_where}
             GROUP BY {group_id_expr}"
        );
        format!(
            "{visible_sql} SELECT group_id, group_id AS label, count, size FROM ({inner}) ORDER BY {order}"
        )
    };

    let mut all_params: Vec<Box<dyn ToSql>> = visible_params;
    all_params.extend(file_params);
    Some((sql, all_params))
}

fn query_groups_on_with_index(
    conn: &Connection,
    params: &QueryParams,
    search_index: bool,
) -> Result<Vec<QueryGroup>, String> {
    let Some((sql, all_params)) = build_group_query_parts(params, search_index) else {
        return Ok(Vec::new());
    };
    let final_params: Vec<&dyn ToSql> = all_params.iter().map(std::convert::AsRef::as_ref).collect();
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

pub(crate) fn resolve_folder_group(
    conn: &Connection,
    group_id: &str,
) -> Result<FolderGroupRef, String> {
    if group_id == "unknown-folder" {
        return Ok(FolderGroupRef::UnknownPathGroup);
    }
    let mut stmt = conn
        .prepare("SELECT id FROM afolders WHERE path = ?1 ORDER BY id")
        .map_err(|e| e.to_string())?;
    let ids = stmt
        .query_map(params![group_id], |row| row.get::<_, i64>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    if ids.is_empty() {
        Ok(FolderGroupRef::NoMatch)
    } else {
        Ok(FolderGroupRef::FolderIds(ids))
    }
}

fn folder_group_predicate(group_ref: &FolderGroupRef) -> (String, Vec<i64>) {
    match group_ref {
        FolderGroupRef::FolderIds(ids) if ids.len() == 1 => {
            ("a.folder_id = ?".to_string(), ids.clone())
        }
        FolderGroupRef::FolderIds(ids) if !ids.is_empty() => {
            let placeholders = std::iter::repeat_n("?", ids.len())
                .collect::<Vec<_>>()
                .join(",");
            (format!("a.folder_id IN ({placeholders})"), ids.clone())
        }
        FolderGroupRef::FolderIds(_) | FolderGroupRef::NoMatch => ("0".to_string(), Vec::new()),
        FolderGroupRef::UnknownPathGroup => (
            "(vf.path IS NULL OR vf.path = 'unknown-folder')".to_string(),
            Vec::new(),
        ),
    }
}

fn rewrite_group_order_clause(clause: &str) -> String {
    clause
        .replace("MAX(group_sort)", "group_sort")
        .replace("COUNT(*)", "count")
}

/// Aggregate groups directly instead of `SELECT DISTINCT` over all matching
/// files. Folder visibility is evaluated once per folder; grouping aggregates
/// indexed `folder_id` values and only de-duplicates face fan-out when needed.
pub(crate) fn query_groups_on(
    conn: &Connection,
    params: &QueryParams,
) -> Result<Vec<QueryGroup>, String> {
    query_groups_on_with_index(conn, params, search_index_available_on(conn))
}

fn group_cache_key(params: &QueryParams) -> String {
    let db_key = current_db_key().unwrap_or_default();
    let normalized = serde_json::to_string(params).unwrap_or_default();
    format!("{}|{}|{}", catalog_revision(), db_key, normalized)
}

fn cached_groups_for_key(key: &str) -> Option<Vec<QueryGroup>> {
    GROUP_QUERY_CACHE
        .lock()
        .ok()
        .and_then(|cache| {
            cache
                .iter()
                .find(|(cached_key, _)| cached_key == key)
                .map(|(_, groups)| groups.clone())
        })
}

fn store_cached_groups(key: String, groups: &[QueryGroup]) {
    if let Ok(mut cache) = GROUP_QUERY_CACHE.lock() {
        if cache.iter().any(|(cached_key, _)| *cached_key == key) {
            return;
        }
        if cache.len() >= GROUP_QUERY_CACHE_LIMIT {
            cache.clear();
        }
        cache.push((key, groups.to_vec()));
    }
}

/// Cached group aggregates keyed by catalog revision, database identity and
/// normalized query parameters. Bounded to [`GROUP_QUERY_CACHE_LIMIT`] entries
/// and cleared on every catalog write / library switch.
pub(crate) fn cached_query_groups_on(
    conn: &Connection,
    params: &QueryParams,
) -> Result<Vec<QueryGroup>, String> {
    let key = group_cache_key(params);
    if let Some(groups) = cached_groups_for_key(&key) {
        return Ok(groups);
    }
    let groups = query_groups_on(conn, params)?;
    store_cached_groups(key, &groups);
    Ok(groups)
}

pub(crate) fn cached_query_groups(params: &QueryParams) -> Result<Vec<QueryGroup>, String> {
    let conn = open_conn()?;
    cached_query_groups_on(&conn, params)
}

fn file_group_lookup_parts(
    conn: &Connection,
    params: &QueryParams,
    group_id: &str,
) -> Result<FileGroupLookupParts, String> {
    let search_index = search_index_available_on(conn);
    let (visible_sql, mut all_params) = visible_folder_cte(params, search_index);
    let (file_joins, mut conditions, file_params) =
        file_scope_parts(params, search_index, "vf");
    all_params.extend(file_params);

    let (group_condition, group_ids) = if params.group_by == GROUP_BY_FOLDER_PATH {
        let group_ref = resolve_folder_group(conn, group_id)?;
        folder_group_predicate(&group_ref)
    } else {
        (String::new(), Vec::new())
    };
    let group_condition = if params.group_by == GROUP_BY_FOLDER_PATH {
        group_condition
    } else {
        let (group_id_expr, _) =
            AFile::group_key_and_sort_expr(params.group_by, params.calendar_sort)
                .ok_or_else(|| "unsupported group".to_string())?;
        all_params.push(Box::new(group_id.to_string()));
        format!("{group_id_expr} = ?")
    };
    for id in group_ids {
        all_params.push(Box::new(id));
    }
    conditions.push(group_condition);
    let where_clause = where_from_conditions(&conditions);
    Ok((visible_sql, file_joins, where_clause, all_params))
}

fn build_grouped_file_ids_query(
    conn: &Connection,
    params: &QueryParams,
    group_id: &str,
) -> Result<Option<SqlWithParams>, String> {
    if AFile::group_key_and_sort_expr(params.group_by, params.calendar_sort).is_none() {
        return Ok(None);
    }
    let (visible_sql, file_joins, where_clause, all_params) =
        file_group_lookup_parts(conn, params, group_id)?;
    let query = format!(
        "{visible_sql}
         SELECT a.id
         FROM afiles a
         LEFT JOIN afolders b ON a.folder_id = b.id
         LEFT JOIN albums c ON b.album_id = c.id
         JOIN visible_folders vf ON a.folder_id = vf.folder_id
         {file_joins}{where_clause}
         GROUP BY a.id
         ORDER BY {}",
        AFile::build_order_clause(params)
    );
    Ok(Some((query, all_params)))
}

pub(crate) fn grouped_file_ids_on(
    conn: &Connection,
    params: &QueryParams,
    group_id: &str,
) -> Result<Vec<i64>, String> {
    let Some((query, all_params)) = build_grouped_file_ids_query(conn, params, group_id)? else {
        return Ok(Vec::new());
    };
    let final_params: Vec<&dyn ToSql> = all_params.iter().map(std::convert::AsRef::as_ref).collect();
    AFile::query_file_ids_on(conn, &query, &final_params)
}

fn build_grouped_files_slice_query(
    conn: &Connection,
    params: &QueryParams,
    group_id: &str,
    offset: i64,
    limit: i64,
) -> Result<Option<SqlWithParams>, String> {
    if limit <= 0 {
        return Ok(None);
    }
    if AFile::group_key_and_sort_expr(params.group_by, params.calendar_sort).is_none() {
        return Ok(None);
    }
    let (visible_sql, file_joins, where_clause, mut all_params) =
        file_group_lookup_parts(conn, params, group_id)?;

    let mut query = visible_sql;
    query.push(' ');
    query.push_str(&AFile::build_base_query());
    query.push_str(" JOIN visible_folders vf ON a.folder_id = vf.folder_id");
    query.push_str(&file_joins);
    query.push_str(&where_clause);
    query.push_str(" GROUP BY a.id");
    query.push_str(&format!(" ORDER BY {}", AFile::build_order_clause(params)));
    query.push_str(" LIMIT ? OFFSET ?");
    all_params.push(Box::new(limit));
    all_params.push(Box::new(offset));
    Ok(Some((query, all_params)))
}

pub(crate) fn grouped_files_slice_on(
    conn: &Connection,
    params: &QueryParams,
    group_id: &str,
    offset: i64,
    limit: i64,
) -> Result<Vec<AFile>, String> {
    let Some((query, all_params)) =
        build_grouped_files_slice_query(conn, params, group_id, offset, limit)?
    else {
        return Ok(Vec::new());
    };
    let final_params: Vec<&dyn ToSql> = all_params.iter().map(std::convert::AsRef::as_ref).collect();
    AFile::query_files_on(conn, &query, &final_params)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE albums(id INTEGER PRIMARY KEY, path TEXT, file_types INTEGER, small_image_filter INTEGER, excluded_folders TEXT, name TEXT);
             CREATE TABLE afolders(id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER DEFAULT 0, modified_at INTEGER, created_at INTEGER);
             CREATE TABLE afiles(
                id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT, name_pinyin TEXT, size INTEGER, file_type INTEGER,
                format_label TEXT, created_at INTEGER, modified_at INTEGER, inode INTEGER, taken_date INTEGER,
                width INTEGER, height INTEGER, duration INTEGER, icc_profile BLOB, color_space TEXT, bit_depth INTEGER,
                is_favorite INTEGER, rating INTEGER, culling_flag INTEGER, rotate INTEGER, comments TEXT,
                has_tags INTEGER, has_faces INTEGER, e_make TEXT, e_model TEXT, e_lens_make TEXT, e_lens_model TEXT,
                e_date_time TEXT, e_exposure_bias TEXT, e_exposure_time TEXT, e_f_number TEXT, e_focal_length TEXT,
                e_iso_speed TEXT, e_flash TEXT, e_orientation INTEGER, e_title TEXT, e_headline TEXT,
                e_description TEXT, e_artist TEXT, e_copyright TEXT, e_software TEXT,
                gps_latitude REAL, gps_longitude REAL, gps_altitude REAL,
                geo_name TEXT, geo_admin1 TEXT, geo_admin2 TEXT, geo_cc TEXT,
                embeds BLOB, last_scan_time INTEGER, content_identifier TEXT, media_subtype TEXT,
                live_photo_video_id INTEGER, motion_photo_offset INTEGER, cloud_only INTEGER DEFAULT 0,
                metadata_pending INTEGER DEFAULT 0, e_sublocation TEXT, e_city TEXT, e_state TEXT,
                e_country TEXT, e_country_code TEXT, added_at INTEGER DEFAULT 0
             );
             CREATE TABLE athumbs(file_id INTEGER);
             CREATE TABLE acollections_files(file_id INTEGER);
             CREATE INDEX idx_afiles_folder_agg ON afiles(folder_id, file_type, size, live_photo_video_id);
             CREATE INDEX idx_afiles_folder_id ON afiles(folder_id);
             CREATE INDEX idx_afolders_path ON afolders(path);
             CREATE INDEX idx_afolders_album_id ON afolders(album_id);
             INSERT INTO albums VALUES
                (1, '/root1', 7, 0, '[]', 'Root 1'),
                (2, '/root2', 7, 0, '[\"Excluded\"]', 'Root 2'),
                (3, '/root3', 3, 0, '[]', 'Root 3');
             INSERT INTO afolders(id,album_id,path,is_excluded_from_search,modified_at,created_at) VALUES
                (1, 1, '/root1/A', 0, 20, 10),
                (2, 1, '/root1/A/hidden', 1, 5, 5),
                (3, 1, '/root1/B', 0, 30, 10),
                (4, 2, '/root2/Excluded', 0, 10, 10),
                (5, 2, '/root2/Kept', 0, 15, 10),
                (6, 3, '/root3/C', 0, 25, 10),
                (8, 1, '/root1/A', 0, 20, 10),
                (9, 1, 'unknown-folder', 0, 18, 10);
             INSERT INTO afiles(id,folder_id,name,size,file_type,width,height,live_photo_video_id,rating,is_favorite,culling_flag,taken_date,created_at,modified_at,geo_name,geo_admin1,geo_cc,e_make,e_model,e_lens_model) VALUES
                (1, 1, 'f1.jpg', 100, 1, 1000, 1000, NULL, 5, 1, 0, 1000, 100, 100, 'Tokyo', 'Tokyo', 'JP', 'Canon', 'R5', 'RF 24-70'),
                (2, 1, 'f2.raw', 200, 3, 1000, 1000, NULL, 3, 0, 1, 2000, 100, 100, 'Kyoto', 'Kyoto', 'JP', 'Canon', 'R5', 'RF 24-70'),
                (3, 1, 'f3.jpg', 50, 1, 1000, 1000, 4, 0, 0, 0, 3000, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (4, 3, 'f4.mov', 10, 2, 0, 0, NULL, 0, 0, 0, 3000, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (5, 2, 'f5.jpg', 300, 1, 1000, 1000, NULL, 0, 0, 0, 4000, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (6, 3, 'f6.jpg', 70, 1, 1000, 1000, NULL, 0, 0, 0, 1500, 100, 100, 'Osaka', 'Osaka', 'JP', 'Sony', 'A7', 'FE 35'),
                (7, 3, 'f7.jpg', 80, 1, 1000, 1000, NULL, 4, 1, 2, 2500, 100, 100, 'Tokyo', 'Tokyo', 'JP', 'Sony', 'A7', 'FE 35'),
                (8, 8, 'f8.jpg', 90, 1, 1000, 1000, NULL, 1, 0, 0, 3500, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (9, 4, 'f9.jpg', 400, 1, 1000, 1000, NULL, 0, 0, 0, 1000, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (10, 5, 'f10.mp4', 500, 2, 0, 0, NULL, 2, 0, 0, 1200, 100, 100, 'Tokyo', 'Tokyo', 'JP', 'Canon', 'R5', 'RF 24-70'),
                (11, 6, 'f11.raw', 600, 3, 1000, 1000, NULL, 0, 0, 0, 1300, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (12, 6, 'f12.jpg', 110, 1, 1000, 1000, NULL, 0, 0, 0, 1400, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (13, NULL, 'f13.jpg', 120, 1, 1000, 1000, NULL, 0, 0, 0, 1200, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (14, 999, 'f14.jpg', 130, 1, 1000, 1000, NULL, 0, 0, 0, 1250, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (15, 1, 'f15.jpg', 140, 1, 1000, 1000, 16, 0, 0, 0, 3600, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (16, 1, 'f16.mov', 20, 2, 0, 0, NULL, 0, 0, 0, 3600, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL),
                (17, 9, 'f17.jpg', 150, 1, 1000, 1000, NULL, 0, 0, 0, 1700, 100, 100, NULL, NULL, NULL, NULL, NULL, NULL);",
        )
        .unwrap();
        conn
    }

    fn oracle(conn: &Connection, params: &QueryParams) -> Vec<QueryGroup> {
        let Some((group_id_expr, sort_expr)) =
            AFile::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Vec::new();
        };
        let (joins, where_clause, sql_params) =
            AFile::build_search_query_parts_with_index(params, false);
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
            AFile::group_order_clause(params),
            item_size = AFile::ITEM_SIZE_SQL
        );
        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        let mut stmt = conn.prepare(&sql).unwrap();
        stmt.query_map(&final_params[..], |row| {
            Ok(QueryGroup {
                id: row.get(0)?,
                label: row.get(1)?,
                count: row.get(2)?,
                size: row.get(3)?,
            })
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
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
            "rating": -1,
            "cullingFlag": -1,
            "tagId": 0,
            "personId": 0,
            "groupBy": 1
        }))
        .unwrap()
    }

    fn assert_equivalent(conn: &Connection, params: &QueryParams, label: &str) {
        let expected = oracle(conn, params);
        let actual = query_groups_on(conn, params).unwrap();
        assert_eq!(actual.len(), expected.len(), "{label}: group count");
        for (actual, expected) in actual.iter().zip(expected.iter()) {
            assert_eq!(actual.id, expected.id, "{label}: id");
            assert_eq!(actual.label, expected.label, "{label}: label");
            assert_eq!(actual.count, expected.count, "{label}: count for {}", expected.id);
            assert_eq!(actual.size, expected.size, "{label}: size for {}", expected.id);
        }
    }

    #[test]
    fn folder_grouping_matches_legacy_sql_across_sorts_and_filters() {
        let conn = schema();
        for folder_sort in 0..=3 {
            for sort_order in [0, 1] {
                let mut params = base_params();
                params.folder_sort = folder_sort;
                params.sort_order = sort_order;
                assert_equivalent(
                    &conn,
                    &params,
                    &format!("folder_sort={folder_sort} sort_order={sort_order}"),
                );
            }
        }
        let mut filters = Vec::new();
        let mut p = base_params();
        p.is_favorite = true;
        filters.push(("favorite", p));
        let mut p = base_params();
        p.rating = 0;
        filters.push(("rating=0", p));
        let mut p = base_params();
        p.rating = 5;
        filters.push(("rating=5", p));
        let mut p = base_params();
        p.search_file_type = 1;
        filters.push(("image_only", p));
        let mut p = base_params();
        p.search_file_type = 2;
        filters.push(("video_only", p));
        let mut p = base_params();
        p.start_date = 1000;
        p.end_date = 3000;
        filters.push(("date_range", p));
        let mut p = base_params();
        p.search_folder = "/root1/A".to_string();
        filters.push(("search_folder", p));
        let mut p = base_params();
        p.search_all_subfolders = "/root1".to_string();
        filters.push(("search_subfolders", p));
        for (label, params) in filters {
            assert_equivalent(&conn, &params, label);
        }
    }

    #[test]
    fn non_folder_grouping_matches_legacy_sql() {
        let conn = schema();
        for group_by in [2, 3, 4, 5, 6, 7, 8, 9, 10] {
            let mut params = base_params();
            params.group_by = group_by;
            assert_equivalent(&conn, &params, &format!("group_by={group_by}"));
        }
    }

    #[test]
    fn folder_group_lookup_uses_folder_ids_and_matches_legacy_ids() {
        let conn = schema();
        let params = base_params();
        let groups = query_groups_on(&conn, &params).unwrap();
        let group_ids: Vec<String> = groups.iter().map(|group| group.id.clone()).collect();
        assert!(group_ids.contains(&"/root1/A".to_string()));
        assert!(group_ids.contains(&"unknown-folder".to_string()));
        for group in &groups {
            let actual = grouped_file_ids_on(&conn, &params, &group.id).unwrap();
            let expected = legacy_group_file_ids(&conn, &params, &group.id);
            assert_eq!(actual, expected, "ids for group {}", group.id);
        }
        // A duplicate path resolves to every matching folder.
        let folder_ids = match resolve_folder_group(&conn, "/root1/A").unwrap() {
            FolderGroupRef::FolderIds(ids) => ids,
            _ => panic!("expected folder ids"),
        };
        assert_eq!(folder_ids, vec![1, 8]);
    }

    fn legacy_group_file_ids(conn: &Connection, params: &QueryParams, group_id: &str) -> Vec<i64> {
        let Some((group_id_expr, _)) =
            AFile::group_key_and_sort_expr(params.group_by, params.calendar_sort)
        else {
            return Vec::new();
        };
        let (joins, where_clause, mut sql_params) =
            AFile::build_search_query_parts_with_index(params, false);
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
        query.push_str(&format!(" ORDER BY {}", AFile::build_order_clause(params)));
        let final_params: Vec<&dyn ToSql> = sql_params.iter().map(std::convert::AsRef::as_ref).collect();
        AFile::query_file_ids_on(conn, &query, &final_params).unwrap()
    }

    #[test]
    fn cancelled_grouped_query_returns_none() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let fixture = crate::t_sqlite::scan_test_support::Catalog::new();
        let (_, folder) = fixture.album("cancel-groups", true);
        let conn = open_conn().unwrap();
        conn.execute(
            "INSERT INTO afiles(folder_id, name, size, file_type) VALUES(?1, 'a.jpg', 10, 1)",
            params![folder.id.unwrap()],
        )
        .unwrap();
        drop(conn);
        bump_catalog_revision();
        let params = base_params();

        let cancelled = Arc::new(AtomicBool::new(true));
        assert!(
            AFile::get_grouped_query_rows_cancellable(&params, 0, 10, Some(cancelled))
                .unwrap()
                .is_none()
        );

        let live = Arc::new(AtomicBool::new(false));
        let result = AFile::get_grouped_query_rows_cancellable(&params, 0, 10, Some(live))
            .unwrap()
            .expect("uncancelled query should return rows");
        assert!(result.total_item_count >= 1);

        // The pooled connection must not retain an armed progress handler.
        let conn = open_conn().unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM afiles", [], |row| row.get(0))
            .unwrap();
        assert!(count >= 1);
    }

    #[test]
    fn group_cache_invalidates_after_catalog_writes() {
        let fixture = crate::t_sqlite::scan_test_support::Catalog::new();
        let (_, folder) = fixture.album("cache-groups", true);
        let conn = open_conn().unwrap();
        conn.execute(
            "INSERT INTO afiles(folder_id, name, size, file_type) VALUES(?1, 'a.jpg', 10, 1)",
            params![folder.id.unwrap()],
        )
        .unwrap();
        bump_catalog_revision();
        let params = base_params();
        let before: i64 = cached_query_groups(&params)
            .unwrap()
            .iter()
            .map(|group| group.count)
            .sum();
        let revision = catalog_revision();
        let cached: i64 = cached_query_groups(&params)
            .unwrap()
            .iter()
            .map(|group| group.count)
            .sum();
        assert_eq!(cached, before);
        conn.execute(
            "INSERT INTO afiles(folder_id, name, size, file_type) VALUES(?1, 'b.jpg', 10, 1)",
            params![folder.id.unwrap()],
        )
        .unwrap();
        bump_catalog_revision();
        assert!(catalog_revision() > revision);
        let after: i64 = cached_query_groups(&params)
            .unwrap()
            .iter()
            .map(|group| group.count)
            .sum();
        assert_eq!(after, before + 1);
    }

    fn explain(conn: &Connection, sql: &str, params: &[Box<dyn ToSql>]) -> String {
        let final_params: Vec<&dyn ToSql> = params.iter().map(std::convert::AsRef::as_ref).collect();
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(&final_params[..], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        plan.join("\n")
    }

    #[test]
    fn folder_group_query_plan_avoids_temp_distinct_and_uses_folder_index() {
        let conn = schema();
        let params = base_params();
        let (sql, sql_params) = build_group_query_parts(&params, false).unwrap();
        let plan = explain(&conn, &sql, &sql_params);
        assert!(!plan.contains("USE TEMP B-TREE FOR DISTINCT"), "{plan}");
        assert!(plan.contains("MATERIALIZE visible_folders"), "{plan}");
        assert!(
            plan.contains("idx_afiles_folder_agg") || plan.contains("idx_afiles_folder_id"),
            "{plan}"
        );
        assert!(
            plan.contains("USING INDEX idx_afiles_folder_agg")
                || plan.contains("USING INDEX idx_afiles_folder_id"),
            "{plan}"
        );

        // Folder path search must use the path index inside the visible scope.
        let mut filtered = base_params();
        filtered.search_folder = "/root1/A".to_string();
        let (sql, sql_params) = build_group_query_parts(&filtered, false).unwrap();
        let plan = explain(&conn, &sql, &sql_params);
        assert!(plan.contains("idx_afolders_path"), "{plan}");

        // Group file lookup resolves the path to folder ids and seeks by folder_id.
        let (sql, sql_params) =
            build_grouped_file_ids_query(&conn, &params, "/root1/A").unwrap().unwrap();
        let plan = explain(&conn, &sql, &sql_params);
        assert!(
            plan.contains("idx_afiles_folder_agg") || plan.contains("idx_afiles_folder_id"),
            "{plan}"
        );
        assert!(!plan.contains("USE TEMP B-TREE FOR DISTINCT"), "{plan}");
    }

    #[test]
    fn folder_group_slice_matches_legacy_order_and_pagination() {
        let conn = schema();
        for sort_type in 0..=8 {
            let mut params = base_params();
            params.sort_type = sort_type;
            for sort_order in [0, 1] {
                params.sort_order = sort_order;
                let groups = query_groups_on(&conn, &params).unwrap();
                for group in &groups {
                    let expected = legacy_group_file_ids(&conn, &params, &group.id);
                    for (offset, limit) in [(0, 2), (1, 2), (2, 5), (0, 100)] {
                        let slice =
                            grouped_files_slice_on(&conn, &params, &group.id, offset, limit)
                                .unwrap();
                        let actual: Vec<i64> =
                            slice.iter().filter_map(|file| file.id).collect();
                        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(expected.len());
                        let end = start
                            .saturating_add(usize::try_from(limit).unwrap_or(usize::MAX))
                            .min(expected.len());
                        assert_eq!(
                            actual,
                            expected[start..end],
                            "sort_type={sort_type} sort_order={sort_order} group={} offset={offset} limit={limit}",
                            group.id
                        );
                    }
                }
            }
        }
    }
}
