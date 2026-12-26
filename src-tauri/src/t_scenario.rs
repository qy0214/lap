//! C: scenario clustering, decoupled from face identity.
//!
//! A scenario is a run of visible photos in the same folder context whose
//! capture timestamps are within `gap_secs` of each other. Folder names are
//! never parsed or used as labels; the title is only a local time range.

use rusqlite::Connection;
use serde::Serialize;

pub const DEFAULT_GAP_SECS: i64 = 30 * 60;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ScenarioCluster {
    pub id: u64,
    pub label: String,
    pub start_ts: i64,
    pub end_ts: i64,
    pub photo_count: usize,
    pub cover_file_id: i64,
    /// The real folder path of the scenario's rows, so the UI can open the
    /// folder view scoped to the scenario's time range.
    pub folder_path: String,
    pub folder_key: String,
}

fn format_range(start_ts: i64, end_ts: i64) -> String {
    let format = |ts: i64| -> String {
        chrono::DateTime::from_timestamp(ts, 0)
            .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "—".to_string())
    };
    if start_ts <= 0 {
        "Unknown capture time".to_string()
    } else if start_ts == end_ts {
        format(start_ts)
    } else {
        format!("{} – {}", format(start_ts), format(end_ts))
    }
}

/// Derive scenario clusters from a catalog connection without writing to it.
pub fn collect_scenarios(conn: &Connection, gap_secs: i64) -> Result<Vec<ScenarioCluster>, String> {
    let gap_secs = gap_secs.clamp(60, 24 * 3600);
    let visible_conditions = format!(
        "{} AND {} AND {}",
        crate::t_sqlite::AFile::album_filter_sql("a"),
        crate::t_sqlite::AFile::search_exclusion_condition("b"),
        crate::t_sqlite::AFile::live_photo_companion_exclusion_condition(),
    );
    let mut stmt = conn
        .prepare(&format!(
            "SELECT a.id, COALESCE(a.taken_date, 0), b.path, al.path
             FROM afiles a
             JOIN afolders b ON b.id = a.folder_id
             JOIN albums al ON al.id = b.album_id
             WHERE 1=1 {visible_conditions}
             ORDER BY a.taken_date ASC, b.path ASC, a.id ASC"
        ))
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut scenarios: Vec<ScenarioCluster> = Vec::new();
    for (file_id, taken_date, folder_path, album_root) in rows {
        let folder_key = crate::t_cluster::folder_prior_key(&folder_path, &album_root)
            .unwrap_or_else(|| folder_path.clone());
        let same_scenario = scenarios.last().is_some_and(|last| {
            if last.folder_key != folder_key {
                return false;
            }
            if taken_date <= 0 || last.start_ts <= 0 {
                return taken_date <= 0 && last.start_ts <= 0;
            }
            (taken_date - last.end_ts).abs() <= gap_secs
        });
        if same_scenario {
            let last_index = scenarios.len() - 1;
            let last = &mut scenarios[last_index];
            last.photo_count += 1;
            last.end_ts = last.end_ts.max(taken_date);
            last.start_ts = if last.start_ts > 0 {
                last.start_ts.min(taken_date)
            } else {
                taken_date
            };
            last.label = format_range(last.start_ts, last.end_ts);
        } else {
            scenarios.push(ScenarioCluster {
                id: (scenarios.len() + 1) as u64,
                label: format_range(taken_date, taken_date),
                start_ts: taken_date,
                end_ts: taken_date,
                photo_count: 1,
                cover_file_id: file_id,
                folder_path: folder_path.clone(),
                folder_key,
            });
        }
    }
    Ok(scenarios)
}

pub fn get_scenario_clusters(gap_secs: Option<i64>) -> Result<Vec<ScenarioCluster>, String> {
    let conn = crate::t_sqlite::open_conn()?;
    collect_scenarios(&conn, gap_secs.unwrap_or(DEFAULT_GAP_SECS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE albums (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT, file_types INTEGER DEFAULT 7, small_image_filter INTEGER DEFAULT 0, excluded_folders TEXT DEFAULT '[]');
             CREATE TABLE afolders (id INTEGER PRIMARY KEY AUTOINCREMENT, album_id INTEGER, name TEXT, path TEXT, is_excluded_from_search INTEGER DEFAULT 0);
             CREATE TABLE afiles (id INTEGER PRIMARY KEY AUTOINCREMENT, folder_id INTEGER, name TEXT, taken_date INTEGER, file_type INTEGER DEFAULT 1, width INTEGER DEFAULT 0, height INTEGER DEFAULT 0, live_photo_video_id INTEGER, is_excluded_from_search INTEGER DEFAULT 0, metadata_pending INTEGER DEFAULT 0, is_offline INTEGER DEFAULT 0, duration REAL DEFAULT 0);",
        )
        .unwrap();
        conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'lib', 'D:/lib')", [])
            .unwrap();
        conn.execute(
            "INSERT INTO afolders (id, album_id, name, path) VALUES (1, 1, 'A', 'D:/lib/A'), (2, 1, 'B', 'D:/lib/B')",
            [],
        )
        .unwrap();
        conn
    }

    fn insert(conn: &Connection, id: i64, folder: i64, taken: i64) {
        conn.execute(
            "INSERT INTO afiles (id, folder_id, name, taken_date) VALUES (?1, ?2, ?3, ?4)",
            params![id, folder, format!("{id}.jpg"), taken],
        )
        .unwrap();
    }

    #[test]
    fn scenarios_split_by_time_gap_and_folder_context() {
        let conn = fixture();
        insert(&conn, 1, 1, 1000);
        insert(&conn, 2, 1, 1200); // within 30 min -> same scenario
        insert(&conn, 3, 1, 5000); // far apart -> new scenario
        insert(&conn, 4, 2, 5100); // different folder -> new scenario
        insert(&conn, 5, 2, 0); // unknown capture time -> its own scenario
        let scenarios = collect_scenarios(&conn, DEFAULT_GAP_SECS).unwrap();
        assert_eq!(scenarios.len(), 4);
        let burst = scenarios.iter().find(|s| s.cover_file_id == 1).unwrap();
        assert_eq!(burst.photo_count, 2, "two close photos merge into one scenario");
        assert_eq!(burst.folder_key, "a");
        assert_eq!(scenarios.len(), 4);
        assert_eq!(
            scenarios.iter().find(|s| s.cover_file_id == 5).unwrap().label,
            "Unknown capture time"
        );
        assert_eq!(scenarios.iter().filter(|s| s.photo_count == 1).count(), 3);
    }
}
