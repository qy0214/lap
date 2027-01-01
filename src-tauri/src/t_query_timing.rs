//! Foreground query timing and lightweight parameter summaries.
//!
//! Heavy catalog queries are logged only when they are slow (or always for
//! grouped queries) so startup traces can show duplicate/redundant queries
//! without recording search terms or full file paths.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::t_sqlite::QueryParams;

const SLOW_QUERY_MS: u64 = 50;
const FOREGROUND_ACTIVE_WINDOW_MS: u64 = 1500;

static ACTIVE_FOREGROUND_QUERIES: AtomicUsize = AtomicUsize::new(0);
static LAST_FOREGROUND_ACTIVITY_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

/// Mark that a foreground query/operation just ran, so background maintenance
/// can yield for a short window.
pub fn note_foreground_query() {
    LAST_FOREGROUND_ACTIVITY_MS.store(now_ms(), Ordering::Relaxed);
}

/// True while a foreground query is running or one finished very recently.
pub fn foreground_query_active() -> bool {
    if ACTIVE_FOREGROUND_QUERIES.load(Ordering::Relaxed) > 0 {
        return true;
    }
    let last = LAST_FOREGROUND_ACTIVITY_MS.load(Ordering::Relaxed);
    last > 0 && now_ms().saturating_sub(last) < FOREGROUND_ACTIVE_WINDOW_MS
}

/// A parameter summary safe for logs: no search terms, no folder paths.
pub fn query_params_summary(params: &QueryParams) -> String {
    format!(
        "groupBy={} sortType={} sortOrder={} calendarSort={} folderSort={} categorySort={} \
         searchFileType={} isFavorite={} rating={} cullingFlag={} hasSearchFileName={} \
         hasSearchFolder={} hasSearchAllSubfolders={} hasTagFilter={} personId={} sceneId={} \
         hasDateRange={}",
        params.group_by,
        params.sort_type,
        params.sort_order,
        params.calendar_sort,
        params.folder_sort,
        params.category_sort,
        params.search_file_type,
        params.is_favorite,
        params.rating,
        params.culling_flag,
        !params.search_file_name.is_empty(),
        !params.search_folder.is_empty(),
        !params.search_all_subfolders.is_empty(),
        params.tag_filter.is_some() || params.tag_id > 0,
        params.person_id,
        params.scene_id,
        params.start_date != 0 || params.end_date != 0,
    )
}

/// A scope that records a query's duration and decrements the foreground count
/// on drop (including early returns / errors).
pub struct QueryScope {
    kind: &'static str,
    started: Instant,
    detail: String,
    finished: bool,
}

pub fn begin(kind: &'static str, detail: String) -> QueryScope {
    ACTIVE_FOREGROUND_QUERIES.fetch_add(1, Ordering::Relaxed);
    note_foreground_query();
    QueryScope {
        kind,
        started: Instant::now(),
        detail,
        finished: false,
    }
}

impl QueryScope {
    pub fn finish(mut self, rows: usize) {
        self.record(rows);
    }

    fn record(&mut self, rows: usize) {
        if self.finished {
            return;
        }
        self.finished = true;
        let previous = ACTIVE_FOREGROUND_QUERIES.fetch_sub(1, Ordering::Relaxed);
        note_foreground_query();
        if previous <= 1 {
            // Let paced background workers re-check foreground activity right
            // away instead of waiting out their pacing timeout.
            crate::t_background_pacer::notify_pacing_changed();
        }
        let duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let grouped = self.kind.starts_with("group");
        if grouped || duration_ms >= SLOW_QUERY_MS {
            crate::t_log::info(
                "query",
                &format!(
                    "kind={} detail={} duration_ms={} rows={}",
                    self.kind, self.detail, duration_ms, rows
                ),
            );
        }
    }
}

impl Drop for QueryScope {
    fn drop(&mut self) {
        self.record(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> QueryParams {
        serde_json::from_value(serde_json::json!({
            "searchFileName": "secret-query",
            "searchFileType": 0,
            "sortType": 0,
            "sortOrder": 0,
            "searchAllSubfolders": "",
            "searchFolder": "D:\\private\\secret",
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
            "tagId": 0,
            "personId": 0,
            "groupBy": 1
        }))
        .unwrap()
    }

    #[test]
    fn summary_reports_flags_without_sensitive_values() {
        let summary = query_params_summary(&params());
        assert!(summary.contains("groupBy=1"), "{summary}");
        assert!(summary.contains("hasSearchFolder=true"), "{summary}");
        assert!(summary.contains("hasSearchFileName=true"), "{summary}");
        assert!(!summary.contains("D:\\private\\secret"), "{summary}");
        assert!(!summary.contains("secret-query"), "{summary}");
    }

    #[test]
    fn foreground_scope_tracks_activity() {
        assert!(!foreground_query_active() || ACTIVE_FOREGROUND_QUERIES.load(Ordering::Relaxed) == 0);
        let before = ACTIVE_FOREGROUND_QUERIES.load(Ordering::Relaxed);
        let scope = begin("grouped_query", query_params_summary(&params()));
        assert!(ACTIVE_FOREGROUND_QUERIES.load(Ordering::Relaxed) > before);
        assert!(foreground_query_active());
        scope.finish(3);
        assert_eq!(ACTIVE_FOREGROUND_QUERIES.load(Ordering::Relaxed), before);
        note_foreground_query();
        assert!(foreground_query_active());
    }
}
