//! DB-level pipeline for a full clustering run: snapshot the human seed
//! decisions, run the pure clustering core, then persist the result without
//! discarding reviewed (confirmed / renamed / merged-into) persons.
//!
//! Pure algorithm code lives in the parent module; everything that touches the
//! catalog belongs here.

use super::*;
use rusqlite::params;
use std::collections::HashMap;

pub fn cluster_faces<F, C>(
    threshold: f32,
    auto_calibrate: bool,
    embedding_tag: &str,
    mut progress_fn: F,
    is_cancelled_fn: C,
) -> Result<usize, String>
where
    F: FnMut(ClusterProgress),
    C: Fn() -> bool,
{
    if is_cancelled_fn() {
        return Ok(0);
    }

    // 1. Snapshot existing assignments BEFORE touching the database so a
    // cancelled or failed run never wipes user-named people, and named people
    // act as must-not-link constraints.
    let assignments = Face::get_person_assignments()?;
    let mut face_to_custom_person: HashMap<i64, i64> = HashMap::new();
    let mut old_person_names: HashMap<i64, String> = HashMap::new();
    // Reviewed persons (confirmed / renamed / merged into) are seeds: their
    // faces carry a hard person label and are re-created verbatim after the
    // machine clustering instead of being rebuilt from it.
    let mut reviewed_person_ids: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for (face_id, person_id, name, name_source, reviewed_at) in assignments {
        if reviewed_at.is_some() {
            reviewed_person_ids.insert(person_id);
            // Reviewed persons also act as must-not-link constraints: faces of
            // two different reviewed persons can never become neighbours.
            face_to_custom_person.insert(face_id, person_id);
        }
        // Only user-authored names (source 0) are constraints. Auto names
        // (source 1) and folder-derived names (source 2) are recomputed.
        if name_source != 0 {
            continue;
        }
        if let Some(name) = name {
            if !name.trim().is_empty() && !is_generated_person_name(&name) {
                old_person_names.entry(person_id).or_insert_with(|| name.clone());
                face_to_custom_person.insert(face_id, person_id);
            }
        }
    }

    // 2. Get ALL faces for clustering —
    // (face_id, file_id, embedding_bytes, bbox, folder_path, album_root)
    // Cluster exactly the faces embedded by THIS run's profile: embeddings from
    // different models (mbf 512-d vs r50 1024-d) are not mutually comparable, so
    // mixing tags would be wrong — and hard-coding one tag silently returns an
    // empty set for every other profile.
    let mut slim_faces = Face::get_all_for_clustering_tagged(embedding_tag)?;
    let n = slim_faces.len();
    if n == 0 {
        // Nothing to cluster: the threshold the user asked for is still the
        // threshold that was in effect.
        record_cluster_outcome(ClusterOutcome {
            requested_threshold: threshold,
            effective_threshold: threshold,
            auto_calibrated: false,
        });
        return Ok(0);
    }

    // 3. Pre-parse embeddings, quality and person-named folder hints once
    let mut parsed_embeddings: Vec<Option<Vec<f32>>> = Vec::with_capacity(n);
    let mut qualities: Vec<f32> = Vec::with_capacity(n);
    let mut file_ids: Vec<i64> = Vec::with_capacity(n);
    let mut face_folder_keys: Vec<Option<usize>> = Vec::with_capacity(n);
    let mut folder_ids_by_path: HashMap<String, usize> = HashMap::new();
    let mut folder_parents: Vec<Option<usize>> = Vec::new();
    let mut folder_depths: Vec<u32> = Vec::new();
    for (_id, file_id, embedding_bytes, bbox, folder_path, album_root) in &mut slim_faces {
        parsed_embeddings.push(embedding_bytes.as_deref().and_then(parse_embedding));
        embedding_bytes.take();
        qualities.push(parse_face_quality(bbox));
        file_ids.push(*file_id);
        // Intern every ancestor folder of the relative path so nested
        // subfolders remain related in the folder tree without interpreting
        // any folder name.
        let folder_id = folder_prior_key(folder_path, album_root).and_then(|key| {
            let mut parent: Option<usize> = None;
            let mut prefix = String::new();
            for part in key.split('/').filter(|part| !part.is_empty()) {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                let id = if let Some(&existing) = folder_ids_by_path.get(&prefix) {
                    existing
                } else {
                    let id = folder_parents.len();
                    let depth = parent.map_or(1, |parent_id| folder_depths[parent_id] + 1);
                    folder_parents.push(parent);
                    folder_depths.push(depth);
                    folder_ids_by_path.insert(prefix.clone(), id);
                    id
                };
                parent = Some(id);
            }
            parent
        });
        face_folder_keys.push(folder_id);
    }
    let custom_person_ids: Vec<Option<i64>> = slim_faces
        .iter()
        .map(|(face_id, ..)| face_to_custom_person.get(face_id).copied())
        .collect();
    // P2-3: capture timestamps for the temporal-neighbourhood prior. A missing
    // or disabled column simply leaves all times absent (neutral prior).
    let mut times_by_file: HashMap<i64, i64> = HashMap::new();
    if let Ok(conn) = crate::t_sqlite::open_conn()
        && let Ok(mut stmt) =
            conn.prepare("SELECT id, taken_date FROM afiles WHERE taken_date IS NOT NULL AND taken_date > 0")
        && let Ok(rows) = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
    {
        for row in rows.flatten() {
            times_by_file.insert(row.0, row.1);
        }
    }
    let face_times: Vec<Option<i64>> = file_ids
        .iter()
        .map(|file_id| times_by_file.get(file_id).copied())
        .collect();

    // Similarity backend: when the app runs its models on an accelerator, the
    // clustering does the same for the dense similarity work. Any failure
    // falls back to the multi-threaded CPU engine.
    let embedding_dim = parsed_embeddings
        .iter()
        .filter_map(|embedding| embedding.as_ref())
        .next()
        .map_or(512, Vec::len);
    let backend = crate::t_cluster_sim::cached_provider()
        .filter(|kind| *kind != crate::t_ep::EpKind::Cpu);
    // A small library is faster on the CPU than on the accelerator, because
    // one session run costs more than the whole computation.
    let face_count = parsed_embeddings.len();
    let use_accelerator =
        backend.is_some_and(|_| crate::t_cluster_sim::gpu_pays_off(face_count, embedding_dim));
    let mut engine = crate::t_cluster_sim::build_engine(
        backend.filter(|_| use_accelerator),
        embedding_dim,
    );
    crate::t_log::info(
        "cluster",
        &format!(
            "similarity backend: {} ({} faces, accelerator {})",
            engine.kind().as_str(),
            face_count,
            if use_accelerator {
                "selected"
            } else {
                "skipped: library too small"
            }
        ),
    );

    // Pure pipeline (graph + Chinese Whispers + centroid merge + MIN_SAMPLES
    // filter), shared with the P0-1 offline evaluation harness. Naming and
    // persistence continue below. A cancelled run yields an empty cluster
    // list, which leaves the database untouched.
    let mut outcome = ClusterOutcome::default();
    let valid_clusters = cluster_embeddings_core(
        ClusterCoreInputs {
            embeddings: parsed_embeddings,
            qualities,
            file_ids,
            custom_person_ids: custom_person_ids.clone(),
            folder_keys: face_folder_keys,
            folder_parents,
            folder_depths,
            file_times: Some(face_times),
            auto_calibrate,
        },
        threshold,
        &mut outcome,
        &mut rand::thread_rng(),
        &mut progress_fn,
        &is_cancelled_fn,
        Some(engine.as_mut()),
    )?;
    record_cluster_outcome(outcome);
    if is_cancelled_fn() {
        return Ok(0);
    }
    let total_clusters = valid_clusters.len();

    // 9. Preserve user-given names: each old named person keeps their name on
    // the new cluster containing the largest share of their faces. Clusters
    // without a preserved user name stay "Person N"; folder names are never
    // used to name people.
    let mut cluster_names: Vec<Option<String>> = vec![None; total_clusters];
    let mut cluster_name_overlap: Vec<(i64, usize)> = vec![(-1, 0); total_clusters];
    let mut best_cluster_for_person: HashMap<i64, (usize, usize)> = HashMap::new();
    for (cluster_index, cluster) in valid_clusters.iter().enumerate() {
        let mut overlap: HashMap<i64, usize> = HashMap::new();
        for &face_index in cluster {
            if let Some(Some(person_id)) = custom_person_ids.get(face_index) {
                // Reviewed persons are recreated verbatim; carrying their name
                // onto a machine cluster would duplicate it.
                if reviewed_person_ids.contains(person_id) {
                    continue;
                }
                *overlap.entry(*person_id).or_insert(0) += 1;
            }
        }
        for (person_id, count) in overlap {
            let entry = best_cluster_for_person
                .entry(person_id)
                .or_insert((cluster_index, count));
            if count > entry.1 {
                *entry = (cluster_index, count);
            }
        }
    }
    let mut ordered_persons: Vec<(i64, (usize, usize))> =
        best_cluster_for_person.into_iter().collect();
    ordered_persons.sort_by_key(|(person_id, _)| *person_id);
    for (person_id, (cluster_index, count)) in ordered_persons {
        if reviewed_person_ids.contains(&person_id) {
            continue;
        }
        let Some(name) = old_person_names.get(&person_id) else {
            continue;
        };
        let count = count as i64;
        if count > cluster_name_overlap[cluster_index].0 {
            // If this cluster already carries another name, the displaced name
            // stays unused; its faces were merged into this cluster.
            cluster_name_overlap[cluster_index] = (count, person_id as usize);
            cluster_names[cluster_index] = Some(name.clone());
        }
    }

    // 10. Assign faces to persons in one transaction. The reset now happens
    // only after clustering succeeded, so cancelling preserves the old state.
    let total_assigned;
    {
        let conn = crate::t_sqlite::open_conn()?;
        conn.execute("BEGIN IMMEDIATE", [])
            .map_err(|e| e.to_string())?;

        // Reviewed (seed) persons are read inside the transaction so their
        // state cannot change between the read and the reset below.
        #[allow(clippy::type_complexity)]
        let seed_persons: Vec<(i64, Option<String>, i64, Option<i64>, Option<i64>)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT id, name, name_source, reviewed_at, created_at
                     FROM persons WHERE reviewed_at IS NOT NULL",
                )
                .map_err(|e| e.to_string())?;
            stmt.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
        };
        let seed_face_person: HashMap<i64, i64> = {
            let mut stmt = conn
                .prepare(
                    "SELECT f.id, f.person_id FROM faces f
                     JOIN persons p ON p.id = f.person_id
                     WHERE p.reviewed_at IS NOT NULL",
                )
                .map_err(|e| e.to_string())?;
            stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<HashMap<i64, i64>, _>>()
                .map_err(|e| e.to_string())?
        };

        let reset_result = conn
            .execute("UPDATE faces SET person_id = NULL", [])
            .and_then(|_| conn.execute("DELETE FROM persons", []));
        if let Err(error) = reset_result {
            let _ = conn.execute("ROLLBACK", []);
            return Err(error.to_string());
        }

        // Recreate the reviewed persons first, with their original ids, names,
        // and review markers: a human decision is never recomputed by the
        // machine. create_with_conn allocates MAX(id)+1, so later machine
        // persons cannot collide with a seed id.
        for (id, name, name_source, reviewed_at, created_at) in &seed_persons {
            let result = conn.execute(
                "INSERT INTO persons (id, name, name_source, reviewed_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, name, name_source, reviewed_at, created_at],
            );
            if let Err(error) = result {
                let _ = conn.execute("ROLLBACK", []);
                return Err(error.to_string());
            }
        }
        let mut assigned = seed_face_person.len();
        for (face_id, person_id) in &seed_face_person {
            if let Err(error) = Face::assign_to_person_with_conn(&conn, *face_id, *person_id) {
                let _ = conn.execute("ROLLBACK", []);
                return Err(error);
            }
        }

        for (cluster_idx, cluster_face_indices) in valid_clusters.iter().enumerate() {
            if is_cancelled_fn() {
                let _ = conn.execute("ROLLBACK", []);
                return Ok(0);
            }

            // Seed faces already belong to a reviewed person; the machine must
            // not reassign them. A cluster made entirely of seed faces creates
            // no person at all.
            let machine_faces: Vec<usize> = cluster_face_indices
                .iter()
                .copied()
                .filter(|&face_idx| !seed_face_person.contains_key(&slim_faces[face_idx].0))
                .collect();
            if machine_faces.is_empty() {
                continue;
            }

            progress_fn(ClusterProgress {
                phase: "assign".to_string(),
                current: cluster_idx + 1,
                total: total_clusters,
            });

            let person_name = cluster_names[cluster_idx]
                .clone()
                .unwrap_or_else(|| format!("Person {}", cluster_idx + 1));
            let name_source = if cluster_names[cluster_idx].is_some() { 0 } else { 1 };
            let person_id = match Person::create_with_conn(&conn, Some(&person_name), name_source) {
                Ok(id) => id,
                Err(error) => {
                    let _ = conn.execute("ROLLBACK", []);
                    return Err(error);
                }
            };

            for &face_idx in &machine_faces {
                if let Err(error) =
                    Face::assign_to_person_with_conn(&conn, slim_faces[face_idx].0, person_id)
                {
                    let _ = conn.execute("ROLLBACK", []);
                    return Err(error);
                }
                assigned += 1;
            }
        }
        conn.execute("COMMIT", []).map_err(|e| e.to_string())?;
        total_assigned = assigned;
    }

    // The clustering result is the state before any human correction. The
    // evaluation set is derived from it, so it has to be stored before the
    // user starts merging and splitting.
    if let Err(error) = Person::store_cluster_snapshot(threshold) {
        crate::t_log::lap_warn!("could not store the cluster snapshot: {error}");
    }

    drop(slim_faces);

    // 11. Generate thumbnails
    progress_fn(ClusterProgress {
        phase: "thumbnail".to_string(),
        current: 0,
        total: total_clusters,
    });
    Person::update_all_thumbnails()?;
    progress_fn(ClusterProgress {
        phase: "thumbnail".to_string(),
        current: total_clusters,
        total: total_clusters,
    });

    Ok(total_assigned)
}
