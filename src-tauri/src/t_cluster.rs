use crate::t_common;
use crate::t_sqlite::{is_generated_person_name, Face, Person};
use rand::seq::SliceRandom;
use std::collections::{HashMap, HashSet};

/// Clustering progress information
#[derive(Clone, serde::Serialize)]
pub struct ClusterProgress {
    pub phase: String, // "graph", "iterate", "merge", "converged", "assign", "thumbnail"
    pub current: usize,
    pub total: usize,
}

/// Calculate cosine distance between two PRE-PARSED embeddings
/// Distance = 1.0 - Cosine Similarity
/// NOTE: Assumes input vectors are already normalized!
#[allow(dead_code)]
fn cosine_distance(emb1: &[f32], emb2: &[f32]) -> f32 {
    // Dot product of normalized vectors = cosine similarity
    let dot_product: f32 = emb1.iter().zip(emb2.iter()).map(|(x, y)| x * y).sum();

    // Clamp similarity to [-1.0, 1.0] to handle floating point errors
    let similarity = dot_product.clamp(-1.0, 1.0);
    1.0 - similarity
}

/// Helper: Parse raw byte embedding to normalized f32 vector
fn parse_embedding(bytes: &[u8]) -> Option<Vec<f32>> {
    // Embedding bytes should be tightly packed f32 values.
    // If not, skip this embedding instead of panicking.
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let emb_vec: Vec<f32> = bytes
        .as_chunks::<4>().0.iter()
        .map(|chunk| {
            let arr = [chunk[0], chunk[1], chunk[2], chunk[3]];
            f32::from_le_bytes(arr)
        })
        .collect();

    // Normalize
    let norm: f32 = emb_vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        Some(emb_vec.iter().map(|x| x / norm).collect())
    } else {
        None
    }
}

/// Quality proxy stored in the face bbox JSON at indexing time. Older faces
/// without the field fall back to box size × confidence, so existing libraries
/// upgrade without a re-index.
fn parse_face_quality(bbox: &str) -> f32 {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(bbox) else {
        return 0.5;
    };
    if let Some(quality) = value.get("quality").and_then(|v| v.as_f64()) {
        return (quality as f32).clamp(0.0, 1.0);
    }
    let width = value.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let height = value.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let confidence = value.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let size_factor = (width.min(height).max(0.0) / 112.0).clamp(0.05, 1.0);
    let confidence_factor = if confidence > 0.0 {
        ((confidence - 0.5) / 0.5).clamp(0.05, 1.0)
    } else {
        0.5
    };
    (size_factor * confidence_factor).clamp(0.0, 1.0)
}

/// Folder hierarchy prior. Libraries are often organised into deeply nested
/// folders with arbitrary names (people, nicknames, trips, events, numeric
/// codes, …). We do NOT interpret those names and never rename people from
/// them. Folder structure is only a mild co-membership hint that boosts edges
/// which already pass the model's similarity threshold, so the face model
/// always remains the authority and folders can never create a match.
const FOLDER_SAME_BOOST: f32 = 1.20; // same folder
const FOLDER_NEAR_BOOST: f32 = 1.10; // parent/child or sibling folders
const FOLDER_FAR_BOOST: f32 = 1.05; // deeper shared ancestor in the folder tree

fn normalized_path_key(path: &str) -> String {
    path.trim()
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/")
        .to_lowercase()
}

/// Relative folder path below the album root, used only as an opaque grouping
/// key. Returns None for files sitting directly in the album root. No name
/// parsing, keyword filtering or semantic assumptions are applied.
fn folder_prior_key(folder_path: &str, album_root: &str) -> Option<String> {
    let folder_key = normalized_path_key(folder_path);
    if folder_key.is_empty() {
        return None;
    }
    let root_key = normalized_path_key(album_root);
    if root_key.is_empty() {
        return Some(folder_key);
    }
    if folder_key == root_key {
        return None;
    }
    let relative = folder_key
        .strip_prefix(&format!("{root_key}/"))
        .unwrap_or(&folder_key)
        .trim_matches('/');
    if relative.is_empty() {
        None
    } else {
        Some(relative.to_string())
    }
}

