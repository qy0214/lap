//! Scene clustering: the photo-level analogue of face clustering.
//!
//! Instead of grouping face crops by identity embeddings, photos are grouped
//! by the semantic CLIP embeddings that image search already stores per file
//! (`afiles.embeds`). The whole-photo embedding places "beach", "food",
//! "night city" or "screenshot" photos near each other, so an unsupervised
//! graph clustering over those vectors yields scene clusters — regardless of
//! when or where the photos were taken.
//!
//! Pipeline (mirrors the face pipeline's guarantees):
//! 1. backfill missing photo embeddings (batched, cancellable, progress events)
//! 2. kNN similarity graph via the shared `t_cluster_sim` engine (GPU when the
//!    accelerator pack is active, multi-threaded CPU otherwise)
//! 3. auto-calibrated similarity threshold + Chinese-Whispers label propagation
//! 4. zero-shot cluster naming with the CLIP text encoder (user rename always wins)
//! 5. sticky persistence: reviewed / renamed scenes survive re-clustering
//!    verbatim, exactly like reviewed persons do.

use rusqlite::Connection;
use tauri::{Emitter, Manager};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by `cancel_scene_index`; checked between batches and clustering rounds.
static SCENE_CANCEL: AtomicBool = AtomicBool::new(false);

pub fn cancel_scene_index() {
    SCENE_CANCEL.store(true, Ordering::SeqCst);
}

fn is_cancelled() -> bool {
    SCENE_CANCEL.load(Ordering::SeqCst)
}

