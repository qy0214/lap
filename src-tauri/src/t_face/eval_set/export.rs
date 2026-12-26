//! Derive the evaluation set from the product state: the newest clustering
//! snapshot plus the current person assignment and human review markers.
//!
//! Nothing here touches a photo library; reading the catalog is enough.

use super::{LABELS_HEADER, LabelsMeta, sha256_hex, write_json};
use crate::t_face::dump::{DumpFace, write_dataset};
use crate::t_sqlite::{ClusterSnapshot, Person};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub db: PathBuf,
    pub out: PathBuf,
}

/// One face as the evaluation set sees it.
#[derive(Debug, Clone)]
pub struct EvaluationFace {
    pub face_index: usize,
    pub face_id: i64,
    pub file_id: i64,
    pub embedding: Vec<f32>,
    pub quality: f32,
    pub confidence: f32,
    pub person_id: i64,
    pub person_name: String,
    pub reviewed: bool,
    pub snapshot_cluster: Option<i64>,
    pub bbox: Option<String>,
    pub path: String,
}

/// What the export derived.
#[derive(Debug, Clone)]
pub struct EvaluationReport {
    pub faces: Vec<EvaluationFace>,
    pub scored_faces: usize,
    pub unreviewed_faces: usize,
    pub unassigned_faces: usize,
    pub over_merge_events: usize,
    pub under_merge_events: usize,
    pub source: String,
    pub snapshot: Option<ClusterSnapshot>,
    pub over_merge_details: Vec<Value>,
    pub under_merge_details: Vec<Value>,
    pub intervention_rate_per_1000: f64,
}