/// Strength of folder-tree affinity between two faces. Returns 1.0 when they
/// share no folder ancestor (or have no folder hint).
fn folder_prior_boost(
    left: Option<usize>,
    right: Option<usize>,
    parents: &[Option<usize>],
    depths: &[u32],
) -> f32 {
    let (Some(left), Some(right)) = (left, right) else {
        return 1.0;
    };
    if left == right {
        return FOLDER_SAME_BOOST;
    }
    let mut left_node = left;
    let mut right_node = right;
    let mut left_steps = 0u32;
    let mut right_steps = 0u32;
    while depths[left_node] > depths[right_node] {
        let Some(parent) = parents[left_node] else {
            return 1.0;
        };
        left_node = parent;
        left_steps += 1;
    }
    while depths[right_node] > depths[left_node] {
        let Some(parent) = parents[right_node] else {
            return 1.0;
        };
        right_node = parent;
        right_steps += 1;
    }
    let mut shared_steps = 0u32;
    while left_node != right_node {
        let (Some(left_parent), Some(right_parent)) =
            (parents[left_node], parents[right_node])
        else {
            return 1.0;
        };
        left_node = left_parent;
        right_node = right_parent;
        shared_steps += 1;
        if shared_steps > 64 {
            return 1.0;
        }
    }
    if depths[left_node] == 0 {
        return 1.0;
    }
    if shared_steps <= 1 && left_steps + right_steps <= 1 {
        FOLDER_NEAR_BOOST
    } else {
        FOLDER_FAR_BOOST
    }
}

/// Edge in the similarity graph
#[derive(Clone)]
struct Edge {
    to: usize,   // Target node index
    weight: f32, // Edge weight (similarity = 1 - distance)
}

/// Insert edge into candidate list, maintaining at most max_edges entries sorted by weight descending.
/// If list is full and new weight is smaller than the smallest, it is dropped.
fn insert_top_k(candidates: &mut Vec<(usize, f32)>, edge: (usize, f32), max_edges: usize) {
    if max_edges == 0 {
        return;
    }
    if candidates.len() < max_edges {
        candidates.push(edge);
        candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    } else if let Some(&(_, min_weight)) = candidates.last() {
        if edge.1 > min_weight {
            candidates.pop();
            candidates.push(edge);
            candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
        }
    }
}

/// Quality-weighted normalized centroid of a set of faces.
fn weighted_centroid(
    members: &[usize],
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
) -> Option<(Vec<f32>, f32)> {
    let dim = members
        .iter()
        .find_map(|&member| embeddings.get(member)?.as_ref().map(Vec::len))?;
    let mut sum = vec![0.0f32; dim];
    let mut weight_sum = 0.0f32;
    for &member in members {
        let Some(embedding) = embeddings.get(member).and_then(|value| value.as_deref()) else {
            continue;
        };
        if embedding.len() != dim {
            continue;
        }
        let weight = qualities.get(member).copied().unwrap_or(0.1).max(0.05);
        for (acc, value) in sum.iter_mut().zip(embedding) {
            *acc += *value * weight;
        }
        weight_sum += weight;
    }
    if weight_sum <= 0.0 {
        return None;
    }
    let norm = sum.iter().map(|value| value * value).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        return None;
    }
    for value in &mut sum {
        *value /= norm;
    }
    Some((sum, weight_sum))
}

#[derive(Default)]
struct MergeCluster {
    members: Vec<usize>,
    centroid: Vec<f32>,
    weight_sum: f32,
    files: HashSet<i64>,
    named_persons: HashSet<i64>,
}

fn build_merge_cluster(
    members: Vec<usize>,
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
) -> MergeCluster {
    let mut cluster = MergeCluster {
        members,
        ..MergeCluster::default()
    };
    for &member in &cluster.members {
        if let Some(file_id) = file_ids.get(member) {
            cluster.files.insert(*file_id);
        }
        if let Some(Some(person_id)) = custom_person_ids.get(member) {
            cluster.named_persons.insert(*person_id);
        }
    }
    if let Some((centroid, weight_sum)) =
        weighted_centroid(&cluster.members, embeddings, qualities)
    {
        cluster.centroid = centroid;
        cluster.weight_sum = weight_sum;
    }
    cluster
}