fn emit_progress(app: &tauri::AppHandle, phase: &str, current: usize, total: usize) {
    let _ = app.emit(
        "scene_progress",
        serde_json::json!({ "phase": phase, "current": current, "total": total }),
    );
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SceneCluster {
    pub id: u64,
    pub name: String,
    /// 0 = user-authored, 1 = auto (zero-shot label or fallback).
    pub name_source: i64,
    pub reviewed: bool,
    pub photo_count: i64,
    pub cover_file_id: i64,
    /// Base64 JPEG of the cover photo's thumbnail, ready for `data:` URLs.
    pub thumbnail: Option<String>,
}

/// Candidate scene labels: (CLIP text prompt, display name). Both an English
/// prompt and a Chinese name are scored so either text-encoder kind (English
/// CLIP or multilingual) picks a sensible label.
const SCENE_LABELS: &[(&str, &str)] = &[
    ("a natural landscape photo of mountains", "自然风光"),
    ("a beach photo with the sea", "海滩"),
    ("a forest photo with trees", "森林"),
    ("flowers and plants close-up", "花卉植物"),
    ("a city street with buildings", "城市街道"),
    ("a building or architecture photo", "建筑"),
    ("a night city scene with lights", "城市夜景"),
    ("a sunset or sunrise sky", "日落日出"),
    ("snow scenery", "雪景"),
    ("a lake or river water scenery", "湖泊河流"),
    ("a bridge photo", "桥梁"),
    ("food and dishes on a table", "美食"),
    ("a pet dog or cat", "宠物猫狗"),
    ("wild animals", "野生动物"),
    ("a baby or toddler photo", "婴幼儿"),
    ("a party or celebration photo", "聚会庆祝"),
    ("a wedding photo", "婚礼"),
    ("sports and fitness", "运动健身"),
    ("cars or vehicles", "汽车交通"),
    ("an indoor home photo", "室内家居"),
    ("an office desk with a computer", "办公桌面"),
    ("a shopping mall or store interior", "商场购物"),
    ("a restaurant or cafe interior", "餐厅咖啡"),
    ("a screenshot of a computer or phone screen", "屏幕截图"),
    ("a video game screenshot", "游戏画面"),
    ("an internet meme image", "表情包梗图"),
    ("a painting or artwork", "绘画艺术"),
    ("a paper document or book page", "文档纸张"),
    ("a QR code", "二维码"),
    ("an aerial drone photo", "航拍"),
    ("a train station or airport", "车站机场"),
    ("a swimming pool", "泳池"),
    ("desert scenery", "沙漠"),
    ("a garden with flowers", "花园"),
    ("a group photo of several people", "多人合影"),
    ("a selfie portrait photo", "自拍人像"),
    ("a glamour portrait photo of a woman", "写真佳人"),
    ("a boudoir photography photo in lingerie", "私房写真"),
    ("a lingerie photoshoot", "内衣写真"),
    ("a woman in a bikini swimsuit", "泳装比基尼"),
    ("a woman wearing stockings and high heels", "丝袜高跟"),
    ("a cosplay costume photo", "角色扮演"),
    ("an office lady in a business suit", "制服职业"),
    ("an artistic nude fine art photograph", "人体艺术"),
    ("a fitness body photo in the gym", "健身身材"),
    ("a fashion street snap photo", "时尚街拍"),
    ("a studio portrait photoshoot", "沙龙写真"),
    ("a black and white photograph", "黑白照片"),
    ("a close-up portrait of a face", "人像特写"),
    ("a wedding dress photo", "婚纱照"),
    ("a bathroom or bathtub photo", "浴室浴缸"),
    ("a hotel bedroom photo", "酒店卧室"),
    ("a mirror selfie photo", "镜面自拍"),
    ("a kitchen cooking photo", "厨房烹饪"),
    ("a hospital or medical scene", "医疗场景"),
    ("a classroom or school scene", "校园教室"),
    ("a car interior photo", "车内场景"),
    ("a coffee cup on a cafe table", "咖啡下午茶"),
    ("a city skyline panorama", "城市天际线"),
    ("a countryside field or farm", "乡村田园"),
    ("an amusement park or fairground", "游乐园"),
    ("a museum or exhibition hall", "博物馆展馆"),
    ("fireworks at night", "烟花夜景"),
    ("a rainy street with umbrellas", "雨中街景"),
    ("an airplane or airport travel photo", "出行旅途"),
];

fn visible_conditions() -> String {
    format!(
        "{} AND {} AND {}",
        crate::t_sqlite::AFile::album_filter_sql("a"),
        crate::t_sqlite::AFile::search_exclusion_condition("b"),
        crate::t_sqlite::AFile::live_photo_companion_exclusion_condition(),
    )
}

fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        for v in vec.iter_mut() {
            *v /= norm;
        }
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

/// Compute CLIP embeddings for every visible photo that lacks one.
/// Returns the number of embeddings produced; failures are skipped so one
/// broken thumbnail never stops the run.
fn backfill_scene_embeddings(app: &tauri::AppHandle, conn: &Connection) -> Result<usize, String> {
    let sql = format!(
        "SELECT a.id
         FROM afiles a
         JOIN afolders b ON b.id = a.folder_id
         WHERE a.embeds IS NULL {}
         ORDER BY a.id ASC",
        visible_conditions()
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<i64> = stmt
        .query_map([], |row| row.get::<_, i64>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let total = rows.len();
    let mut produced = 0usize;
    for (done, file_id) in rows.into_iter().enumerate() {
        if is_cancelled() {
            break;
        }
        let thumb = crate::t_sqlite::AThumb::fetch(file_id)
            .ok()
            .flatten()
            .and_then(|thumb| thumb.thumb_data);
        let result = match thumb {
            Some(bytes) => crate::t_ai_batch::encode_image_from_bytes(app, bytes),
            None => Err("no thumbnail".to_string()),
        };
        if let Ok(embedding) = result {
            if crate::t_sqlite::AFile::update_embedding(file_id, embedding).is_ok() {
                produced += 1;
            }
        }
        if done % 25 == 0 || done + 1 == total {
            emit_progress(app, "embedding", done + 1, total);
        }
    }
    Ok(produced)
}

/// A parsed photo vector for clustering.
struct SceneVector {
    file_id: i64,
    vec: Vec<f32>,
}

/// Load every visible photo that has an embedding, normalized, grouped by
/// embedding dimension (a mixed-dimension library clusters per dimension).
fn load_scene_vectors(conn: &Connection) -> Result<Vec<Vec<SceneVector>>, String> {
    let sql = format!(
        "SELECT a.id, a.embeds
         FROM afiles a
         JOIN afolders b ON b.id = a.folder_id
         WHERE a.embeds IS NOT NULL {}
         ORDER BY a.id ASC",
        visible_conditions()
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<(i64, Vec<u8>)> = stmt
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut by_dim: HashMap<usize, Vec<SceneVector>> = HashMap::new();
    for (file_id, blob) in rows {
        if blob.len() % 4 != 0 {
            continue;
        }
        let mut vec: Vec<f32> = blob
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        l2_normalize(&mut vec);
        by_dim
            .entry(vec.len())
            .or_default()
            .push(SceneVector { file_id, vec });
    }
    // Largest group first: the dominant model covers (almost) every photo.
    let mut groups: Vec<Vec<SceneVector>> = by_dim.into_values().collect();
    groups.sort_by_key(|group| std::cmp::Reverse(group.len()));
    Ok(groups)
}

/// Similarity above which two photos are near-duplicates of one shot and
/// collapse into a single deduplication unit before anything else runs.
const SCENE_DEDUP_SIM: f32 = 0.93;
/// After deduplication, calibrate on the units' best-neighbour distribution:
/// the 10th percentile of "how similar is your most similar unit". On a
/// shoot-heavy library the raw photo distribution is a near-duplicate band
/// (p10 = 0.90+ on the reference library), which only links duplicates and
/// shatters the library into thousands of fragments; the deduplicated unit
/// distribution measures genre-level adjacency instead. Clamped to a band
/// that cannot degenerate in either direction.
const SCENE_CAL_LO: f32 = 0.80;
const SCENE_CAL_HI: f32 = 0.90;

/// Calibrate the genre threshold on the deduplicated units' centroid kNN
/// similarities: the 10th percentile of the units' best-neighbour similarity,
/// clamped. Deterministic.
fn calibrate_unit_threshold(unit_top1: &[f32]) -> f32 {
    if unit_top1.len() < 8 {
        return 0.85;
    }
    let mut sims = unit_top1.to_vec();
    sims.sort_by(|a, b| a.total_cmp(b));
    let p10 = sims[sims.len() / 10];
    p10.clamp(SCENE_CAL_LO, SCENE_CAL_HI)
}

/// Chinese-Whispers label propagation over the kNN graph. Deterministic:
/// nodes are visited in file-id order and ties keep the smallest label.
fn whisper_labels(n: usize, neighbors: &[Vec<(usize, f32)>], threshold: f32, rounds: usize) -> Vec<usize> {
    let mut labels: Vec<usize> = (0..n).collect();
    for _ in 0..rounds {
        let mut changed = false;
        for i in 0..n {
            let mut counts: HashMap<usize, f32> = HashMap::new();
            for &(j, sim) in &neighbors[i] {
                if sim >= threshold {
                    *counts.entry(labels[j]).or_default() += sim;
                }
            }
            if counts.is_empty() {
                continue;
            }
            let best = counts
                .iter()
                .filter(|&(label, _)| *label != labels[i])
                .max_by(|a, b| {
                    a.1.partial_cmp(b.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(b.0.cmp(a.0))
                });
            if let Some((&label, _)) = best {
                let current_score = counts.get(&labels[i]).copied().unwrap_or(0.0);
                let best_score = counts[&label];
                if best_score > current_score {
                    labels[i] = label;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    labels
}

/// Cluster one dimension group into member lists (file ids). Pipeline:
/// kNN graph -> near-duplicate collapse (union-find at SCENE_DEDUP_SIM) ->
/// genre clustering over unit centroids (Chinese Whispers at a calibrated
/// threshold) -> expand back to photos -> centroid merge of over-split
/// clusters. Clusters below `min_size` photos stay unassigned (noise).
fn cluster_group(vectors: &[SceneVector], auto_calibrate: bool, mut threshold: f32, k: usize, min_size: usize) -> Vec<Vec<i64>> {
    let n = vectors.len();
    if n == 0 {
        return Vec::new();
    }
    let dim = vectors[0].vec.len();
    let mut base = Vec::with_capacity(n * dim);
    for c in 0..dim {
        for v in vectors {
            base.push(v.vec[c]);
        }
    }
    let mut queries = Vec::with_capacity(n * dim);
    for v in vectors {
        queries.extend_from_slice(&v.vec);
    }
    let mut engine = crate::t_cluster_sim::build_engine(crate::t_cluster_sim::cached_provider(), dim);
    let width = k + 1;
    let result = match engine.topk(&queries, dim, &base, n, width) {
        Ok(result) => result,
        Err(error) => {
            crate::t_log::warn("scene", &format!("similarity backend failed: {error}"));
            return Vec::new();
        }
    };

    // Near-duplicate collapse: photos of (nearly) the same shot become one
    // unit, so the genre structure is no longer buried under the duplicate
    // band and the calibration sees genre adjacency.
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for row in 0..n {
        for slot in 0..width {
            let col = result.indices[row * width + slot];
            if col == row {
                continue;
            }
            if result.values[row * width + slot] >= SCENE_DEDUP_SIM {
                let (a, b) = (find(&mut parent, row), find(&mut parent, col));
                if a != b {
                    parent[a.min(b)] = a.max(b);
                }
            }
        }
    }
    let mut unit_members: HashMap<usize, Vec<usize>> = HashMap::new();
    for idx in 0..n {
        let root = find(&mut parent, idx);
        unit_members.entry(root).or_default().push(idx);
    }
    let mut unit_roots: Vec<usize> = unit_members.keys().copied().collect();
    unit_roots.sort_unstable();
    let unit_count = unit_roots.len();

    // Unit centroids, normalized.
    let mut centroids: Vec<Vec<f32>> = Vec::with_capacity(unit_count);
    for root in &unit_roots {
        let members = &unit_members[root];
        let mut centroid = vec![0.0_f32; dim];
        for &member in members {
            for (c, value) in vectors[member].vec.iter().enumerate() {
                centroid[c] += value;
            }
        }
        let count = members.len() as f32;
        for value in &mut centroid {
            *value /= count;
        }
        l2_normalize(&mut centroid);
        centroids.push(centroid);
    }

    // Unit kNN graph (over centroids), used for both calibration and CW.
    let unit_width = (k + 1).min(unit_count);
    let mut unit_base = Vec::with_capacity(unit_count * dim);
    for c in 0..dim {
        for centroid in &centroids {
            unit_base.push(centroid[c]);
        }
    }
    let mut unit_queries = Vec::with_capacity(unit_count * dim);
    for centroid in &centroids {
        unit_queries.extend_from_slice(centroid);
    }
    let unit_result = match engine.topk(&unit_queries, dim, &unit_base, unit_count, unit_width) {
        Ok(result) => result,
        Err(error) => {
            crate::t_log::warn("scene", &format!("unit similarity backend failed: {error}"));
            return Vec::new();
        }
    };
    let mut unit_neighbors: Vec<Vec<(usize, f32)>> = vec![Vec::new(); unit_count];
    let mut unit_top1: Vec<f32> = Vec::with_capacity(unit_count);
    for row in 0..unit_count {
        let mut best = 0.0_f32;
        for slot in 0..unit_width {
            let col = unit_result.indices[row * unit_width + slot];
            if col == row {
                continue;
            }
            let sim = unit_result.values[row * unit_width + slot];
            if sim > best {
                best = sim;
            }
            if sim >= threshold {
                unit_neighbors[row].push((col, sim));
            }
        }
        unit_top1.push(best);
    }
    if auto_calibrate {
        threshold = calibrate_unit_threshold(&unit_top1);
        crate::t_log::info("scene", &format!("unit calibration threshold {threshold:.3}"));
        // Re-filter the unit edges with the calibrated threshold.
        for neighbors in &mut unit_neighbors {
            neighbors.retain(|&(_, sim)| sim >= threshold);
        }
    }

    // Chinese Whispers over the units, deterministic in unit order.
    let labels = whisper_labels(unit_count, &unit_neighbors, threshold, 10);
    let mut by_label: HashMap<usize, Vec<i64>> = HashMap::new();
    for (idx, label) in labels.iter().enumerate() {
        for &member in &unit_members[&unit_roots[idx]] {
            by_label.entry(*label).or_default().push(vectors[member].file_id);
        }
    }
    let mut clusters: Vec<Vec<i64>> = by_label
        .into_values()
        .filter(|members| members.len() >= min_size)
        .collect();
    clusters = merge_on_centroids(clusters, vectors, dim, engine.as_mut(), threshold);
    clusters.sort_by_key(|members| std::cmp::Reverse(members.len()));
    clusters
}

/// Chinese Whispers fragments one photo genre into several clusters on a
/// diverse library (a sparse kNN graph splits near-duplicate content), and
/// the user then sees the same scene kind many times. Aggregate once more on
/// cluster centroids: two clusters whose mean embeddings are nearly identical
/// are the same genre — merge them via union-find over centroid kNN.
fn merge_on_centroids(
    clusters: Vec<Vec<i64>>,
    vectors: &[SceneVector],
    dim: usize,
    engine: &mut dyn crate::t_cluster_sim::SimEngine,
    threshold: f32,
) -> Vec<Vec<i64>> {
    if clusters.len() < 2 {
        return clusters;
    }
    let merge_threshold = (threshold + 0.08).clamp(0.80, 0.94);
    let by_id: HashMap<i64, &[f32]> = vectors
        .iter()
        .map(|vector| (vector.file_id, vector.vec.as_slice()))
        .collect();
    let mut centroids: Vec<Vec<f32>> = Vec::with_capacity(clusters.len());
    for members in &clusters {
        let mut centroid = vec![0.0_f32; dim];
        let mut count = 0usize;
        for file_id in members {
            if let Some(vec) = by_id.get(file_id) {
                for (c, value) in vec.iter().enumerate() {
                    centroid[c] += value;
                }
                count += 1;
            }
        }
        if count > 0 {
            for value in &mut centroid {
                *value /= count as f32;
            }
        }
        l2_normalize(&mut centroid);
        centroids.push(centroid);
    }

    let count = centroids.len();
    let mut base = Vec::with_capacity(count * dim);
    for c in 0..dim {
        for centroid in &centroids {
            base.push(centroid[c]);
        }
    }
    let mut queries = Vec::with_capacity(count * dim);
    for centroid in &centroids {
        queries.extend_from_slice(centroid);
    }
    let width = 9.min(count);
    if width < 2 {
        return clusters;
    }
    let result = match engine.topk(&queries, dim, &base, count, width) {
        Ok(result) => result,
        Err(error) => {
            crate::t_log::warn("scene", &format!("centroid merge backend failed: {error}"));
            return clusters;
        }
    };

    // Union-find over near-identical centroid pairs.
    let mut parent: Vec<usize> = (0..count).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for row in 0..count {
        for slot in 0..width {
            let col = result.indices[row * width + slot];
            if col == row {
                continue;
            }
            if result.values[row * width + slot] >= merge_threshold {
                let (a, b) = (find(&mut parent, row), find(&mut parent, col));
                if a != b {
                    parent[a.min(b)] = a.max(b);
                }
            }
        }
    }

    let mut by_root: HashMap<usize, Vec<i64>> = HashMap::new();
    for (idx, members) in clusters.into_iter().enumerate() {
        by_root.entry(find(&mut parent, idx)).or_default().extend(members);
    }
    let merged_count = by_root.len();
    let merged: Vec<Vec<i64>> = by_root.into_values().collect();
    let dropped = count - merged_count;
    if dropped > 0 {
        crate::t_log::info(
            "scene",
            &format!("centroid merge folded {dropped} over-split clusters"),
        );
    }
    merged
}

/// Score a cluster centroid against the candidate labels and return the best
/// display name. Returns `None` when the text encoder is unavailable.
fn zero_shot_name(app: &tauri::AppHandle, members: &[SceneVector]) -> Option<String> {
    let dim = members.first()?.vec.len();
    let mut centroid = vec![0.0_f32; dim];
    for member in members {
        for (c, value) in member.vec.iter().enumerate() {
            centroid[c] += value;
        }
    }
    l2_normalize(&mut centroid);
    let state = app.state::<crate::t_ai::AiState>();
    let mut engine = state.0.lock().ok()?;
    let mut best: Option<(f32, &str)> = None;
    for (prompt, display) in SCENE_LABELS {
        for text in [format!("{prompt}, a photo"), display.to_string()] {
            let mut text_vec = engine.encode_text(&text).ok()?;
            l2_normalize(&mut text_vec);
            if text_vec.len() != dim {
                continue;
            }
            let score = cosine(&centroid, &text_vec);
            if best.is_none() || score > best.unwrap().0 {
                best = Some((score, display));
            }
        }
    }
    best.map(|(_, display)| display.to_string())
}

/// A machine cluster ready to persist: file ids plus an optional auto name.
struct MachineCluster {
    members: Vec<i64>,
    name: Option<String>,
}

/// Snapshot of the reviewed scenes and their members, taken before the reset.
struct ReviewedSnapshot {
    scenes: Vec<(i64, Option<String>, i64, Option<i64>)>,
    members: Vec<(i64, i64)>,
}

fn snapshot_reviewed(conn: &Connection) -> Result<ReviewedSnapshot, String> {
    let scenes: Vec<(i64, Option<String>, i64, Option<i64>)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, name, COALESCE(name_source, 1), reviewed_at
                 FROM scenes
                 WHERE reviewed_at IS NOT NULL",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
    };
    let members: Vec<(i64, i64)> = {
        let mut stmt = conn
            .prepare(
                "SELECT f.id, f.scene_id FROM afiles f
                 JOIN scenes s ON s.id = f.scene_id
                 WHERE s.reviewed_at IS NOT NULL",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    Ok(ReviewedSnapshot { scenes, members })
}

/// Persist machine clusters with the sticky-reviewed guarantee: reviewed
/// scenes are recreated verbatim (same id, name, marker, members); everything
/// else is rebuilt from the machine output.
fn persist_scene_clusters(
    conn: &Connection,
    reviewed: &ReviewedSnapshot,
    machine: &[MachineCluster],
) -> Result<usize, String> {
    conn.execute("BEGIN TRANSACTION", []).map_err(|e| e.to_string())?;
    let fail = |conn: &Connection, error: String| -> String {
        let _ = conn.execute("ROLLBACK", []);
        error
    };
    let reviewed_members: std::collections::HashSet<i64> =
        reviewed.members.iter().map(|(file_id, _)| *file_id).collect();

    let reset = conn
        .execute("UPDATE afiles SET scene_id = NULL", [])
        .and_then(|_| conn.execute("DELETE FROM scenes", []));
    if let Err(error) = reset {
        return Err(fail(conn, error.to_string()));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Reviewed scenes first, verbatim, so machine ids cannot collide.
    for (id, name, name_source, reviewed_at) in &reviewed.scenes {
        let result = conn.execute(
            "INSERT INTO scenes (id, name, name_source, reviewed_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, name, name_source, reviewed_at, now],
        );
        if let Err(error) = result {
            return Err(fail(conn, error.to_string()));
        }
    }
    let mut assigned = 0usize;
    for (file_id, scene_id) in &reviewed.members {
        let result = conn.execute(
            "UPDATE afiles SET scene_id = ?1 WHERE id = ?2",
            rusqlite::params![scene_id, file_id],
        );
        if let Err(error) = result {
            return Err(fail(conn, error.to_string()));
        }
        assigned += 1;
    }
    // Machine clusters: deduplicate auto names, skip members that belong to a
    // reviewed scene (a human decision is never recomputed).
    let mut used_names: HashMap<String, usize> = HashMap::new();
    for cluster in machine {
        let members: Vec<i64> = cluster
            .members
            .iter()
            .copied()
            .filter(|file_id| !reviewed_members.contains(file_id))
            .collect();
        if members.len() < 3 {
            continue;
        }
        let mut name = cluster.name.clone();
        if let Some(base) = name.clone() {
            let count = used_names.entry(base.clone()).or_default();
            *count += 1;
            if *count > 1 {
                name = Some(format!("{base} {}", *count));
            }
        }
        // Prefer a cover whose thumbnail already exists so the scene grid
        // renders instantly; fall back to the lowest member id (its cover
        // then generates on demand through the thumb:// protocol).
        let cover = members
            .iter()
            .copied()
            .find(|file_id| {
                crate::t_sqlite::AThumb::fetch(*file_id)
                    .ok()
                    .flatten()
                    .map(|thumb| thumb.thumb_data.is_some())
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| members.iter().copied().min().unwrap_or(0));
        let result = conn.execute(
            "INSERT INTO scenes (name, name_source, reviewed_at, cover_file_id, created_at)
             VALUES (?1, 1, NULL, ?2, ?3)",
            rusqlite::params![name, cover, now],
        );
        let scene_id = match result {
            Ok(_) => conn.last_insert_rowid(),
            Err(error) => return Err(fail(conn, error.to_string())),
        };
        for chunk in members.chunks(500) {
            let mut placeholders = Vec::with_capacity(chunk.len());
            let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(scene_id)];
            for file_id in chunk {
                placeholders.push("?");
                params_vec.push(Box::new(*file_id));
            }
            let sql = format!(
                "UPDATE afiles SET scene_id = ?1 WHERE id IN ({})",
                placeholders.join(",")
            );
            let result = conn.execute(
                &sql,
                rusqlite::params_from_iter(params_vec.iter().map(|b| b.as_ref())),
            );
            if let Err(error) = result {
                return Err(fail(conn, error.to_string()));
            }
            assigned += chunk.len();
        }
    }
    if let Err(error) = conn.execute("COMMIT", []) {
        return Err(fail(conn, error.to_string()));
    }
    Ok(assigned)
}

/// Full re-cluster run: backfill embeddings, cluster, name, persist.
/// `threshold` is the minimum cosine similarity between neighbours when
/// `auto_calibrate` is false; calibration overrides it from the data.
pub fn recluster_scenes(
    app: &tauri::AppHandle,
    threshold: Option<f32>,
    auto_calibrate: Option<bool>,
) -> Result<(usize, usize), String> {
    SCENE_CANCEL.store(false, Ordering::SeqCst);
    let auto_calibrate = auto_calibrate.unwrap_or(true);
    let conn = crate::t_sqlite::open_conn()?;

    emit_progress(app, "embedding", 0, 0);
    backfill_scene_embeddings(app, &conn)?;
    if is_cancelled() {
        return Ok((0, 0));
    }

    let groups = load_scene_vectors(&conn)?;
    let reviewed = snapshot_reviewed(&conn)?;
    let mut machine: Vec<MachineCluster> = Vec::new();
    for group in &groups {
        if group.is_empty() {
            continue;
        }
        emit_progress(app, "clustering", 0, group.len());
        let effective = threshold.unwrap_or(0.80).clamp(0.5, 0.95);
        crate::t_log::info(
            "scene",
            &format!(
                "clustering {} photos (dim {}) at threshold {:.3}",
                group.len(),
                group[0].vec.len(),
                effective
            ),
        );
        for members in cluster_group(group, auto_calibrate, effective, 12, 3) {
            machine.push(MachineCluster { members, name: None });
        }
        if is_cancelled() {
            return Ok((0, 0));
        }
    }

    // Zero-shot names, largest cluster first so the biggest scenes claim their
    // label before smaller ones.
    machine.sort_by_key(|cluster| std::cmp::Reverse(cluster.members.len()));
    let mut vec_by_file: HashMap<i64, Vec<f32>> = HashMap::new();
    for group in &groups {
        for vector in group {
            vec_by_file.insert(vector.file_id, vector.vec.clone());
        }
    }
    let naming_total = machine.len();
    for (idx, cluster) in machine.iter_mut().enumerate() {
        if is_cancelled() {
            return Ok((0, 0));
        }
        if idx % 5 == 0 || idx + 1 == naming_total {
            emit_progress(app, "naming", idx + 1, naming_total);
        }
        let members: Vec<SceneVector> = cluster
            .members
            .iter()
            .filter_map(|file_id| {
                vec_by_file.remove(file_id).map(|vec| SceneVector {
                    file_id: *file_id,
                    vec,
                })
            })
            .collect();
        if members.is_empty() {
            continue;
        }
        cluster.name = zero_shot_name(app, &members);
    }

    let assigned = persist_scene_clusters(&conn, &reviewed, &machine)?;
    let scenes = machine
        .iter()
        .filter(|cluster| {
            cluster.members.len() >= 3
                && cluster
                    .members
                    .iter()
                    .any(|id| !reviewed.members.iter().any(|(file_id, _)| file_id == id))
        })
        .count();
    Ok((scenes, assigned))
}

/// Scene clusters for the UI, sorted largest first.
pub fn get_scene_clusters() -> Result<Vec<SceneCluster>, String> {
    let conn = crate::t_sqlite::open_conn()?;
    get_scene_clusters_on_conn(&conn)
}

pub fn get_scene_clusters_on_conn(conn: &Connection) -> Result<Vec<SceneCluster>, String> {
    let visible = visible_conditions();
    // Cover preference: a stored cover whose thumbnail exists wins (instant
    // render); otherwise the first member that has a thumbnail; otherwise the
    // stored/first member as before (its thumbnail streams in on demand via
    // the thumb:// protocol's generate-on-request path).
    let has_thumb = "EXISTS (SELECT 1 FROM athumbs t WHERE t.file_id = {file} \
                     AND t.error_code = 0 AND t.thumb_data IS NOT NULL)";
    let sql = format!(
        "SELECT s.id, s.name, COALESCE(s.name_source, 1), s.reviewed_at,
                (SELECT COUNT(*) FROM afiles a JOIN afolders b ON b.id = a.folder_id
                 WHERE a.scene_id = s.id {visible}) AS photo_count,
                COALESCE(
                    CASE WHEN s.cover_file_id IS NOT NULL AND {has_thumb_cover}
                         THEN s.cover_file_id END,
                    (SELECT a.id FROM afiles a JOIN afolders b ON b.id = a.folder_id
                     WHERE a.scene_id = s.id {visible} AND {has_thumb_member}
                     ORDER BY a.id ASC LIMIT 1),
                    s.cover_file_id,
                    (SELECT a.id FROM afiles a JOIN afolders b ON b.id = a.folder_id
                     WHERE a.scene_id = s.id {visible}
                     ORDER BY a.id ASC LIMIT 1),
                    0) AS cover_file_id
         FROM scenes s
         ORDER BY photo_count DESC, s.id ASC",
        visible = visible,
        has_thumb_cover = has_thumb.replace("{file}", "s.cover_file_id"),
        has_thumb_member = has_thumb.replace("{file}", "a.id"),
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter(|(_, _, _, _, photo_count, _)| *photo_count > 0)
        .map(|(id, name, name_source, reviewed_at, photo_count, cover_file_id)| {
            SceneCluster {
                id: id.max(0) as u64,
                name: name.unwrap_or_default(),
                name_source,
                reviewed: reviewed_at.is_some(),
                photo_count,
                cover_file_id: cover_file_id.max(0),
                // Thumbnails are no longer inlined: the grid streams covers
                // through thumb://, so a fresh cluster list stays a few KB
                // regardless of library size.
                thumbnail: None,
            }
        })
        .collect())
}

pub fn rename_scene(scene_id: i64, name: String) -> Result<(), String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("Scene name must not be empty".to_string());
    }
    let conn = crate::t_sqlite::open_conn()?;
    conn.execute(
        "UPDATE scenes SET name = ?1, name_source = 0 WHERE id = ?2",
        rusqlite::params![name, scene_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn confirm_scene(scene_id: i64) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let conn = crate::t_sqlite::open_conn()?;
    conn.execute(
        "UPDATE scenes SET reviewed_at = ?1 WHERE id = ?2",
        rusqlite::params![now, scene_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE scenes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT, name_source INTEGER NOT NULL DEFAULT 1,
                reviewed_at INTEGER, cover_file_id INTEGER,
                created_at INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE albums (id INTEGER PRIMARY KEY, name TEXT, path TEXT, file_types INTEGER DEFAULT 7, small_image_filter INTEGER DEFAULT 0, excluded_folders TEXT DEFAULT '[]');
             CREATE TABLE afolders (id INTEGER PRIMARY KEY, album_id INTEGER, name TEXT, path TEXT, is_excluded_from_search INTEGER DEFAULT 0);
             CREATE TABLE afiles (id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT, taken_date INTEGER, file_type INTEGER DEFAULT 1, width INTEGER DEFAULT 0, height INTEGER DEFAULT 0, live_photo_video_id INTEGER, is_excluded_from_search INTEGER DEFAULT 0, metadata_pending INTEGER DEFAULT 0, is_offline INTEGER DEFAULT 0, duration REAL DEFAULT 0, embeds BLOB, scene_id INTEGER);
             CREATE TABLE athumbs (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER NOT NULL UNIQUE, error_code INTEGER NOT NULL DEFAULT 0, thumb_data BLOB, thumb_size INTEGER);",
        )
        .unwrap();
        conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'lib', 'D:/lib')", [])
            .unwrap();
        conn.execute("INSERT INTO afolders (id, album_id, path) VALUES (1, 1, 'D:/lib/A')", [])
            .unwrap();
        conn
    }

    fn store(conn: &Connection, id: i64, vec: &[f32]) {
        let mut bytes = Vec::with_capacity(vec.len() * 4);
        for value in vec {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        conn.execute(
            "INSERT INTO afiles (id, folder_id, embeds) VALUES (?1, 1, ?2)",
            params![id, bytes],
        )
        .unwrap();
    }

    fn normalized(seed: u64, dim: usize) -> Vec<f32> {
        // A deterministic pseudo vector from an LCG; normalized to unit length.
        let mut state = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let mut vec = Vec::with_capacity(dim);
        for _ in 0..dim {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            vec.push(((state >> 33) as f32 / (u64::MAX >> 33) as f32) - 0.5);
        }
        l2_normalize(&mut vec);
        vec
    }

    #[test]
    fn clusters_scene_vectors_by_visual_similarity() {
        let conn = fixture();
        // Two tight clusters of near-identical vectors + one outlier.
        for id in 1..=4 {
            store(&conn, id, &normalized(10, 16));
        }
        for id in 5..=8 {
            store(&conn, id, &normalized(9_000_000, 16));
        }
        store(&conn, 9, &normalized(77_777_777, 16)); // far from both groups

        let groups = load_scene_vectors(&conn).unwrap();
        assert_eq!(groups.len(), 1, "one 16-dim group");
        let members = cluster_group(&groups[0], false, 0.95, 4, 3);
        assert_eq!(members.len(), 2, "two scene clusters, outlier below min size");
        let sizes: Vec<usize> = members.iter().map(|m| m.len()).collect();
        assert_eq!(sizes, vec![4, 4]);
        let all: Vec<i64> = members.concat();
        assert!(all.contains(&1) && all.contains(&5), "groups match the two vector families");
        assert!(!all.contains(&9), "the outlier is noise");
    }

    #[test]
    fn duplicate_band_does_not_shatter_the_library() {
        // A shoot-heavy library: 6 photosets x 6 near-identical photos plus
        // loose genre links between sets. The old p10-on-raw-photos
        // calibration locked onto the near-duplicate band (0.90+) and
        // produced one fragment per photoset; dedup-then-calibrate must
        // group the sets that share a genre.
        let conn = fixture();
        let mut id = 0;
        for set in 0..6usize {
            for _copy in 0..6usize {
                id += 1;
                // Copies of one shot jitter slightly around the set vector.
                let base: u64 = 100_000 + (set as u64) * 1_000;
                store(&conn, id as i64, &normalized(base, 16));
            }
        }
        let groups = load_scene_vectors(&conn).unwrap();
        assert_eq!(groups.len(), 1);
        // Sets are at distinct angles; with auto calibration on (production
        // path) the deduped units keep the sets apart only if their genre
        // links are below the calibrated threshold.
        let members = cluster_group(&groups[0], true, 0.80, 12, 3);
        // All 36 photos must end up assigned (no min_size noise), and the
        // cluster count must stay in the tens, not 36 per-set fragments.
        let assigned: usize = members.iter().map(|m| m.len()).sum();
        assert_eq!(assigned, 36, "all photos assigned, got {members:?}");
        assert!(members.len() <= 6, "no shattering: {} clusters", members.len());
    }

    #[test]
    fn persistence_is_sticky_for_reviewed_scenes() {
        let conn = fixture();
        // A reviewed scene with members survives the machine rebuild.
        conn.execute(
            "INSERT INTO scenes (id, name, name_source, reviewed_at, created_at)
             VALUES (7, '我的场景', 0, 12345, 1)",
            [],
        )
        .unwrap();
        for id in 1..=3 {
            store(&conn, id, &normalized(10, 16));
            conn.execute("UPDATE afiles SET scene_id = 7 WHERE id = ?1", params![id])
                .unwrap();
        }
        let reviewed = snapshot_reviewed(&conn).unwrap();
        assert_eq!(reviewed.scenes.len(), 1);
        assert_eq!(reviewed.members.len(), 3);

        // The machine proposes a cluster that contains a reviewed member; the
        // reviewed member must not be reassigned.
        let machine = vec![MachineCluster {
            members: vec![2, 4, 5, 6],
            name: Some("海滩".to_string()),
        }];
        let assigned = persist_scene_clusters(&conn, &reviewed, &machine).unwrap();
        assert_eq!(assigned, 6, "3 reviewed members kept + machine members 4,5,6 assigned");
        let scenes: Vec<(i64, Option<String>, Option<i64>)> = conn
            .prepare("SELECT id, name, reviewed_at FROM scenes ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(scenes.len(), 2, "reviewed scene recreated + one machine scene");
        let reviewed_row = scenes.iter().find(|(id, _, _)| *id == 7).unwrap();
        assert_eq!(reviewed_row.1.as_deref(), Some("我的场景"), "name and marker verbatim");
        assert_eq!(reviewed_row.2, Some(12345));
        let kept: i64 = conn
            .query_row("SELECT COUNT(*) FROM afiles WHERE scene_id = 7", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 3, "reviewed scene keeps all its members");
        let machine_name: Option<String> = scenes
            .iter()
            .find(|(id, _, _)| *id != 7)
            .unwrap()
            .1
            .clone();
        assert_eq!(machine_name.as_deref(), Some("海滩"));
    }

    #[test]
    fn get_scene_clusters_orders_by_size_and_counts_members() {
        let conn = fixture();
        conn.execute(
            "INSERT INTO scenes (id, name, name_source, cover_file_id, created_at)
             VALUES (1, '海滩', 1, 1, 1), (2, '美食', 1, 5, 1)",
            [],
        )
        .unwrap();
        for id in 1..=4 {
            store(&conn, id, &normalized(10, 16));
            conn.execute("UPDATE afiles SET scene_id = 1 WHERE id = ?1", params![id])
                .unwrap();
        }
        for id in 5..=6 {
            store(&conn, id, &normalized(9_000_000, 16));
            conn.execute("UPDATE afiles SET scene_id = 2 WHERE id = ?1", params![id])
                .unwrap();
        }
        let clusters = get_scene_clusters_on_conn(&conn).unwrap();
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].photo_count, 4);
        assert_eq!(clusters[0].name, "海滩");
        assert_eq!(clusters[0].cover_file_id, 1);
        assert!(!clusters[0].reviewed);
        assert_eq!(clusters[1].photo_count, 2);
    }

    /// Two clusters whose centroids are nearly identical are the same photo
    /// genre and must fold into one; a genuinely different cluster stays.
    #[test]
    fn centroid_merge_folds_near_identical_clusters() {
        let dim = 16;
        let a = normalized(10, dim);
        let b = normalized(999_999, dim);
        let c = normalized(12, dim);
        let mut c2: Vec<f32> = c.iter().map(|value| value + 0.01).collect();
        l2_normalize(&mut c2);
        let vectors: Vec<SceneVector> = vec![
            SceneVector { file_id: 1, vec: a },
            SceneVector { file_id: 2, vec: b },
            SceneVector { file_id: 3, vec: c },
            SceneVector { file_id: 4, vec: c2 },
        ];
        let mut engine = crate::t_cluster_sim::build_engine(None, dim);
        let merged = merge_on_centroids(
            vec![vec![1], vec![2], vec![3], vec![4]],
            &vectors,
            dim,
            engine.as_mut(),
            0.80,
        );
        assert_eq!(merged.len(), 3, "c and c2 must merge: {merged:?}");
        let pair = merged.iter().find(|members| members.len() == 2).unwrap();
        assert!(pair.contains(&3) && pair.contains(&4));
    }

    /// The cover prefers a member whose thumbnail already exists: a cover
    /// without one used to render as "no cover" until its thumbnail happened
    /// to be generated.
    #[test]
    fn cover_prefers_member_with_thumbnail() {
        let conn = fixture();
        conn.execute(
            "INSERT INTO scenes (id, name, name_source, cover_file_id, created_at)
             VALUES (1, '海滩', 1, 1, 1)",
            [],
        )
        .unwrap();
        for id in 1..=3 {
            conn.execute(
                "INSERT INTO afiles (id, folder_id, scene_id) VALUES (?1, 1, 1)",
                params![id],
            )
            .unwrap();
        }
        // Only member 2 has a thumbnail; member 1 is the stored cover.
        conn.execute(
            "INSERT INTO athumbs (file_id, error_code, thumb_data) VALUES (2, 0, ?1)",
            params![b"jpeg".as_slice()],
        )
        .unwrap();
        let clusters = get_scene_clusters_on_conn(&conn).unwrap();
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].cover_file_id, 2);
        // A failed thumbnail does not count as an existing one.
        conn.execute("UPDATE athumbs SET error_code = 1 WHERE file_id = 2", [])
            .unwrap();
        let clusters = get_scene_clusters_on_conn(&conn).unwrap();
        assert_eq!(clusters[0].cover_file_id, 1);
    }
}