fn parse_embedding(blob: Option<Vec<u8>>) -> Vec<f32> {
    let Some(blob) = blob else {
        return Vec::new();
    };
    if blob.len() % 4 != 0 {
        return Vec::new();
    }
    blob.as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn clamp_f32(value: f64) -> f32 {
    value.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
}

fn parse_confidence(bbox: Option<&str>) -> f32 {
    let Some(bbox) = bbox else {
        return 0.0;
    };
    serde_json::from_str::<Value>(bbox)
        .ok()
        .and_then(|value| value.get("confidence").and_then(|v| v.as_f64()))
        .map(clamp_f32)
        .unwrap_or(0.0)
}

/// Derive the evaluation data from a catalog connection.
pub fn collect(conn: &Connection) -> Result<EvaluationReport, String> {
    let snapshot = Person::latest_cluster_snapshot_with_conn(conn)?;
    let snapshot_map: BTreeMap<i64, i64> = snapshot
        .as_ref()
        .map(|snap| snap.assignment.iter().copied().collect())
        .unwrap_or_default();

    let mut statement = conn
        .prepare(
            "SELECT f.id, f.file_id, f.embedding, f.bbox, f.person_id, p.name, p.reviewed_at,
                    al.path, b.path, a.name
             FROM faces f
             LEFT JOIN persons p ON p.id = f.person_id
             LEFT JOIN afiles a ON a.id = f.file_id
             LEFT JOIN afolders b ON b.id = a.folder_id
             LEFT JOIN albums al ON al.id = b.album_id
             ORDER BY f.id",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<Vec<u8>>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<String>>(9)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut faces = Vec::with_capacity(rows.len());
    let mut scored_faces = 0usize;
    let mut unreviewed_faces = 0usize;
    let mut unassigned_faces = 0usize;
    for (
        face_id,
        file_id,
        embedding_blob,
        bbox,
        person_id,
        person_name,
        reviewed_at,
        album_path,
        folder_path,
        file_name,
    ) in rows
    {
        let quality = bbox
            .as_deref()
            .map(crate::t_cluster::parse_face_quality)
            .unwrap_or(0.0);
        let confidence = parse_confidence(bbox.as_deref());
        let reviewed = person_id.is_some() && reviewed_at.is_some();
        match person_id {
            Some(_) if reviewed => scored_faces += 1,
            Some(_) => unreviewed_faces += 1,
            None => unassigned_faces += 1,
        }
        let path = match (album_path, folder_path, file_name) {
            (Some(album), Some(folder), Some(name)) => {
                format!("{}/{}/{}", album.trim_end_matches('/'), folder.trim_end_matches('/'), name)
            }
            (Some(album), _, Some(name)) => format!("{}/{}", album.trim_end_matches('/'), name),
            _ => String::new(),
        };
        faces.push(EvaluationFace {
            face_index: faces.len(),
            face_id,
            file_id,
            embedding: parse_embedding(embedding_blob),
            quality,
            confidence,
            person_id: person_id.unwrap_or(-1),
            person_name: person_name.unwrap_or_default(),
            reviewed,
            snapshot_cluster: snapshot_map.get(&face_id).copied(),
            bbox,
            path,
        });
    }

    // cluster id → the people its faces ended up in
    let mut cluster_to_people: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    // person id → the snapshot clusters its faces came from
    let mut person_to_clusters: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for face in &faces {
        let Some(cluster) = face.snapshot_cluster else {
            continue;
        };
        cluster_to_people
            .entry(cluster)
            .or_default()
            .insert(face.person_id);
        person_to_clusters
            .entry(face.person_id)
            .or_default()
            .insert(cluster);
    }
    // A snapshot cluster split across ≥2 people: the algorithm merged too
    // much (over-merge / 误合并) and the human separated it.
    let over_merge_details: Vec<Value> = cluster_to_people
        .iter()
        .filter(|(_, people)| people.len() > 1)
        .map(|(cluster, people)| json!({"cluster": cluster, "persons": people}))
        .collect();
    // One person holding faces from ≥2 snapshot clusters: the algorithm
    // split too much (under-merge / 漏合并) and the human joined it.
    let under_merge_details: Vec<Value> = person_to_clusters
        .iter()
        .filter(|(_, clusters)| clusters.len() > 1)
        .map(|(person, clusters)| json!({"person": person, "clusters": clusters}))
        .collect();
    let over_merge_events = over_merge_details.len();
    let under_merge_events = under_merge_details.len();
    // The denominator is the whole face set, not only the confirmed faces:
    // confirming fewer clusters must not inflate the intervention rate.
    let total_faces = faces.len();
    let intervention_rate_per_1000 = if total_faces > 0 {
        ((over_merge_events + under_merge_events) as f64 * 1000.0) / total_faces as f64
    } else {
        0.0
    };

    // Only a fully reviewed set is an accuracy source. An unreviewed person
    // or an unassigned face makes the labels partial.
    let source = if scored_faces > 0 && unreviewed_faces == 0 && unassigned_faces == 0 {
        "human"
    } else {
        "partial"
    };

    Ok(EvaluationReport {
        faces,
        scored_faces,
        unreviewed_faces,
        unassigned_faces,
        over_merge_events,
        under_merge_events,
        source: source.to_string(),
        snapshot,
        over_merge_details,
        under_merge_details,
        intervention_rate_per_1000,
    })
}

fn dense_person_ids(report: &EvaluationReport) -> BTreeMap<i64, u32> {
    let mut names: BTreeMap<(String, i64), i64> = BTreeMap::new();
    for face in &report.faces {
        if face.person_id >= 0 {
            names.insert(
                (face.person_name.to_lowercase(), face.person_id),
                face.person_id,
            );
        }
    }
    let mut dense = BTreeMap::new();
    for (index, (_, person_id)) in names.into_iter().enumerate() {
        dense.insert(person_id, u32::try_from(index + 1).unwrap_or(u32::MAX));
    }
    dense
}

/// Write the complete evaluation set into `out`.
pub fn write_evaluation_set(
    out: &Path,
    report: &EvaluationReport,
) -> Result<Value, String> {
    std::fs::create_dir_all(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let dense = dense_person_ids(report);
    let dump_faces: Vec<DumpFace> = report
        .faces
        .iter()
        .map(|face| {
            let identity = if face.person_id >= 0 {
                dense.get(&face.person_id).copied().unwrap_or(0)
            } else {
                0
            };
            DumpFace {
                group: identity,
                identity,
                file_index: u32::try_from(face.file_id).unwrap_or(u32::MAX),
                embedding: face.embedding.clone(),
                quality: face.quality,
                confidence: face.confidence,
                taken_date: 0,
            }
        })
        .collect();

    let dataset_path = out.join("dataset.bin");
    write_dataset(&dataset_path, &dump_faces)?;
    let dataset_bytes = std::fs::read(&dataset_path)
        .map_err(|e| format!("read dataset.bin: {e}"))?;
    let dataset_sha256 = sha256_hex(&dataset_bytes);

    let mut labels = String::from(LABELS_HEADER);
    labels.push('\n');
    let mut manifest = String::from("face_index\tface_id\tpath\tbbox\tcrop\tperson\tsnapshot_cluster\n");
    for face in &report.faces {
        let index = face.face_index;
        let person_label = if face.person_id >= 0 {
            dense.get(&face.person_id).copied().unwrap_or(0)
        } else {
            0
        };
        let (status, source) = if face.person_id < 0 {
            ("skip", "unreviewed")
        } else if face.reviewed {
            ("ok", "reviewed")
        } else {
            ("skip", "unreviewed")
        };
        labels.push_str(&format!(
            "{index}\t{person_label}\t{status}\t{source}\n"
        ));
        manifest.push_str(&format!(
            "{index}\t{}\t{}\t{}\t\t{}\t{}\n",
            face.face_id,
            face.path.replace('\t', " "),
            face.bbox.as_deref().unwrap_or("").replace('\t', " "),
            face.person_name.replace('\t', " "),
            face.snapshot_cluster.unwrap_or(-1),
        ));
    }
    std::fs::write(out.join("labels.tsv"), labels)
        .map_err(|e| format!("write labels.tsv: {e}"))?;
    std::fs::write(out.join("manifest.tsv"), manifest)
        .map_err(|e| format!("write manifest.tsv: {e}"))?;

    let snapshot_value = report.snapshot.as_ref().map(|snap| {
        json!({
            "id": snap.id,
            "created_at": snap.created_at,
            "threshold": snap.threshold,
            "embedding_model": snap.embedding_model,
            "face_count": snap.face_count,
            "assignment": snap.assignment,
        })
    });
    write_json(&out.join("snapshot.json"), &snapshot_value.unwrap_or(Value::Null))?;

    let meta = LabelsMeta {
        schema: 1,
        source: report.source.clone(),
        dataset_sha256: Some(dataset_sha256),
        snapshot_id: report.snapshot.as_ref().map(|snap| snap.id),
        embedding_model: report
            .snapshot
            .as_ref()
            .map(|snap| snap.embedding_model.clone()),
        threshold: report.snapshot.as_ref().map(|snap| snap.threshold),
        kappa: None,
    };
    write_json(
        &out.join("labels.meta.json"),
        &json!({
            "schema": meta.schema,
            "source": meta.source,
            "dataset_sha256": meta.dataset_sha256,
            "snapshot_id": meta.snapshot_id,
            "embedding_model": meta.embedding_model,
            "threshold": meta.threshold,
            "kappa": meta.kappa,
            "faces_total": report.faces.len(),
            "scored_faces": report.scored_faces,
            "unreviewed_faces": report.unreviewed_faces,
            "unassigned_faces": report.unassigned_faces,
            "coverage": {
                "detector_found_faces_only": true,
                "detection_recall_measured": false
            }
        }),
    )?;

    write_json(
        &out.join("interventions.json"),
        &json!({
            "over_merge_events": report.over_merge_events,
            "under_merge_events": report.under_merge_events,
            "intervention_rate_per_1000": report.intervention_rate_per_1000,
            "over_merge_details": report.over_merge_details,
            "under_merge_details": report.under_merge_details,
            "denominator": "all faces in the derived set"
        }),
    )?;

    Ok(json!({
        "source": report.source,
        "faces_total": report.faces.len(),
        "scored_faces": report.scored_faces,
        "unreviewed_faces": report.unreviewed_faces,
        "unassigned_faces": report.unassigned_faces,
        "over_merge_events": report.over_merge_events,
        "under_merge_events": report.under_merge_events,
        "intervention_rate_per_1000": report.intervention_rate_per_1000,
        "snapshot_id": meta.snapshot_id,
        "out": out.display().to_string()
    }))
}

pub fn run(options: &ExportOptions) -> Result<Value, String> {
    let conn = Connection::open_with_flags(&options.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("open {}: {e}", options.db.display()))?;
    let report = collect(&conn)?;
    write_evaluation_set(&options.out, &report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    /// A library with two clusters, one of them reviewed.
    fn fixture() -> (Connection, i64) {
        let conn = Connection::open_in_memory().expect("memory db");
        conn.execute_batch(
            "CREATE TABLE albums (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT);
             CREATE TABLE afolders (id INTEGER PRIMARY KEY AUTOINCREMENT, album_id INTEGER, name TEXT, path TEXT);
             CREATE TABLE afiles (id INTEGER PRIMARY KEY AUTOINCREMENT, folder_id INTEGER, name TEXT);
             CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0, reviewed_at INTEGER);
             CREATE TABLE faces (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER, bbox TEXT, embedding BLOB, person_id INTEGER, embedding_model TEXT);
             CREATE TABLE cluster_snapshots (id INTEGER PRIMARY KEY AUTOINCREMENT, created_at INTEGER NOT NULL, threshold REAL NOT NULL, embedding_model TEXT NOT NULL, face_count INTEGER NOT NULL, assignment TEXT NOT NULL);",
        )
        .expect("schema");
        conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'lib', 'D:/eval/library')", [])
            .expect("album");
        conn.execute("INSERT INTO afolders (id, album_id, name, path) VALUES (1, 1, 'shoot', 'D:/eval/library/shoot')", [])
            .expect("folder");
        conn.execute("INSERT INTO afiles (id, folder_id, name) VALUES (1, 1, 'a.jpg')", [])
            .expect("file");
        conn.execute("INSERT INTO persons (id, name, name_source) VALUES (1, 'Person 1', 1)", [])
            .expect("person");
        conn.execute("INSERT INTO persons (id, name, name_source) VALUES (2, 'Person 2', 1)", [])
            .expect("person");
        let bbox = r#"{"x":1.0,"y":2.0,"width":112.0,"height":112.0,"confidence":0.9,"landmarks":null}"#;
        let embedding: Vec<u8> = [0.1f32, 0.2, 0.3, 0.4]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        for (index, person) in [(1i64, 1i64), (2, 1), (3, 2)] {
            conn.execute(
                "INSERT INTO faces (id, file_id, bbox, embedding, person_id, embedding_model) VALUES (?1, 1, ?2, ?3, ?4, 'r50')",
                params![index, bbox, embedding, person],
            )
            .expect("face");
        }
        // The snapshot says face 3 was in cluster 1 with the others.
        conn.execute(
            "INSERT INTO cluster_snapshots (created_at, threshold, embedding_model, face_count, assignment) VALUES (1, 0.45, 'r50', 3, ?1)",
            params![r#"[{"face_id":1,"cluster":1},{"face_id":2,"cluster":1},{"face_id":3,"cluster":1}]"#],
        )
        .expect("snapshot");
        (conn, 1)
    }

    #[test]
    fn a_split_is_reported_as_an_over_merge_event() {
        let (conn, _) = fixture();
        let report = collect(&conn).expect("collect");
        // Person 2 holds a face that the clustering put in cluster 1, so the
        // human split one cluster into two: the algorithm over-merged.
        assert_eq!(report.over_merge_events, 1);
        assert_eq!(report.under_merge_events, 0);
    }

    #[test]
    fn an_unreviewed_person_is_not_scored() {
        let (conn, _) = fixture();
        let report = collect(&conn).expect("collect");
        assert_eq!(report.scored_faces, 0, "nobody confirmed a cluster yet");
        assert_eq!(report.unreviewed_faces, 3);
        assert_eq!(report.source, "partial");
    }

    #[test]
    fn a_confirmed_person_is_scored_but_not_human_until_all_are_confirmed() {
        let (conn, _) = fixture();
        conn.execute("UPDATE persons SET reviewed_at = 1 WHERE id = 1", [])
            .expect("confirm");
        let report = collect(&conn).expect("collect");
        assert_eq!(report.scored_faces, 2);
        assert_eq!(report.unreviewed_faces, 1);
        assert_eq!(report.source, "partial", "one cluster is still unreviewed");

        conn.execute("UPDATE persons SET reviewed_at = 1 WHERE id = 2", [])
            .expect("confirm");
        let report = collect(&conn).expect("collect");
        assert_eq!(report.scored_faces, 3);
        assert_eq!(report.unreviewed_faces, 0);
        assert_eq!(report.source, "human");
    }

    #[test]
    fn write_evaluation_set_writes_every_artifact() {
        let (conn, _) = fixture();
        conn.execute("UPDATE persons SET reviewed_at = 1", [])
            .expect("confirm");
        let report = collect(&conn).expect("collect");
        let dir = std::env::temp_dir().join(format!(
            "lap-eval-set-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        write_evaluation_set(&dir, &report).expect("write");
        for name in [
            "dataset.bin",
            "labels.tsv",
            "manifest.tsv",
            "snapshot.json",
            "labels.meta.json",
            "interventions.json",
        ] {
            assert!(dir.join(name).exists(), "missing {name}");
        }
        let meta: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("labels.meta.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(meta["source"], "human");
        assert_eq!(meta["coverage"]["detection_recall_measured"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