fn find_root(parent: &mut [usize], node: usize) -> usize {
    let mut root = node;
    while parent[root] != root {
        root = parent[root];
    }
    let mut cursor = node;
    while parent[cursor] != cursor {
        let next = parent[cursor];
        parent[cursor] = root;
        cursor = next;
    }
    root
}

/// Second clustering pass: merge over-split clusters whose quality-weighted
/// centroids are still close. Guards keep different people apart:
/// - two clusters sharing a source photo cannot be one person;
/// - two clusters containing different user-named people are never merged.
fn merge_over_split_clusters(
    initial_clusters: Vec<Vec<usize>>,
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    merge_epsilon: f32,
) -> Vec<Vec<usize>> {
    let count = initial_clusters.len();
    if count <= 1 {
        return initial_clusters;
    }
    let mut components: Vec<MergeCluster> = initial_clusters
        .into_iter()
        .map(|members| {
            build_merge_cluster(
                members,
                embeddings,
                qualities,
                file_ids,
                custom_person_ids,
            )
        })
        .collect();

    let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
    {
        use hnsw_rs::prelude::{DistCosine, Hnsw};
        let indexed: Vec<(&Vec<f32>, usize)> = components
            .iter()
            .enumerate()
            .filter(|(_, component)| !component.centroid.is_empty())
            .map(|(index, component)| (&component.centroid, index))
            .collect();
        if indexed.len() >= 2 {
            let hnsw = Hnsw::<f32, DistCosine>::new(
                16,
                indexed.len(),
                16,
                200,
                DistCosine {},
            );
            hnsw.parallel_insert(&indexed);
            let neighbors = 8usize.min(indexed.len());
            for (index, component) in components.iter().enumerate() {
                if component.centroid.is_empty() {
                    continue;
                }
                for neighbor in hnsw.search(&component.centroid, neighbors, 128) {
                    let other = neighbor.d_id;
                    if other <= index || other >= components.len() {
                        continue;
                    }
                    if components[other].centroid.is_empty() {
                        continue;
                    }
                    if neighbor.distance < merge_epsilon {
                        pairs.push((neighbor.distance, index, other));
                    }
                }
            }
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut parent: Vec<usize> = (0..count).collect();
    for (_, left, right) in pairs {
        let left_root = find_root(&mut parent, left);
        let right_root = find_root(&mut parent, right);
        if left_root == right_root {
            continue;
        }
        let (Some(_left_centroid), Some(_right_centroid)) = (
            (!components[left_root].centroid.is_empty()).then_some(()),
            (!components[right_root].centroid.is_empty()).then_some(()),
        ) else {
            continue;
        };
        if !components[left_root]
            .files
            .is_disjoint(&components[right_root].files)
        {
            continue;
        }
        let left_named = !components[left_root].named_persons.is_empty();
        let right_named = !components[right_root].named_persons.is_empty();
        if left_named
            && right_named
            && components[left_root]
                .named_persons
                .is_disjoint(&components[right_root].named_persons)
        {
            continue;
        }
        let centroid_distance = cosine_distance(
            &components[left_root].centroid,
            &components[right_root].centroid,
        );
        if centroid_distance >= merge_epsilon {
            continue;
        }

        let right = std::mem::take(&mut components[right_root]);
        let left = &mut components[left_root];
        let total_weight = left.weight_sum + right.weight_sum;
        if total_weight > 0.0 {
            let left_share = left.weight_sum / total_weight;
            let right_share = right.weight_sum / total_weight;
            for (index, value) in left.centroid.iter_mut().enumerate() {
                let other = right.centroid.get(index).copied().unwrap_or(0.0);
                *value = *value * left_share + other * right_share;
            }
            let norm = left
                .centroid
                .iter()
                .map(|value| value * value)
                .sum::<f32>()
                .sqrt();
            if norm > f32::EPSILON {
                for value in &mut left.centroid {
                    *value /= norm;
                }
            }
            left.weight_sum = total_weight;
        }
        left.members.extend(right.members);
        left.files.extend(right.files);
        left.named_persons.extend(right.named_persons);
        parent[right_root] = left_root;
    }

    let mut merged: Vec<Vec<usize>> = components
        .into_iter()
        .enumerate()
        .filter(|(index, component)| {
            !component.members.is_empty() && find_root(&mut parent, *index) == *index
        })
        .map(|(_, component)| component.members)
        .collect();
    // Stable order so auto-generated person names do not shuffle between runs.
    merged.sort_by_key(|members| members.iter().copied().min().unwrap_or(usize::MAX));
    merged
}

/// Run quality-weighted, two-stage clustering on ALL faces.
///
/// Stage 1: Chinese Whispers on a quality-weighted k-NN graph (low-quality
/// faces are excluded, identical-photo faces and differently user-named people
/// have no edges).
/// Stage 2: merge over-split clusters whose weighted centroids remain close.
/// User-named people keep their names attached to the cluster containing most
/// of their faces.
pub fn cluster_faces<F, C>(
    threshold: f32,
    mut progress_fn: F,
    is_cancelled_fn: C,
) -> Result<usize, String>
where
    F: FnMut(ClusterProgress),
    C: Fn() -> bool,
{
    const K_NEIGHBORS: usize = t_common::K_NEIGHBORS;
    const MERGE_EPSILON_RATIO: f32 = 0.8;

    if is_cancelled_fn() {
        return Ok(0);
    }

    // 1. Snapshot existing assignments BEFORE touching the database so a
    // cancelled or failed run never wipes user-named people, and named people
    // act as must-not-link constraints.
    let assignments = Face::get_person_assignments()?;
    let mut face_to_custom_person: HashMap<i64, i64> = HashMap::new();
    let mut old_person_names: HashMap<i64, String> = HashMap::new();
    for (face_id, person_id, name, name_source) in assignments {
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
    let mut slim_faces = Face::get_all_for_clustering()?;
    let n = slim_faces.len();
    if n == 0 {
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
    let eligible: Vec<bool> = (0..n)
        .map(|index| {
            parsed_embeddings[index].is_some()
                && qualities[index] >= t_common::MIN_CLUSTER_QUALITY
        })
        .collect();

    //    candidate_lists memory is bounded at N * K_NEIGHBORS entries
    let mut candidate_lists: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
    // Approximate K-NN via HNSW instead of the previous O(N^2) all-pairs loop.
    // 200k faces would be ~4e10 comparisons per iteration; a k-NN index with the
    // same cosine metric rebuilds the graph in O(N log N), so libraries with
    // hundreds of thousands of faces cluster in minutes instead of never.
    {
        use hnsw_rs::prelude::{DistCosine, Hnsw};
        const SEARCH_EF: usize = 256;
        let hnsw = Hnsw::<f32, DistCosine>::new(
            K_NEIGHBORS.max(16),
            n.max(1),
            16,
            200,
            DistCosine {},
        );
        let indexed: Vec<(&Vec<f32>, usize)> = parsed_embeddings
            .iter()
            .enumerate()
            .filter_map(|(index, embedding)| {
                if eligible[index] {
                    embedding.as_ref().map(|value| (value, index))
                } else {
                    None
                }
            })
            .collect();
        hnsw.parallel_insert(&indexed);

        for (i, embedding) in parsed_embeddings.iter().enumerate() {
            if i % 256 == 0 && is_cancelled_fn() {
                return Ok(0);
            }
            if !eligible[i] {
                continue;
            }
            let Some(emb_i) = embedding else { continue };
            for neighbour in hnsw.search(emb_i, K_NEIGHBORS * 2, SEARCH_EF) {
                let j = neighbour.d_id;
                if j == i || j >= n || !eligible[j] {
                    continue;
                }
                // Faces in the same file cannot be edges (prevents merging
                // distinct people in the same photo).
                if file_ids[i] == file_ids[j] {
                    continue;
                }
                // User-named people are hard must-not-link constraints.
                if let (Some(left_person), Some(right_person)) =
                    (custom_person_ids[i], custom_person_ids[j])
                {
                    if left_person != right_person {
                        continue;
                    }
                }
                let dist = neighbour.distance;
                if dist < threshold {
                    let similarity = (1.0 - dist).max(0.0);
                    let quality_factor = |quality: f32| 0.2 + 0.8 * quality.clamp(0.0, 1.0);
                    let mut weight = similarity
                        * similarity
                        * quality_factor(qualities[i])
                        * quality_factor(qualities[j]);
                    // Folder-tree affinity only reinforces edges that already
                    // pass the model threshold; it can never create a match.
                    weight *= folder_prior_boost(
                        face_folder_keys[i],
                        face_folder_keys[j],
                        &folder_parents,
                        &folder_depths,
                    );
                    insert_top_k(&mut candidate_lists[i], (j, weight), K_NEIGHBORS);
                    insert_top_k(&mut candidate_lists[j], (i, weight), K_NEIGHBORS);
                }
            }
        }
    }
    progress_fn(ClusterProgress {
        phase: "graph".to_string(),
        current: 100,
        total: 100,
    });

    // 5. Build final graph from pruned candidate lists (edges already Top-K)
    let mut graph: Vec<Vec<Edge>> = vec![Vec::new(); n];
    for (i, candidates) in candidate_lists.iter().enumerate() {
        for &(to, weight) in candidates {
            graph[i].push(Edge { to, weight });
        }
    }
    drop(candidate_lists);

    // 6. Stage 1: Chinese Whispers
    let mut labels: Vec<usize> = (0..n).collect();
    let mut order: Vec<usize> = (0..n).collect();
    let mut rng = rand::thread_rng();
    let max_iterations = 20;

    for iter in 0..max_iterations {
        if is_cancelled_fn() {
            return Ok(0);
        }

        let mut changed = false;
        progress_fn(ClusterProgress {
            phase: "iterate".to_string(),
            current: iter + 1,
            total: max_iterations,
        });

        order.shuffle(&mut rng);

        for &node in &order {
            if graph[node].is_empty() {
                continue;
            }

            let mut label_weights: HashMap<usize, f32> = HashMap::new();
            for edge in &graph[node] {
                let neighbor_label = labels[edge.to];
                *label_weights.entry(neighbor_label).or_insert(0.0) += edge.weight;
            }

            let best_label = label_weights
                .into_iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map_or(labels[node], |(label, _)| label);

            if labels[node] != best_label {
                labels[node] = best_label;
                changed = true;
            }
        }

        if !changed {
            progress_fn(ClusterProgress {
                phase: "converged".to_string(),
                current: iter + 1,
                total: max_iterations,
            });
            break;
        }
    }

    // 7. Collect Stage-1 clusters (eligible faces only) and run Stage 2 merge.
    let mut cluster_map: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, &label) in labels.iter().enumerate() {
        if eligible[i] {
            cluster_map.entry(label).or_default().push(i);
        }
    }
    drop(graph);
    drop(labels);
    drop(order);

    let initial_clusters: Vec<Vec<usize>> = cluster_map.into_values().collect();
    let cluster_count = initial_clusters.len();
    progress_fn(ClusterProgress {
        phase: "merge".to_string(),
        current: 0,
        total: cluster_count,
    });
    if is_cancelled_fn() {
        return Ok(0);
    }
    let merge_epsilon = (threshold * MERGE_EPSILON_RATIO).clamp(0.30, 0.55);
    let merged_clusters = merge_over_split_clusters(
        initial_clusters,
        &parsed_embeddings,
        &qualities,
        &file_ids,
        &custom_person_ids,
        merge_epsilon,
    );
    progress_fn(ClusterProgress {
        phase: "merge".to_string(),
        current: cluster_count,
        total: cluster_count,
    });
    drop(parsed_embeddings);

    if is_cancelled_fn() {
        return Ok(0);
    }

    // 8. Filter tiny clusters — singleton faces stay unassigned instead of
    // becoming dozens of one-face "people".
    const MIN_SAMPLES: usize = t_common::MIN_SAMPLES;
    let valid_clusters: Vec<Vec<usize>> = merged_clusters
        .into_iter()
        .filter(|cluster| cluster.len() >= MIN_SAMPLES)
        .collect();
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
        let reset_result = conn
            .execute("UPDATE faces SET person_id = NULL", [])
            .and_then(|_| conn.execute("DELETE FROM persons", []));
        if let Err(error) = reset_result {
            let _ = conn.execute("ROLLBACK", []);
            return Err(error.to_string());
        }

        let mut assigned = 0usize;
        for (cluster_idx, cluster_face_indices) in valid_clusters.iter().enumerate() {
            if is_cancelled_fn() {
                let _ = conn.execute("ROLLBACK", []);
                return Ok(0);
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

            for &face_idx in cluster_face_indices {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized(values: [f32; 2]) -> Vec<f32> {
        let norm = (values[0] * values[0] + values[1] * values[1]).sqrt();
        vec![values[0] / norm, values[1] / norm]
    }

    #[test]
    fn quality_prefers_stored_value_and_falls_back_to_box_metadata() {
        assert!(
            (parse_face_quality(r#"{"x":0,"y":0,"width":200,"height":200,"confidence":0.9,"quality":0.42}"#)
                - 0.42)
                .abs()
                < 1e-6
        );
        let fallback = parse_face_quality(
            r#"{"x":0,"y":0,"width":56,"height":56,"confidence":0.9}"#,
        );
        assert!(fallback > 0.0 && fallback < 0.6);
    }

    #[test]
    fn folder_prior_key_is_relative_and_semantics_free() {
        assert_eq!(
            folder_prior_key(r"D:\Gallery\Alice", r"D:\Gallery"),
            Some("alice".to_string())
        );
        assert_eq!(
            folder_prior_key(r"D:\Gallery\2023 Trip\张三_婚礼", r"D:\Gallery"),
            Some("2023 trip/张三_婚礼".to_string())
        );
        assert_eq!(folder_prior_key(r"D:\Gallery", r"D:\Gallery"), None);
        assert_eq!(folder_prior_key("", r"D:\Gallery"), None);
    }

    #[test]
    fn folder_tree_boost_decays_with_distance_and_never_interprets_names() {
        // 0: A, 1: B, 2: A/x, 3: A/y, 4: A/x/z, 5: A/y/w
        let parents = vec![None, None, Some(0), Some(0), Some(2), Some(3)];
        let depths = vec![1, 1, 2, 2, 3, 3];
        assert_eq!(folder_prior_boost(Some(4), Some(4), &parents, &depths), 1.20);
        assert_eq!(folder_prior_boost(Some(2), Some(4), &parents, &depths), 1.10);
        assert_eq!(folder_prior_boost(Some(2), Some(3), &parents, &depths), 1.10);
        assert_eq!(folder_prior_boost(Some(4), Some(5), &parents, &depths), 1.05);
        assert_eq!(folder_prior_boost(Some(2), Some(1), &parents, &depths), 1.0);
        assert_eq!(folder_prior_boost(None, Some(1), &parents, &depths), 1.0);
    }

    #[test]
    fn auto_person_names_are_not_treated_as_user_names() {
        assert!(is_generated_person_name("Person 1"));
        assert!(is_generated_person_name("Person 42"));
        assert!(!is_generated_person_name("Alice"));
        assert!(!is_generated_person_name("Person Alice"));
        assert!(!is_generated_person_name("Person "));
    }

    #[test]
    fn centroid_merge_joins_over_split_clusters_without_crossing_guards() {
        let embeddings = vec![
            Some(normalized([1.0, 0.0])),
            Some(normalized([0.99, 0.14])),
            Some(normalized([0.0, 1.0])),
        ];
        let qualities = vec![0.8, 0.8, 0.8];
        let files = vec![1, 2, 3];
        let unnamed = vec![None, None, None];
        let merged = merge_over_split_clusters(
            vec![vec![0], vec![1], vec![2]],
            &embeddings,
            &qualities,
            &files,
            &unnamed,
            0.2,
        );
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|cluster| cluster.len() == 2));

        // Two faces from the same source photo cannot be merged into one person.
        let same_file = vec![1, 1, 3];
        let guarded = merge_over_split_clusters(
            vec![vec![0], vec![1], vec![2]],
            &embeddings,
            &qualities,
            &same_file,
            &unnamed,
            0.2,
        );
        assert_eq!(guarded.len(), 3);

        // Two distinct user-named people stay separate even when similar.
        let named = vec![Some(10), Some(20), None];
        let named_guard = merge_over_split_clusters(
            vec![vec![0], vec![1], vec![2]],
            &embeddings,
            &qualities,
            &files,
            &named,
            0.2,
        );
        assert_eq!(named_guard.len(), 3);
    }
}
