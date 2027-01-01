use crate::t_common;
use crate::t_sqlite::{is_generated_person_name, Face, Person};
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{RngCore, SeedableRng};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

/// Clustering progress information
#[derive(Clone, serde::Serialize)]
pub struct ClusterProgress {
    pub phase: String, // "graph", "iterate", "merge", "converged", "assign", "thumbnail"
    pub current: usize,
    pub total: usize,
}

/// k-reciprocal weight boost (P1-2): an edge both endpoints agree on in
/// their top-K lists is mutual-nearest-neighbor evidence and gets extra
/// weight in the Chinese Whispers vote.
const RECIPROCAL_BOOST: f32 = 1.5;
/// Centroid distance below which two clusters merge without further
/// evidence; above it, a k-reciprocal link between the clusters is required.
const MERGE_STRICT_EPSILON: f32 = 0.25;
/// Minimum similarity a cross-cluster k-reciprocal edge must carry to count
/// as merge evidence. Existence alone is not enough: with small libraries
/// the top-K lists cover most of the graph, so almost every edge is
/// reciprocal; the *strength* of the best cross link is the signal.
const MERGE_LINK_MIN_SIM: f32 = 0.85;
/// A bridge face must carry at least this many strong links into EACH of the
/// two clusters it bridges, so a single noise edge cannot fake a bridge.
const MERGE_BRIDGE_MIN_LINKS: usize = 2;
/// Iterative agglomerative merging rounds before giving up on chains.
const MAX_MERGE_ROUNDS: usize = 12;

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
/// Pose / occlusion / minimum-size signals derived from the 5-point landmarks
/// stored in the bbox JSON. All values are proxies (no pose classifier); they
/// only down-weight dubious faces and never invent an identity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FaceQualitySignals {
    pub yaw_proxy: f32,
    pub pitch_proxy: f32,
    pub occlusion_factor: f32,
    pub pose_factor: f32,
    pub min_face_ok: bool,
}

pub(crate) fn face_quality_signals(bbox: &str) -> FaceQualitySignals {
    let mut signals = FaceQualitySignals {
        yaw_proxy: 0.0,
        pitch_proxy: 0.0,
        occlusion_factor: 1.0,
        pose_factor: 1.0,
        min_face_ok: true,
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(bbox) else {
        return signals;
    };
    let width = crate::t_face::eval_set::export::clamp_f32(
        value.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0),
    );
    let height = crate::t_face::eval_set::export::clamp_f32(
        value.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0),
    );
    signals.min_face_ok = width.min(height) >= t_common::MIN_FACE_PX;
    let Some(points) = value.get("landmarks").and_then(|v| v.as_array()) else {
        return signals;
    };
    if points.len() != 5 {
        return signals;
    }
    let coords: Option<Vec<(f32, f32)>> = points
        .iter()
        .map(|p| {
            Some((
                crate::t_face::eval_set::export::clamp_f32(p.get("x").and_then(|v| v.as_f64())?),
                crate::t_face::eval_set::export::clamp_f32(p.get("y").and_then(|v| v.as_f64())?),
            ))
        })
        .collect();
    let Some(p) = coords else {
        return signals;
    };
    // 5-point order: left eye, right eye, nose, left mouth, right mouth.
    let eye_dist = (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1).max(1.0);
    let mouth_dist = (p[4].0 - p[3].0).hypot(p[4].1 - p[3].1);
    let nose_to_eyes = ((p[0].0 + p[1].0) * 0.5 - p[2].0).hypot((p[0].1 + p[1].1) * 0.5 - p[2].1);
    let eye_mid = ((p[0].0 + p[1].0) * 0.5, (p[0].1 + p[1].1) * 0.5);
    let mouth_mid = ((p[3].0 + p[4].0) * 0.5, (p[3].1 + p[4].1) * 0.5);
    // Yaw proxy: left-eye-to-nose vs nose-to-right-eye asymmetry.
    let left_span = (p[2].0 - p[0].0).abs();
    let right_span = (p[1].0 - p[2].0).abs();
    signals.yaw_proxy = (left_span - right_span).abs() / eye_dist;
    // Pitch proxy: nose offset from the eye/mouth midline.
    let face_height = (mouth_mid.1 - eye_mid.1).abs().max(1.0);
    let nose_expected_y = eye_mid.1 + face_height * 0.45;
    signals.pitch_proxy = (p[2].1 - nose_expected_y).abs() / face_height;
    // Occlusion proxy: collapsed mouth/eye span or implausible nose position.
    let eye_ratio = (eye_dist / width.max(1.0) - 0.32).abs();
    let mouth_ratio = (mouth_dist / eye_dist - 0.75).abs();
    let nose_ratio = (nose_to_eyes / eye_dist - 0.55).abs();
    signals.occlusion_factor = (1.0 - (eye_ratio * 0.8 + mouth_ratio * 0.7 + nose_ratio * 0.5))
        .clamp(0.25, 1.0);
    signals.pose_factor = (1.0 - signals.yaw_proxy * 0.45 - signals.pitch_proxy * 0.35)
        .clamp(0.35, 1.0);
    signals
}

pub(crate) fn parse_face_quality(bbox: &str) -> f32 {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(bbox) else {
        return 0.5;
    };
    if let Some(quality) = value.get("quality").and_then(|v| v.as_f64()) {
        return (quality as f32).clamp(0.0, 1.0);
    }
    let signals = face_quality_signals(bbox);
    let width = value.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let height = value.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let confidence = value.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let size_factor = (width.min(height).max(0.0) / 112.0).clamp(0.05, 1.0);
    let confidence_factor = if confidence > 0.0 {
        ((confidence - 0.5) / 0.5).clamp(0.05, 1.0)
    } else {
        0.5
    };
    let min_face_gate = if signals.min_face_ok { 1.0 } else { 0.5 };
    (size_factor * confidence_factor * signals.pose_factor * signals.occlusion_factor * min_face_gate)
        .clamp(0.0, 1.0)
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
pub(crate) fn folder_prior_key(folder_path: &str, album_root: &str) -> Option<String> {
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
    // The same neighbour must never be counted twice. A list that holds one
    // edge twice has fewer distinct neighbours than its length suggests,
    // which silently weakens the graph.
    if let Some(slot) = candidates.iter_mut().find(|(to, _)| *to == edge.0) {
        if edge.1 > slot.1 {
            slot.1 = edge.1;
            candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
        }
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
    member_set: HashSet<usize>,
    centroid: Vec<f32>,
    weight_sum: f32,
    files: HashSet<i64>,
    named_persons: HashSet<i64>,
    /// Original node indices k-reciprocally linked to any member with the
    /// edge similarity; merge evidence for the agglomerative pass (P1-2).
    reciprocal: HashMap<usize, f32>,
}

fn build_merge_cluster(
    members: Vec<usize>,
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    reciprocal_adj: &[HashMap<usize, f32>],
) -> MergeCluster {
    let mut cluster = MergeCluster {
        members,
        ..MergeCluster::default()
    };
    for &member in &cluster.members {
        cluster.member_set.insert(member);
        if let Some(file_id) = file_ids.get(member) {
            cluster.files.insert(*file_id);
        }
        if let Some(Some(person_id)) = custom_person_ids.get(member) {
            cluster.named_persons.insert(*person_id);
        }
        if let Some(links) = reciprocal_adj.get(member) {
            cluster.reciprocal.extend(links.iter().map(|(node, sim)| (*node, *sim)));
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

/// Build the node -> cluster-root map used by the bridge-evidence pass.
fn build_owner(
    components: &[MergeCluster],
    parent: &mut [usize],
    total_nodes: usize,
) -> Vec<usize> {
    let mut owner: Vec<usize> = vec![usize::MAX; total_nodes];
    for (index, component) in components.iter().enumerate() {
        let root = find_root(parent, index);
        for &member in &component.member_set {
            // Callers may pass an empty reciprocal map (unit tests); size the
            // map to the members actually present.
            if member >= owner.len() {
                owner.resize(member + 1, usize::MAX);
            }
            owner[member] = root;
        }
    }
    owner
}

/// Second clustering pass (P1-2): iterative agglomerative merging of
/// over-split clusters whose quality-weighted centroids are still close.
/// Guards keep different people apart:
/// - two clusters sharing a source photo cannot be one person;
/// - two clusters containing different user-named people are never merged;
/// - a bare centroid match merges only when it is unambiguous
///   (`MERGE_STRICT_EPSILON`); otherwise a k-reciprocal edge must link the
///   two clusters, so hard negatives that merely sit close cannot bridge.
///
/// Candidate pairs are re-derived from the current centroids every round, so
/// merges chain (merging A -> B enables B -> C in a later round) instead of
/// relying on a single snapshot of the initial centroids.
fn merge_over_split_clusters(
    initial_clusters: Vec<Vec<usize>>,
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    reciprocal_adj: &[HashMap<usize, f32>],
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
                reciprocal_adj,
            )
        })
        .collect();

    for _round in 0..MAX_MERGE_ROUNDS {
        let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
        {
            use hnsw_rs::prelude::{DistCosine, Hnsw};
            let indexed: Vec<(&Vec<f32>, usize)> = components
                .iter()
                .enumerate()
                .filter(|(_, component)| !component.centroid.is_empty())
                .map(|(index, component)| (&component.centroid, index))
                .collect();
            if indexed.len() < 2 {
                break;
            }
            let hnsw = Hnsw::<f32, DistCosine>::new(16, indexed.len(), 16, 200, DistCosine {});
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
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut parent: Vec<usize> = (0..count).collect();

        // Bridge evidence (P1-2): a merge needs either unambiguous centroids
        // (strict path) or a face that is k-reciprocally strong (sim >=
        // MERGE_LINK_MIN_SIM) to BOTH clusters. A single strong cross edge is
        // not enough -- embedding noise pushes some cross-identity pairs past
        // any fixed bar -- but a face cannot be strongly linked to two
        // genuinely distinct identities at once. Co-occurrence is counted per
        // round against the current cluster roots.
        let mut bridge_pairs: HashSet<(usize, usize)> = HashSet::new();
        // node -> current root of its cluster
        let owner: Vec<usize> = build_owner(&components, &mut parent, reciprocal_adj.len());
        for node in 0..reciprocal_adj.len() {
            if owner[node] == usize::MAX {
                continue;
            }
            // Strong-link counts per target cluster (the node's own cluster
            // included: a face strongly linked to its own and to another
            // cluster bridges the merge).
            let mut counts: HashMap<usize, usize> = HashMap::new();
            for (other, sim) in &reciprocal_adj[node] {
                let target = owner[*other];
                if target != usize::MAX && *sim >= MERGE_LINK_MIN_SIM {
                    *counts.entry(target).or_insert(0) += 1;
                }
            }
            let strong: Vec<usize> = counts
                .iter()
                .filter(|(_, count)| **count >= MERGE_BRIDGE_MIN_LINKS)
                .map(|(root, _)| *root)
                .collect();
            if strong.len() >= 2 {
                for a in 0..strong.len() {
                    for b in (a + 1)..strong.len() {
                        bridge_pairs.insert((strong[a], strong[b]));
                    }
                }
            }
        }
        let mut merged_any = false;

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
            // Merge evidence: unambiguous centroids merge freely; anything
            // less clear needs a k-reciprocal edge across the two clusters.
            let bridge = bridge_pairs.contains(&(left_root, right_root))
                || bridge_pairs.contains(&(right_root, left_root));
            if centroid_distance >= MERGE_STRICT_EPSILON && !bridge {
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
            left.member_set.extend(right.member_set);
            left.reciprocal.extend(right.reciprocal);
            left.files.extend(right.files);
            left.named_persons.extend(right.named_persons);
            parent[right_root] = left_root;
            merged_any = true;
        }
        if !merged_any {
            break;
        }
    }

    let mut merged: Vec<Vec<usize>> = components
        .into_iter()
        .map(|component| component.members)
        .filter(|members| !members.is_empty())
        .collect();
    // Stable order so auto-generated person names do not shuffle between runs.
    merged.sort_by_key(|members| members.iter().copied().min().unwrap_or(usize::MAX));
    merged
}

// ---------------------------------------------------------------------------
// Stage 3: cluster refinement (split mixed clusters, drop loose members)
// ---------------------------------------------------------------------------

/// Clusters smaller than this are never split: there is not enough evidence
/// of two identities inside them.
const REFINE_MIN_CLUSTER: usize = 12;
/// Both halves of a split must be at least this large.
const REFINE_MIN_CHILD: usize = 4;
/// Recursion cap for repeated bisections.
const REFINE_MAX_DEPTH: usize = 5;

/// 4-way unrolled dot product for normalized face/CLIP embeddings; the
/// independent accumulators let LLVM vectorize the hot clustering inner loop.
fn cosine_similarity(left: &[f32], right: &[f32]) -> f32 {
    let n = left.len().min(right.len());
    let (a, b) = (&left[..n], &right[..n]);
    let mut acc0 = 0.0f32;
    let mut acc1 = 0.0f32;
    let mut acc2 = 0.0f32;
    let mut acc3 = 0.0f32;
    let (a_chunks, a_rest) = a.as_chunks::<4>();
    let (b_chunks, b_rest) = b.as_chunks::<4>();
    for (x, y) in a_chunks.iter().zip(b_chunks.iter()) {
        acc0 += x[0] * y[0];
        acc1 += x[1] * y[1];
        acc2 += x[2] * y[2];
        acc3 += x[3] * y[3];
    }
    let mut sum = (acc0 + acc1) + (acc2 + acc3);
    for (&x, &y) in a_rest.iter().zip(b_rest.iter()) {
        sum += x * y;
    }
    sum
}

/// Deterministic spherical 2-means inside one cluster (quality-weighted
/// centroids, diameter seeding). Returns `None` when the cluster cannot be
/// divided into two non-empty halves.
fn bisect_cluster(
    members: &[usize],
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
) -> Option<(Vec<usize>, Vec<usize>)> {
    let (centroid, _) = weighted_centroid(members, embeddings, qualities)?;
    let mut first_seed: Option<usize> = None;
    let mut lowest = f32::INFINITY;
    for &member in members {
        let Some(embedding) = embeddings.get(member).and_then(|value| value.as_deref()) else {
            continue;
        };
        let similarity = cosine_similarity(embedding, &centroid);
        if similarity < lowest {
            lowest = similarity;
            first_seed = Some(member);
        }
    }
    let first_seed = first_seed?;
    let first_vector = embeddings.get(first_seed)?.as_deref()?;
    let mut second_seed: Option<usize> = None;
    let mut lowest = f32::INFINITY;
    for &member in members {
        let Some(embedding) = embeddings.get(member).and_then(|value| value.as_deref()) else {
            continue;
        };
        let similarity = cosine_similarity(embedding, first_vector);
        if similarity < lowest {
            lowest = similarity;
            second_seed = Some(member);
        }
    }
    let second_seed = second_seed?;
    if first_seed == second_seed {
        return None;
    }
    let mut left_center = first_vector.to_vec();
    let mut right_center = embeddings.get(second_seed)?.as_deref()?.to_vec();
    let mut left: Vec<usize> = Vec::new();
    let mut right: Vec<usize> = Vec::new();
    let mut previous: Vec<bool> = Vec::new();
    for _ in 0..8 {
        left.clear();
        right.clear();
        let mut assignment: Vec<bool> = Vec::with_capacity(members.len());
        for &member in members {
            let Some(embedding) = embeddings.get(member).and_then(|value| value.as_deref()) else {
                continue;
            };
            let to_left = cosine_similarity(embedding, &left_center)
                >= cosine_similarity(embedding, &right_center);
            assignment.push(to_left);
            if to_left {
                left.push(member);
            } else {
                right.push(member);
            }
        }
        if left.is_empty() || right.is_empty() {
            return None;
        }
        if assignment == previous {
            break;
        }
        previous = assignment;
        if let Some((center, _)) = weighted_centroid(&left, embeddings, qualities) {
            left_center = center;
        }
        if let Some((center, _)) = weighted_centroid(&right, embeddings, qualities) {
            right_center = center;
        }
    }
    Some((left, right))
}

/// Recursively bisect one cluster while the two halves are clearly different
/// people. The acceptance bar is the calibrated same-identity threshold minus
/// a margin: a single identity with a wide range of viewpoints (whose view
/// sub-centroids still sit above that bar) stays one cluster, while a blob
/// that chained several identities together (child centroids near each other's
/// cosine, far below the bar) is divided until every piece is one identity.
fn split_mixed_cluster(
    members: Vec<usize>,
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    split_ceiling: f32,
    depth: usize,
    out: &mut Vec<Vec<usize>>,
) {
    if members.len() < REFINE_MIN_CLUSTER || depth >= REFINE_MAX_DEPTH {
        out.push(members);
        return;
    }
    let Some((left, right)) = bisect_cluster(&members, embeddings, qualities) else {
        out.push(members);
        return;
    };
    if left.len() < REFINE_MIN_CHILD || right.len() < REFINE_MIN_CHILD {
        out.push(members);
        return;
    }
    let (Some((left_center, _)), Some((right_center, _))) = (
        weighted_centroid(&left, embeddings, qualities),
        weighted_centroid(&right, embeddings, qualities),
    ) else {
        out.push(members);
        return;
    };
    if cosine_similarity(&left_center, &right_center) > split_ceiling {
        out.push(members);
        return;
    }
    split_mixed_cluster(left, embeddings, qualities, split_ceiling, depth + 1, out);
    split_mixed_cluster(right, embeddings, qualities, split_ceiling, depth + 1, out);
}

/// Whether `member` may join `cluster`: never two faces of one photo, and
/// never a face that belongs to a different user-named person.
fn can_join_cluster(
    member: usize,
    cluster: &[usize],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
) -> bool {
    let file = file_ids.get(member).copied();
    let person = custom_person_ids.get(member).copied().flatten();
    for &other in cluster {
        if other != member && file_ids.get(other).copied() == file {
            return false;
        }
        if let (Some(left), Some(right)) = (
            person,
            custom_person_ids.get(other).copied().flatten(),
        ) {
            if left != right {
                return false;
            }
        }
    }
    true
}

/// Drop the "loose" members of every cluster — faces whose similarity to
/// their own cluster centroid is far below the same-identity threshold:
/// chaining through the kNN graph is what lets them in, and no genuine member
/// of a coherent identity sits that far from its center. A loose face first
/// gets the chance to join the cluster whose centroid it actually resembles
/// (similarity at the threshold, same guards as everywhere else); otherwise it
/// stays unassigned instead of contaminating a cluster.
fn prune_loose_members(
    mut clusters: Vec<Vec<usize>>,
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    threshold: f32,
) -> Vec<Vec<usize>> {
    let prune_floor = (threshold - 0.25).clamp(0.20, 0.40);
    for _round in 0..2 {
        let centroids: Vec<Option<Vec<f32>>> = clusters
            .iter()
            .map(|members| weighted_centroid(members, embeddings, qualities).map(|(center, _)| center))
            .collect();
        let mut keep: Vec<Vec<usize>> = vec![Vec::new(); clusters.len()];
        let mut dropped = 0usize;
        let mut moved = 0usize;
        for (index, members) in clusters.iter().enumerate() {
            let Some(centroid) = centroids[index].as_deref() else {
                keep[index].extend(members.iter().copied());
                continue;
            };
            for &member in members {
                let Some(embedding) = embeddings.get(member).and_then(|value| value.as_deref()) else {
                    keep[index].push(member);
                    continue;
                };
                if cosine_similarity(embedding, centroid) >= prune_floor {
                    keep[index].push(member);
                    continue;
                }
                // Loose: the best other centroid decides between moving and
                // leaving the face unassigned.
                let mut best_target: Option<usize> = None;
                let mut best_similarity = f32::MIN;
                for (other, other_centroid) in centroids.iter().enumerate() {
                    if other == index {
                        continue;
                    }
                    let Some(other_centroid) = other_centroid.as_deref() else {
                        continue;
                    };
                    let similarity = cosine_similarity(embedding, other_centroid);
                    if similarity > best_similarity {
                        best_similarity = similarity;
                        best_target = Some(other);
                    }
                }
                if let Some(target) = best_target {
                    if best_similarity >= threshold
                        && can_join_cluster(member, &clusters[target], file_ids, custom_person_ids)
                    {
                        keep[target].push(member);
                        moved += 1;
                        continue;
                    }
                }
                dropped += 1;
            }
        }
        clusters = keep;
        clusters.retain(|members| !members.is_empty());
        if dropped == 0 && moved == 0 {
            break;
        }
    }
    clusters
}

/// Stage 3: split clusters that chained several identities together, then
/// drop faces too far from their cluster center.
fn refine_mixed_clusters(
    clusters: Vec<Vec<usize>>,
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    threshold: f32,
) -> Vec<Vec<usize>> {
    let split_ceiling = (threshold - 0.15).clamp(0.30, 0.50);
    let mut refined: Vec<Vec<usize>> = Vec::with_capacity(clusters.len());
    for members in clusters {
        split_mixed_cluster(members, embeddings, qualities, split_ceiling, 0, &mut refined);
    }
    prune_loose_members(refined, embeddings, qualities, file_ids, custom_person_ids, threshold)
}

/// Run quality-weighted, two-stage clustering on ALL faces.
///
/// Stage 1: Chinese Whispers on a quality-weighted k-NN graph (low-quality
/// faces are excluded, identical-photo faces and differently user-named people
/// have no edges).
/// Stage 2: merge over-split clusters whose weighted centroids remain close.
/// User-named people keep their names attached to the cluster containing most
/// of their faces.
/// Assigns freshly indexed faces to existing people without rerunning the
/// full clustering graph (P1-1 incremental clustering). Centroids are the
/// quality-weighted mean embedding of each person's assigned faces; a new
/// face joins the best centroid when cosine similarity reaches `threshold`
/// and the centroid absorbs the join.
///
/// Everything is runtime-adaptive: the person set comes from the current
/// library and the threshold from the caller (the same epsilon the full
/// clustering uses), so there is no hardware or library-size assumption.
pub struct IncrementalFaceAssigner {
    centroids: Vec<(i64, Vec<f32>, f32)>,
    threshold: f32,
    assigned: usize,
}

impl IncrementalFaceAssigner {
    /// Centroids over one embedding-model tag only. Vectors from different
    /// models live in different spaces and must never be averaged together.
    pub fn load_tagged(threshold: f32, model_tag: &str) -> Result<Option<Self>, String> {
        let rows = Face::get_all_for_clustering_tagged(model_tag)?;
        // person_id -> (weighted embedding sum, weight sum)
        let mut map: HashMap<i64, (Vec<f32>, f32)> = HashMap::new();
        for (face_id, _file_id, embedding_bytes, bbox, _folder, _root) in &rows {
            let Some(person_id) = Face::person_id_of(*face_id)? else {
                continue;
            };
            let Some(embedding) = embedding_bytes.as_deref().and_then(parse_embedding) else {
                continue;
            };
            let quality = parse_face_quality(bbox).max(0.05);
            let entry = map
                .entry(person_id)
                .or_insert_with(|| (vec![0.0; embedding.len()], 0.0));
            if entry.0.len() != embedding.len() {
                continue;
            }
            for (acc, value) in entry.0.iter_mut().zip(&embedding) {
                *acc += value * quality;
            }
            entry.1 += quality;
        }
        if map.is_empty() {
            return Ok(None);
        }
        let mut centroids = Vec::with_capacity(map.len());
        for (person_id, (sum, weight)) in map {
            if weight <= 0.0 {
                continue;
            }
            let norm: f32 = sum.iter().map(|v| v * v).sum::<f32>().sqrt();
            if norm <= 0.0 {
                continue;
            }
            let centroid: Vec<f32> = sum.iter().map(|v| v / norm).collect();
            centroids.push((person_id, centroid, weight));
        }
        if centroids.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            centroids,
            threshold,
            assigned: 0,
        }))
    }

    /// Try to assign one newly indexed face. Returns the person id when the
    /// face joined a centroid; the row is updated through `Face::attach_to_person`.
    pub fn assign(&mut self, face_id: i64, embedding: &[f32], quality: f32) -> Option<i64> {
        if self.centroids.is_empty() || embedding.is_empty() {
            return None;
        }
        let mut best: Option<(i64, f32)> = None;
        for (person_id, centroid, _weight) in &self.centroids {
            if centroid.len() != embedding.len() {
                continue;
            }
            let similarity: f32 = centroid.iter().zip(embedding).map(|(c, e)| c * e).sum();
            if best.is_none_or(|(_, best_sim)| similarity > best_sim) {
                best = Some((*person_id, similarity));
            }
        }
        let (person_id, similarity) = best?;
        if similarity < self.threshold {
            return None;
        }
        let quality = quality.max(0.05);
        if Face::attach_to_person(face_id, person_id).is_err() {
            return None;
        }
        self.assigned += 1;
        // Absorb the new face into its centroid (running weighted mean).
        if let Some((_, centroid, weight)) = self
            .centroids
            .iter_mut()
            .find(|(pid, _, _)| *pid == person_id)
        {
            for (c, e) in centroid.iter_mut().zip(embedding) {
                *c = (*c * *weight + e * quality) / (*weight + quality);
            }
            let norm: f32 = centroid.iter().map(|v| v * v).sum::<f32>().sqrt();
            if norm > 0.0 {
                centroid.iter_mut().for_each(|v| *v /= norm);
            }
            *weight += quality;
        }
        Some(person_id)
    }

    /// How many faces this assigner placed so far.
    pub fn assigned_count(&self) -> usize {
        self.assigned
    }
}

/// Clustering quality metrics over aligned truth/prediction cluster labels
/// (P0-1 evaluation harness). `truth[i]`/`pred[i]` are arbitrary cluster ids
/// for the same face i.
#[derive(Debug, Clone, Serialize)]
pub struct ClusterEvalMetrics {
    pub pairs: usize,
    pub bcubed_precision: f32,
    pub bcubed_recall: f32,
    pub bcubed_f1: f32,
    pub pairwise_precision: f32,
    pub pairwise_recall: f32,
    pub pairwise_f1: f32,
    pub true_clusters: usize,
    pub predicted_clusters: usize,
    pub cluster_count_ratio: f32,
    /// Faces landing in a singleton predicted cluster / all faces (P0-1).
    pub single_face_rate: f32,
    /// Predicted clusters mixing >= 2 truth identities / predicted clusters.
    pub mis_merged_cluster_rate: f32,
    /// Truth identities spread over >= 2 predicted clusters / truth clusters.
    pub split_identity_rate: f32,
}

/// BCubed + pairwise evaluation. The O(n^2) pairwise pass is fine for
/// evaluation-size sets (a few thousand faces); BCubed runs per face.
pub fn evaluate_clusters(truth: &[usize], pred: &[usize]) -> Result<ClusterEvalMetrics, String> {
    if truth.len() != pred.len() || truth.is_empty() {
        return Err("truth/pred length mismatch or empty".to_string());
    }
    let n = truth.len();

    let mut bc_p_sum = 0.0f64;
    let mut bc_r_sum = 0.0f64;
    for i in 0..n {
        let pred_size = pred.iter().filter(|p| **p == pred[i]).count();
        let truth_size = truth.iter().filter(|t| **t == truth[i]).count();
        let mut overlap = 0usize;
        for j in 0..n {
            if pred[j] == pred[i] && truth[j] == truth[i] {
                overlap += 1;
            }
        }
        if pred_size > 0 {
            bc_p_sum += overlap as f64 / pred_size as f64;
        }
        if truth_size > 0 {
            bc_r_sum += overlap as f64 / truth_size as f64;
        }
    }
    let bcubed_precision = (bc_p_sum / n as f64) as f32;
    let bcubed_recall = (bc_r_sum / n as f64) as f32;
    let bcubed_f1 = if bcubed_precision + bcubed_recall > 0.0 {
        2.0 * bcubed_precision * bcubed_recall / (bcubed_precision + bcubed_recall)
    } else {
        0.0
    };

    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut fn_count = 0usize;
    for i in 0..n {
        for j in (i + 1)..n {
            let same_truth = truth[i] == truth[j];
            let same_pred = pred[i] == pred[j];
            match (same_truth, same_pred) {
                (true, true) => tp += 1,
                (false, true) => fp += 1,
                (true, false) => fn_count += 1,
                _ => {}
            }
        }
    }
    // 0/0 means "no pairs the prediction could have gotten wrong" (e.g. a
    // perfect over-split): by convention that is a vacuous 1.0, not 0.
    let pairwise_precision = if tp + fp > 0 {
        tp as f32 / (tp + fp) as f32
    } else {
        1.0
    };
    let pairwise_recall = if tp + fn_count > 0 {
        tp as f32 / (tp + fn_count) as f32
    } else {
        1.0
    };
    let pairwise_f1 = if pairwise_precision + pairwise_recall > 0.0 {
        2.0 * pairwise_precision * pairwise_recall / (pairwise_precision + pairwise_recall)
    } else {
        0.0
    };

    let count_distinct = |values: &[usize]| {
        let mut set = std::collections::HashSet::new();
        values.iter().for_each(|v| {
            set.insert(*v);
        });
        set.len()
    };
    let true_clusters = count_distinct(truth);
    let predicted_clusters = count_distinct(pred);
    let cluster_count_ratio = if true_clusters > 0 {
        predicted_clusters as f32 / true_clusters as f32
    } else {
        0.0
    };

    // P0-1 error-shape rates: how often the prediction merges distinct
    // identities, splits one identity across clusters, or strands a face
    // alone. Pairwise F1 averages these away; they localize what to fix.
    // Singleton predicted clusters are the "unassigned" bucket (MIN_SAMPLES
    // keeps them out of the person list in production), so only clusters of
    // size >= 2 can mis-merge or split an identity.
    let mut cluster_identities: HashMap<usize, HashSet<usize>> = HashMap::new();
    let mut identity_clusters: HashMap<usize, HashSet<usize>> = HashMap::new();
    let mut cluster_sizes: HashMap<usize, usize> = HashMap::new();
    for i in 0..n {
        cluster_identities
            .entry(pred[i])
            .or_default()
            .insert(truth[i]);
        *cluster_sizes.entry(pred[i]).or_insert(0) += 1;
    }
    for i in 0..n {
        if cluster_sizes[&pred[i]] >= 2 {
            identity_clusters
                .entry(truth[i])
                .or_default()
                .insert(pred[i]);
        }
    }
    let mis_merged_clusters = cluster_identities.values().filter(|s| s.len() > 1).count();
    let mis_merged_cluster_rate = if predicted_clusters > 0 {
        mis_merged_clusters as f32 / predicted_clusters as f32
    } else {
        0.0
    };
    let split_identities = identity_clusters.values().filter(|s| s.len() > 1).count();
    let split_identity_rate = if true_clusters > 0 {
        split_identities as f32 / true_clusters as f32
    } else {
        0.0
    };
    let single_faces: usize = cluster_sizes.values().filter(|size| **size == 1).sum();
    let single_face_rate = single_faces as f32 / n as f32;

    Ok(ClusterEvalMetrics {
        pairs: n,
        bcubed_precision,
        bcubed_recall,
        bcubed_f1,
        pairwise_precision,
        pairwise_recall,
        pairwise_f1,
        true_clusters,
        predicted_clusters,
        cluster_count_ratio,
        single_face_rate,
        mis_merged_cluster_rate,
        split_identity_rate,
    })
}

/// Per-face inputs for the offline evaluation harness (P0-1). `truth` is an
/// arbitrary identity label; `file_id` lets the same-photo constraint apply.
pub struct EvalFace {
    pub embedding: Vec<f32>,
    pub quality: f32,
    pub file_id: i64,
    pub truth: usize,
}

/// Offline clustering evaluation (P0-1 regression gate): run the real
/// clustering pipeline over a labeled embedding dataset and score the result
/// with BCubed/pairwise/error-shape metrics. Uses a fixed-seed RNG so gate
/// numbers are reproducible. Folder priors and user-name constraints are off
/// (no folders/named people in an evaluation dataset).
///
/// ⚠️ The scores are only **accuracy** when the labels are human annotations.
/// With proxy labels (folder names, shoot levels) they are relative
/// comparisons on a noisy labelling and must not be read as recognition
/// quality.
pub fn evaluate_embedding_dataset(
    faces: &[EvalFace],
    threshold: f32,
    file_times: Option<Vec<Option<i64>>>,
) -> Result<ClusterEvalMetrics, String> {
    if faces.is_empty() {
        return Err("evaluation dataset is empty".to_string());
    }
    let n = faces.len();
    let inputs = ClusterCoreInputs {
        embeddings: faces.iter().map(|f| Some(f.embedding.clone())).collect(),
        qualities: faces.iter().map(|f| f.quality).collect(),
        file_ids: faces.iter().map(|f| f.file_id).collect(),
        custom_person_ids: vec![None; n],
        folder_keys: vec![None; n],
        folder_parents: Vec::new(),
        folder_depths: Vec::new(),
        // The temporal prior is evaluated by passing real capture times; a
        // None keeps it inert so the A/B can compare with and without it.
        file_times,
        // The harness measures the clustering algorithm at the threshold it
        // is given. The per-library calibration is a separate mechanism with
        // its own tests, so it stays out of the comparison numbers.
        auto_calibrate: false,
    };
    let mut rng = StdRng::seed_from_u64(0x1A9F_E8A1);
    let mut outcome = ClusterOutcome::default();
    // The evaluation harness always runs the exact CPU path: the gate numbers
    // must be reproducible and must not depend on an accelerator being present.
    let clusters = cluster_embeddings_core(
        inputs,
        threshold,
        &mut outcome,
        &mut rng,
        |_progress| {},
        || false,
        None,
    )?;

    // Faces left unassigned (below quality floor, singleton clusters) count
    // as their own predicted cluster — that is what production shows too.
    let mut pred = vec![usize::MAX; n];
    for (cluster_index, cluster) in clusters.iter().enumerate() {
        for &face_index in cluster {
            pred[face_index] = cluster_index;
        }
    }
    let mut next_label = clusters.len();
    for label in pred.iter_mut() {
        if *label == usize::MAX {
            *label = next_label;
            next_label += 1;
        }
    }
    let truth: Vec<usize> = faces.iter().map(|f| f.truth).collect();
    evaluate_clusters(&truth, &pred)
}

/// Transposed base matrix (dim x n, column-major per face) for the
/// similarity engine: the embedding of face j is base[k * n + j].
fn engine_base_matrix(
    embeddings: &[Option<Vec<f32>>],
    eligible: &[bool],
    n: usize,
    dim: usize,
) -> Vec<f32> {
    let mut base = vec![0.0f32; dim * n];
    for (index, slot) in embeddings.iter().enumerate() {
        if !eligible[index] {
            continue;
        }
        let Some(embedding) = slot.as_deref() else {
            continue;
        };
        for (offset, value) in embedding.iter().enumerate().take(dim) {
            base[offset * n + index] = *value;
        }
    }
    base
}

/// Row-major query matrix (rows x dim) for the similarity engine.
fn engine_query_matrix(
    embeddings: &[Option<Vec<f32>>],
    eligible: &[bool],
    dim: usize,
) -> (Vec<f32>, Vec<usize>) {
    let mut queries = Vec::new();
    let mut rows = Vec::new();
    for (index, slot) in embeddings.iter().enumerate() {
        if !eligible[index] {
            continue;
        }
        let Some(embedding) = slot.as_deref() else {
            continue;
        };
        rows.push(index);
        queries.extend(embedding.iter().take(dim));
    }
    (queries, rows)
}

/// Deterministic stride sample of the eligible faces (the calibration input).
fn calibration_sample_indices(eligible: &[bool]) -> Vec<usize> {
    const MAX_CALIBRATION_SAMPLES: usize = 512;
    let eligible_indices: Vec<usize> = (0..eligible.len()).filter(|&i| eligible[i]).collect();
    if eligible_indices.is_empty() {
        return Vec::new();
    }
    let step = eligible_indices.len().div_ceil(MAX_CALIBRATION_SAMPLES);
    if step <= 1 {
        return eligible_indices;
    }
    eligible_indices.iter().step_by(step).copied().collect()
}

/// Whether two faces may become neighbours (same-photo and user-named people
/// are hard must-not-link constraints).
fn pair_allowed(
    left: usize,
    right: usize,
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
) -> bool {
    if left == right || file_ids[left] == file_ids[right] {
        return false;
    }
    if let (Some(left_person), Some(right_person)) =
        (custom_person_ids[left], custom_person_ids[right])
    {
        if left_person != right_person {
            return false;
        }
    }
    true
}

/// Best eligible-neighbour similarity per sampled face, computed by the
/// engine. The engine returns the strongest neighbours of the whole library;
/// the invalid pairs are dropped here, so a slightly larger candidate count
/// is requested to survive the filtering.
fn engine_best_neighbor_sims(
    engine: &mut dyn crate::t_cluster_sim::SimEngine,
    embeddings: &[Option<Vec<f32>>],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    eligible: &[bool],
    sampled: &[usize],
    dim: usize,
) -> Vec<f32> {
    const CANDIDATES: usize = 8;
    let n = embeddings.len();
    if sampled.is_empty() || n == 0 {
        return Vec::new();
    }
    let base = engine_base_matrix(embeddings, eligible, n, dim);
    let mut queries = Vec::with_capacity(sampled.len() * dim);
    for &index in sampled {
        let Some(embedding) = embeddings[index].as_deref() else {
            continue;
        };
        queries.extend(embedding.iter().take(dim));
    }
    let mut best = vec![0.0f32; sampled.len()];
    // The engine returns the k most similar columns. That is enough as soon
    // as the k-th value drops to the best allowed similarity found so far:
    // every column beyond the list is then no better than the best one
    // already in hand. A denser neighbourhood needs a longer list, so the
    // count grows until the answer cannot change any more.
    let mut k = CANDIDATES.min(n).max(1);
    loop {
        let Ok(result) = engine.topk(&queries, dim, &base, n, k) else {
            return Vec::new();
        };
        for (row, &index) in sampled.iter().enumerate() {
            for candidate in 0..k {
                let neighbour = result.indices[row * k + candidate];
                if neighbour == usize::MAX || !eligible[neighbour] {
                    continue;
                }
                if !pair_allowed(index, neighbour, file_ids, custom_person_ids) {
                    continue;
                }
                let similarity = result.values[row * k + candidate];
                if similarity > best[row] {
                    best[row] = similarity;
                }
            }
        }
        if k >= n {
            break;
        }
        let complete = (0..sampled.len())
            .all(|row| result.values[row * k + k - 1] <= best[row]);
        if complete {
            break;
        }
        k = (k * 4).min(n);
    }
    best
}

/// Exact neighbour lists through the engine: the engine provides the
/// candidates, the weights (quality, folder prior) stay on the CPU.
fn engine_candidate_lists(
    engine: &mut dyn crate::t_cluster_sim::SimEngine,
    embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    folder_keys: &[Option<usize>],
    folder_parents: &[Option<usize>],
    folder_depths: &[u32],
    eligible: &[bool],
    threshold: f32,
    dim: usize,
    neighbors: usize,
) -> Result<Vec<Vec<(usize, f32)>>, String> {
    /// Over-fetch: excluded pairs (same photo, user-named people) are dropped
    /// after the search, so more candidates than needed are requested.
    const OVERFETCH: usize = 4;
    let n = embeddings.len();
    let quality_factor = |quality: f32| 0.2 + 0.8 * quality.clamp(0.0, 1.0);
    let base = engine_base_matrix(embeddings, eligible, n, dim);
    let (queries, rows) = engine_query_matrix(embeddings, eligible, dim);
    // A pair is only usable when its similarity passes the threshold, so
    // once the k-th value drops to that floor every usable pair is inside
    // the list. Until then the list has to grow, otherwise a dense
    // neighbourhood could lose edges that the exhaustive path would find.
    let floor = 1.0 - threshold;
    let mut candidates = (neighbors * OVERFETCH).min(n).max(1);
    let result = loop {
        let result = engine.topk(&queries, dim, &base, n, candidates)?;
        if candidates >= n {
            break result;
        }
        let complete = (0..rows.len())
            .all(|row| result.values[row * candidates + candidates - 1] <= floor);
        if complete {
            break result;
        }
        candidates = (candidates * 4).min(n);
    };
    let mut lists: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
    for (row, &index) in rows.iter().enumerate() {
        for candidate in 0..candidates {
            let neighbour = result.indices[row * candidates + candidate];
            if neighbour == usize::MAX || !eligible[neighbour] {
                continue;
            }
            if !pair_allowed(index, neighbour, file_ids, custom_person_ids) {
                continue;
            }
            let similarity = result.values[row * candidates + candidate];
            if 1.0 - similarity >= threshold {
                continue;
            }
            let mut weight = similarity
                * similarity
                * quality_factor(qualities[index])
                * quality_factor(qualities[neighbour]);
            weight *= folder_prior_boost(
                folder_keys[index],
                folder_keys[neighbour],
                folder_parents,
                folder_depths,
            );
            insert_top_k(&mut lists[index], (neighbour, weight), neighbors);
            insert_top_k(&mut lists[neighbour], (index, weight), neighbors);
        }
    }
    Ok(lists)
}

/// Best eligible-neighbor similarity for a deterministic stride sample of
/// eligible faces (exact cosine, parallel over sample chunks with scoped
/// threads). Deterministic on purpose: the calibration decision must not
/// depend on HNSW's approximate, insertion-order-dependent search results,
/// which made the trigger flip between runs at the decision boundary.
fn collect_best_neighbor_sims(
    embeddings: &[Option<Vec<f32>>],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    eligible: &[bool],
) -> Vec<f32> {
    const MAX_CALIBRATION_SAMPLES: usize = 512;
    const CALIBRATION_WORKERS: usize = 8;
    let eligible_indices: Vec<usize> = (0..eligible.len()).filter(|&i| eligible[i]).collect();
    if eligible_indices.is_empty() {
        return Vec::new();
    }
    let step = eligible_indices.len().div_ceil(MAX_CALIBRATION_SAMPLES);
    let sampled: Vec<usize> = if step <= 1 {
        eligible_indices.clone()
    } else {
        eligible_indices.iter().step_by(step).copied().collect()
    };
    let mut best = vec![0.0f32; sampled.len()];
    let workers = CALIBRATION_WORKERS.min(sampled.len()).max(1);
    let chunk = sampled.len().div_ceil(workers);
    std::thread::scope(|scope| {
        for (worker, out) in best.chunks_mut(chunk).enumerate() {
            let start = worker * chunk;
            let samples = &sampled[start..start + out.len()];
            let eligible_ref = &eligible_indices;
            let embeddings_ref = &embeddings;
            let file_ids_ref = &file_ids;
            let custom_ref = &custom_person_ids;
            scope.spawn(move || {
                for (slot, &i) in out.iter_mut().zip(samples.iter()) {
                    let Some(emb_i) = embeddings_ref[i].as_deref() else {
                        continue;
                    };
                    let mut best_sim = 0.0f32;
                    for &j in eligible_ref.iter() {
                        if j == i || file_ids_ref[i] == file_ids_ref[j] {
                            continue;
                        }
                        if let (Some(left_person), Some(right_person)) =
                            (custom_ref[i], custom_ref[j])
                        {
                            if left_person != right_person {
                                continue;
                            }
                        }
                        let Some(emb_j) = embeddings_ref[j].as_deref() else {
                            continue;
                        };
                        let similarity: f32 = emb_i.iter().zip(emb_j.iter()).map(|(a, b)| a * b).sum();
                        if similarity > best_sim {
                            best_sim = similarity;
                        }
                    }
                    *slot = best_sim;
                }
            });
        }
    });
    best
}

/// Non-negative float to index conversion used by the histogram binning.
/// The value is clamped into a non-negative range before the conversion, so
/// the truncation is exact and the sign can never be lost.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn non_negative_f32_to_usize(value: f32) -> usize {
    value.clamp(0.0, 1.0e9) as usize
}

/// Per-library adaptive threshold calibration (P1-2): valley detection on
/// the best-eligible-neighbor similarity distribution. A library containing
/// several identities is bimodal (impostor nearest-neighbor similarities vs
/// genuine ones); the smoothed histogram valley between the two modes is the
/// similarity where "nearest neighbor is a different person" turns into
/// "nearest neighbor is the same person". A library that is effectively one
/// identity (or too small) has no valley and keeps the user threshold, so
/// the calibration generalizes instead of forcing a shape onto the data.
/// Returns a threshold clamped around the user's choice; the user slider
/// stays meaningful (calibration may move it at most 0.15 down / 0.10 up).
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn calibrate_cluster_threshold(best_sims: &[f32], user_threshold: f32) -> f32 {
    const MIN_FACES: usize = 64;
    const BINS: usize = 50;
    const BIN_WIDTH: f32 = 0.02;
    if best_sims.len() < MIN_FACES {
        return user_threshold;
    }
    #[cfg(test)]
    eprintln!("calib entry: n={} user={:.2}", best_sims.len(), user_threshold);
    let total = best_sims.len() as f32;
    let mut histogram = [0.0f32; BINS];
    for sim in best_sims {
        let bin = non_negative_f32_to_usize(sim.clamp(0.0, 0.999) / BIN_WIDTH).min(BINS - 1);
        histogram[bin] += 1.0;
    }
    // 3-bin moving average so single noisy bins cannot fake a valley.
    let smoothed: Vec<f32> = (0..BINS)
        .map(|bin| {
            let lo = bin.saturating_sub(1);
            let hi = (bin + 2).min(BINS);
            let count = (hi - lo) as f32;
            histogram[lo..hi].iter().sum::<f32>() / count
        })
        .collect();
    let peak = (0..BINS)
        .max_by(|a, b| smoothed[*a].total_cmp(&smoothed[*b]))
        .unwrap_or(0);
    if peak < 5 {
        #[cfg(test)]
        eprintln!("calib exit: peak<5 peak={peak}");
        return user_threshold;
    }
    // Left mode: strongest LOCAL maximum at least 0.10 below the main peak
    // (a shoulder on the main mode's slope is not a mode), holding a real
    // minority of faces (>= max(4, 3%)). No qualifying local maximum means
    // the distribution is unimodal and the user threshold stands.
    let min_mode = non_negative_f32_to_usize((4.0f32).max(total * 0.03));
    let left_mode = (1..peak - 5)
        .filter(|bin| {
            smoothed[*bin] >= smoothed[*bin - 1] && smoothed[*bin] >= smoothed[*bin + 1]
        })
        .max_by(|a, b| smoothed[*a].total_cmp(&smoothed[*b]))
        .unwrap_or(0);
    // Mass of the left mode: raw counts in a +/-2-bin window around it.
    // (Smoothed per-bin counts under-count a narrow mode.)
    let mode_lo = left_mode.saturating_sub(2);
    let mode_hi = (left_mode + 3).min(BINS);
    let mode_mass: f32 = histogram[mode_lo..mode_hi].iter().sum();
    if mode_mass < min_mode as f32 {
        #[cfg(test)]
        eprintln!("calib exit: small left mode peak={peak} left={left_mode} mass={mode_mass} min={min_mode}");
        return user_threshold;
    }
    // Valley: smoothest bin between the two modes. A wide empty gap is flat
    // at the minimum, so among the minimal bins take the one closest to the
    // midpoint of the two modes - the true valley of a bimodal distribution.
    let midpoint = (left_mode + peak) / 2;
    let valley = (left_mode + 1..peak)
        .min_by(|a, b| {
            smoothed[*a]
                .total_cmp(&smoothed[*b])
                .then_with(|| {
                    let da = a.abs_diff(midpoint);
                    let db = b.abs_diff(midpoint);
                    da.cmp(&db)
                })
        })
        .unwrap_or(peak);
    if valley <= left_mode
        || valley >= peak
        || smoothed[valley] >= smoothed[left_mode]
        || smoothed[valley] >= smoothed[peak]
    {
        #[cfg(test)]
        eprintln!("calib exit: valley condition valley={valley} left={left_mode} peak={peak} svm={:.2} slm={:.2} spk={:.2}", smoothed[valley], smoothed[left_mode], smoothed[peak]);
        return user_threshold;
    }
    #[cfg(test)]
    eprintln!(
        "calib dbg: n={} peak={} (sm {:.2}) left={} (sm {:.2} mass {:.2}) valley={} (sm {:.2}) mid={}",
        best_sims.len(), peak, smoothed[peak], left_mode, smoothed[left_mode], mode_mass, valley, smoothed[valley], midpoint
    );
    let calibrated = (valley as f32 + 0.5) * BIN_WIDTH;
    let lower = (user_threshold - 0.15).max(0.40);
    let upper = (user_threshold + 0.10).min(0.70);
    let calibrated = calibrated.clamp(lower, upper);
    if (calibrated - user_threshold).abs() < 0.02 {
        user_threshold
    } else {
        crate::t_log::info(
            "cluster",
            &format!(
                "auto threshold: user {:.2} -> calibrated {:.2} ({} face-NN similarities, valley at {:.2})",
                user_threshold, calibrated, best_sims.len(), calibrated
            ),
        );
        calibrated
    }
}

/// Inputs to the pure face-clustering pipeline, index-aligned per face. The
/// pipeline is database-free so the offline evaluation harness (P0-1) and the
/// production path share one implementation.
pub struct ClusterCoreInputs {
    pub embeddings: Vec<Option<Vec<f32>>>,
    pub qualities: Vec<f32>,
    pub file_ids: Vec<i64>,
    pub custom_person_ids: Vec<Option<i64>>,
    pub folder_keys: Vec<Option<usize>>,
    pub folder_parents: Vec<Option<usize>>,
    pub folder_depths: Vec<u32>,
    /// Optional capture timestamps (seconds) aligned with `file_ids`, used as
    /// a mild temporal-neighbourhood prior (P2-3). `None` in offline harnesses.
    pub file_times: Option<Vec<Option<i64>>>,
    /// Whether the per-library threshold calibration may move the threshold.
    /// The user can turn it off; the default is on.
    pub auto_calibrate: bool,
}

/// What the clustering pipeline did with the threshold.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct ClusterOutcome {
    /// The threshold the user asked for.
    pub requested_threshold: f32,
    /// The threshold the graph was actually built with.
    pub effective_threshold: f32,
    /// The per-library calibration moved the threshold.
    pub auto_calibrated: bool,
}

/// Approximate neighbour lists through the HNSW index. This is the
/// fallback for libraries that are too large for an exact search.
#[allow(clippy::too_many_arguments)]
fn hnsw_candidate_lists(
    parsed_embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    folder_keys: &[Option<usize>],
    folder_parents: &[Option<usize>],
    folder_depths: &[u32],
    eligible: &[bool],
    threshold: f32,
    n: usize,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Vec<(usize, f32)>>, String> {
    use hnsw_rs::prelude::{DistCosine, Hnsw};
    const SEARCH_EF: usize = 256;
    const K_NEIGHBORS: usize = t_common::K_NEIGHBORS;
    let mut candidate_lists: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
    // Approximate K-NN via HNSW instead of the previous O(N^2) all-pairs loop.
    // 200k faces would be ~4e10 comparisons per iteration; a k-NN index with the
    // same cosine metric rebuilds the graph in O(N log N), so libraries with
    // hundreds of thousands of faces cluster in minutes instead of never.
    {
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
            if i % 256 == 0 && is_cancelled() {
                return Ok(Vec::new());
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
                        folder_keys[i],
                        folder_keys[j],
                        folder_parents,
                        folder_depths,
                    );
                    insert_top_k(&mut candidate_lists[i], (j, weight), K_NEIGHBORS);
                    insert_top_k(&mut candidate_lists[j], (i, weight), K_NEIGHBORS);
                }
            }
        }
    }
    Ok(candidate_lists)
}

/// Exact neighbour lists on the CPU: every eligible pair is compared.
///
/// Used for small libraries and as the fallback when the accelerator fails
/// at runtime: a broken GPU must never fail a whole clustering run.
#[allow(clippy::too_many_arguments)]
fn exact_cpu_candidate_lists(
    parsed_embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    folder_keys: &[Option<usize>],
    folder_parents: &[Option<usize>],
    folder_depths: &[u32],
    eligible: &[bool],
    threshold: f32,
    n: usize,
    neighbors: usize,
) -> Vec<Vec<(usize, f32)>> {
        let quality_factor = |quality: f32| 0.2 + 0.8 * quality.clamp(0.0, 1.0);
        let eligible_indices: Vec<usize> = (0..n).filter(|&i| eligible[i]).collect();
        let workers = 8usize.min(eligible_indices.len().max(1) / 64 + 1).max(1);
        let chunk = eligible_indices.len().div_ceil(workers);
        // The scoped threads only ever READ the shared inputs, so every
        // captured value is a shared reference (Copy). Capturing the owned
        // vectors by value would move them out of the enclosing scope on the
        // first worker and fail to compile on the second one.
        let embeddings_ref = &parsed_embeddings;
        let file_ids_ref = &file_ids;
        let custom_ref = &custom_person_ids;
        let qualities_ref = &qualities;
        let folder_keys_ref = &folder_keys;
        let folder_parents_ref = &folder_parents;
        let folder_depths_ref = &folder_depths;
        let eligible_ref = &eligible_indices;
        let lists: Vec<Vec<(usize, f32)>> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for worker in 0..workers {
                let start = worker * chunk;
                let stop = (start + chunk).min(eligible_ref.len());
                if start >= stop {
                    break;
                }
                let slice = &eligible_ref[start..stop];
                handles.push(scope.spawn(move || {
                    let mut local: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
                    for &i in slice {
                        let Some(emb_i) = embeddings_ref[i].as_deref() else {
                            continue;
                        };
                        for &j in eligible_ref.iter() {
                            if j <= i {
                                continue;
                            }
                            if file_ids_ref[i] == file_ids_ref[j] {
                                continue;
                            }
                            if let (Some(left_person), Some(right_person)) =
                                (custom_ref[i], custom_ref[j])
                            {
                                if left_person != right_person {
                                    continue;
                                }
                            }
                            let Some(emb_j) = embeddings_ref[j].as_deref() else {
                                continue;
                            };
                            let similarity: f32 = emb_i
                                .iter()
                                .zip(emb_j.iter())
                                .map(|(a, b)| a * b)
                                .sum::<f32>()
                                .max(0.0);
                            if 1.0 - similarity >= threshold {
                                continue;
                            }
                            let mut weight = similarity
                                * similarity
                                * quality_factor(qualities_ref[i])
                                * quality_factor(qualities_ref[j]);
                            weight *= folder_prior_boost(
                                folder_keys_ref[i],
                                folder_keys_ref[j],
                                folder_parents_ref,
                                folder_depths_ref,
                            );
                            insert_top_k(&mut local[i], (j, weight), neighbors);
                            insert_top_k(&mut local[j], (i, weight), neighbors);
                        }
                    }
                    local
                }));
            }
            let mut merged = vec![Vec::new(); n];
            for local in handles.into_iter().map(|h| h.join().unwrap_or_default()) {
                for (index, list) in local.into_iter().enumerate() {
                    for edge in list {
                        insert_top_k(&mut merged[index], edge, neighbors);
                    }
                }
            }
            merged
        });
        lists
}

/// The CPU neighbour lists: exact for small libraries, approximate (HNSW)
/// for the big ones.
#[allow(clippy::too_many_arguments)]
fn cpu_candidate_lists(
    parsed_embeddings: &[Option<Vec<f32>>],
    qualities: &[f32],
    file_ids: &[i64],
    custom_person_ids: &[Option<i64>],
    folder_keys: &[Option<usize>],
    folder_parents: &[Option<usize>],
    folder_depths: &[u32],
    eligible: &[bool],
    threshold: f32,
    n: usize,
    neighbors: usize,
    is_cancelled_fn: &dyn Fn() -> bool,
) -> Result<Vec<Vec<(usize, f32)>>, String> {
    const EXACT_KNN_MAX_FACES: usize = 4096;
    if n <= EXACT_KNN_MAX_FACES {
        Ok(exact_cpu_candidate_lists(
            parsed_embeddings,
            qualities,
            file_ids,
            custom_person_ids,
            folder_keys,
            folder_parents,
            folder_depths,
            eligible,
            threshold,
            n,
            neighbors,
        ))
    } else {
        hnsw_candidate_lists(
            parsed_embeddings,
            qualities,
            file_ids,
            custom_person_ids,
            folder_keys,
            folder_parents,
            folder_depths,
            eligible,
            threshold,
            n,
            is_cancelled_fn,
        )
    }
}

/// Mild temporal-neighbourhood prior for faces taken within two minutes.
/// Missing timestamps or different files with identical timestamps (batch
/// imports with no EXIF time) yield a neutral 1.0 so the prior cannot create
/// spurious edges.
fn temporal_near_boost(times: &[Option<i64>], file_ids: &[i64], i: usize, j: usize) -> f32 {
    const TEMPORAL_NEAR_BOOST: f32 = 1.10;
    const TEMPORAL_NEAR_WINDOW_SECS: i64 = 120;
    if file_ids[i] == file_ids[j] {
        return 1.0;
    }
    match (times[i], times[j]) {
        (Some(a), Some(b))
            if a > 0 && b > 0 && a != b && (a - b).abs() <= TEMPORAL_NEAR_WINDOW_SECS =>
        {
            TEMPORAL_NEAR_BOOST
        }
        _ => 1.0,
    }
}

/// Density-connected micro-cluster labels (HDBSCAN-style mutual reachability).
///
/// Each eligible face gets a core distance from its k-nearest neighbour
/// distances; two faces can only be linked when their mutual reachability
/// distance `max(core_i, core_j, dist_ij)` stays within the threshold. Sparse
/// bridge faces therefore raise the linkage cost and cannot silently chain
/// two dense identities together. The result seeds Chinese Whispers as an
/// initial label per node (no switch or compatibility layer).
fn density_microcluster_labels(
    n: usize,
    eligible: &[bool],
    candidate_lists: &[Vec<(usize, f32)>],
    embeddings: &[Option<Vec<f32>>],
    threshold: f32,
) -> Vec<usize> {
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    fn union(parent: &mut [usize], a: usize, b: usize) {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            parent[rb] = ra;
        }
    }
    // Core distance: distance to the farthest of the nearest neighbours that
    // pass the threshold, defaulting to the threshold when there are none.
    let mut core: Vec<f32> = vec![threshold; n];
    let mut distances: Vec<(usize, f32)> = Vec::new();
    for i in 0..n {
        if !eligible[i] {
            continue;
        }
        distances.clear();
        for &(j, _) in &candidate_lists[i] {
            if !eligible[j] {
                continue;
            }
            if let (Some(a), Some(b)) = (embeddings[i].as_deref(), embeddings[j].as_deref()) {
                distances.push((j, cosine_distance(a, b)));
            }
        }
        if distances.len() >= 2 {
            // The second-nearest neighbour gives the local density scale
            // without letting a single far bridge inflate a dense group's
            // core distance.
            distances.sort_by(|a, b| a.1.total_cmp(&b.1));
            core[i] = distances[1].1;
        }
    }
    for i in 0..n {
        if !eligible[i] {
            continue;
        }
        for &(j, _) in &candidate_lists[i] {
            if j <= i || !eligible[j] {
                continue;
            }
            let (Some(a), Some(b)) = (embeddings[i].as_deref(), embeddings[j].as_deref()) else {
                continue;
            };
            let distance = cosine_distance(a, b);
            let mutual = core[i].max(core[j]).max(distance);
            if mutual <= threshold {
                union(&mut parent, i, j);
            }
        }
    }
    (0..n).map(|i| find(&mut parent, i)).collect()
}

/// Pure clustering pipeline: quality-filtered HNSW k-NN graph -> Chinese
/// Whispers -> quality-weighted centroid merge -> MIN_SAMPLES filter.
/// Returns clusters as face-index lists; the caller owns naming and
/// persistence. A cancelled run returns an empty list (the caller then
/// keeps the old database state instead of writing).
pub fn cluster_embeddings_core<F, C>(
    inputs: ClusterCoreInputs,
    threshold: f32,
    outcome: &mut ClusterOutcome,
    rng: &mut dyn RngCore,
    mut progress_fn: F,
    is_cancelled_fn: C,
    mut sim: Option<&mut dyn crate::t_cluster_sim::SimEngine>,
) -> Result<Vec<Vec<usize>>, String>
where
    F: FnMut(ClusterProgress),
    C: Fn() -> bool,
{
    const K_NEIGHBORS: usize = t_common::K_NEIGHBORS;
    const MERGE_EPSILON_RATIO: f32 = 0.8;

    outcome.requested_threshold = threshold;
    let ClusterCoreInputs {
        embeddings: parsed_embeddings,
        qualities,
        file_ids,
        custom_person_ids,
        folder_keys: face_folder_keys,
        folder_parents,
        folder_depths,
        file_times,
        auto_calibrate,
    } = inputs;
    let n = parsed_embeddings.len();
    if n == 0 {
        // Nothing to cluster: the threshold the user asked for is still the
        // threshold that was in effect.
        outcome.effective_threshold = threshold;
        return Ok(Vec::new());
    }
    let dim = parsed_embeddings
        .iter()
        .filter_map(|embedding| embedding.as_ref())
        .next()
        .map_or(0, Vec::len);

    let eligible: Vec<bool> = (0..n)
        .map(|index| {
            parsed_embeddings[index].is_some()
                && qualities[index] >= t_common::MIN_CLUSTER_QUALITY
        })
        .collect();

    // 4a. Per-library threshold calibration (P1-2): exact best-neighbor
    // similarities on a deterministic face sample, then a valley check on
    // that distribution moves the threshold for THIS library (see
    // `calibrate_cluster_threshold`). The graph below is then built with the
    // calibrated threshold.
    let best_sims = match sim.as_deref_mut() {
        Some(engine) => {
            let sampled = calibration_sample_indices(&eligible);
            engine_best_neighbor_sims(
                engine,
                &parsed_embeddings,
                &file_ids,
                &custom_person_ids,
                &eligible,
                &sampled,
                dim,
            )
        }
        None => collect_best_neighbor_sims(
            &parsed_embeddings,
            &file_ids,
            &custom_person_ids,
            &eligible,
        ),
    };
    // The user can turn the per-library calibration off; then the slider
    // value is the threshold, unchanged.
    let calibrated = if auto_calibrate {
        calibrate_cluster_threshold(&best_sims, threshold)
    } else {
        threshold
    };
    outcome.effective_threshold = calibrated;
    outcome.auto_calibrated = (calibrated - threshold).abs() > f32::EPSILON;
    let threshold = calibrated;

    //    candidate_lists memory is bounded at N * K_NEIGHBORS entries
    let mut candidate_lists: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
    // With an engine the dense similarity work moves to it: the GPU builds the
    // exact neighbour graph for libraries of any size it can hold, the CPU
    // engine keeps the small-library behaviour. Without an engine the CPU
    // path applies.
    let engine_limit = sim
        .as_deref()
        .map_or(0, |engine| engine.max_exact_faces());
    let use_engine = n <= engine_limit && n > 0;
    if use_engine {
        let engine = sim.ok_or_else(|| "similarity engine missing".to_string())?;
        match engine_candidate_lists(
            engine,
            &parsed_embeddings,
            &qualities,
            &file_ids,
            &custom_person_ids,
            &face_folder_keys,
            &folder_parents,
            &folder_depths,
            &eligible,
            threshold,
            dim,
            K_NEIGHBORS,
        ) {
            Ok(lists) => candidate_lists = lists,
            Err(error) => {
                // The accelerator failed at runtime. A broken GPU must never
                // fail a clustering run: the CPU path takes over.
                crate::t_log::warn(
                    "cluster",
                    &format!(
                        "similarity backend failed ({error}); the CPU path takes over, so the neighbour graph may differ from the accelerated one"
                    ),
                );
                candidate_lists = cpu_candidate_lists(
                    &parsed_embeddings,
                    &qualities,
                    &file_ids,
                    &custom_person_ids,
                    &face_folder_keys,
                    &folder_parents,
                    &folder_depths,
                    &eligible,
                    threshold,
                    n,
                    K_NEIGHBORS,
                    &is_cancelled_fn,
                )?;
            }
        }
    } else {
        candidate_lists = cpu_candidate_lists(
            &parsed_embeddings,
            &qualities,
            &file_ids,
            &custom_person_ids,
            &face_folder_keys,
            &folder_parents,
            &folder_depths,
            &eligible,
            threshold,
            n,
            K_NEIGHBORS,
            &is_cancelled_fn,
        )?;
    }

    progress_fn(ClusterProgress {
        phase: "graph".to_string(),
        current: 100,
        total: 100,
    });

    // 4b. k-reciprocal reranking (P1-2): boost edges both endpoints agree
    // on, and record them as stage-2 merge evidence. Per-list sort + binary
    // search keeps this O(N * K log K) instead of building a big edge set.
    let mut reciprocal_adj: Vec<HashMap<usize, f32>> = vec![HashMap::new(); n];
    {
        let sorted_lists: Vec<Vec<usize>> = candidate_lists
            .iter()
            .map(|list| {
                let mut ids: Vec<usize> = list.iter().map(|(to, _)| *to).collect();
                ids.sort_unstable();
                ids
            })
            .collect();
        for (i, list) in candidate_lists.iter_mut().enumerate() {
            for (j, weight) in list.iter_mut() {
                let reciprocal = sorted_lists[*j].binary_search(&i).is_ok();
                if reciprocal {
                    // Store the true cosine similarity (the list weights are
                    // sim^2 x quality x folder, not comparable to a bare sim
                    // threshold).
                    let similarity = match (
                        parsed_embeddings[i].as_deref(),
                        parsed_embeddings[*j].as_deref(),
                    ) {
                        (Some(a), Some(b)) => 1.0 - cosine_distance(a, b),
                        _ => 0.0,
                    };
                    reciprocal_adj[i].insert(*j, similarity);
                    *weight *= RECIPROCAL_BOOST;
                }
            }
        }
        drop(sorted_lists);
    }

    // 4c. P2-3 temporal-neighbourhood prior: a mild boost on existing edges
    // for faces captured within two minutes of each other (bursts / penholds).
    // It never creates an edge or overrides the model's similarity threshold.
    if let Some(times) = file_times {
        if times.len() == n {
            for (i, list) in candidate_lists.iter_mut().enumerate() {
                for (j, weight) in list.iter_mut() {
                    *weight *= temporal_near_boost(&times, &file_ids, i, *j);
                }
            }
        }
    }

    // 5. Build final graph from pruned candidate lists (edges already Top-K)
    let mut graph: Vec<Vec<Edge>> = vec![Vec::new(); n];
    for (i, candidates) in candidate_lists.iter().enumerate() {
        for &(to, weight) in candidates {
            graph[i].push(Edge { to, weight });
        }
    }

    // 5b. HDBSCAN-style density micro-clusters (P1-2). Seed Chinese Whispers
    // with density-connected components instead of singletons: the mutual
    // reachability distance max(core_i, core_j, dist_ij) penalises sparse
    // bridge points, so low-density chains cannot fuse two dense identities.
    let mut labels = density_microcluster_labels(
        n,
        &eligible,
        &candidate_lists,
        &parsed_embeddings,
        threshold,
    );

    // 6. Stage 1: Chinese Whispers
    let mut order: Vec<usize> = (0..n).collect();
    let max_iterations = 20;

    for iter in 0..max_iterations {
        if is_cancelled_fn() {
            return Ok(Vec::new());
        }

        let mut changed = false;
        progress_fn(ClusterProgress {
            phase: "iterate".to_string(),
            current: iter + 1,
            total: max_iterations,
        });

        order.shuffle(rng);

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
        return Ok(Vec::new());
    }
    let merge_epsilon = (threshold * MERGE_EPSILON_RATIO).clamp(0.30, 0.55);
    let merged_clusters = merge_over_split_clusters(
        initial_clusters,
        &parsed_embeddings,
        &qualities,
        &file_ids,
        &custom_person_ids,
        &reciprocal_adj,
        merge_epsilon,
    );
    // 7b. Refine: chained labels can fuse several identities into one giant
    // cluster (or drag unrelated faces into a good one). Recursively split
    // clusters whose halves are clearly different people, then drop faces too
    // far from their own cluster center.
    let merged_clusters = refine_mixed_clusters(
        merged_clusters,
        &parsed_embeddings,
        &qualities,
        &file_ids,
        &custom_person_ids,
        threshold,
    );
    progress_fn(ClusterProgress {
        phase: "merge".to_string(),
        current: cluster_count,
        total: cluster_count,
    });
    drop(parsed_embeddings);

    if is_cancelled_fn() {
        return Ok(Vec::new());
    }

    // 8. Filter tiny clusters — singleton faces stay unassigned instead of
    // becoming dozens of one-face "people".
    const MIN_SAMPLES: usize = t_common::MIN_SAMPLES;
    let valid_clusters: Vec<Vec<usize>> = merged_clusters
        .into_iter()
        .filter(|cluster| cluster.len() >= MIN_SAMPLES)
        .collect();
    Ok(valid_clusters)
}

/// The threshold of the last clustering run, so the settings page can show
/// which threshold was really used.
static LAST_CLUSTER_OUTCOME: std::sync::OnceLock<std::sync::Mutex<Option<ClusterOutcome>>> =
    std::sync::OnceLock::new();

fn record_cluster_outcome(outcome: ClusterOutcome) {
    let state = LAST_CLUSTER_OUTCOME.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = state.lock() {
        *guard = Some(outcome);
    }
}

/// The outcome of the last clustering run, if there was one.
pub fn last_cluster_outcome() -> Option<ClusterOutcome> {
    LAST_CLUSTER_OUTCOME
        .get()
        .and_then(|state| state.lock().ok())
        .and_then(|guard| *guard)
}

mod pipeline;

pub use pipeline::cluster_faces;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrolled_cosine_similarity_matches_naive_dot() {
        for len in [0, 1, 3, 4, 7, 512, 1152] {
            let a: Vec<f32> = (0..len).map(|i| (i as f32 * 0.013).sin()).collect();
            let b: Vec<f32> = (0..len).map(|i| (i as f32 * 0.031).cos()).collect();
            let expected: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
            let actual = cosine_similarity(&a, &b);
            assert!((actual - expected).abs() < 1e-3, "len={len}: {actual} vs {expected}");
        }
    }

    #[test]
    fn runtime_accelerator_failure_falls_back_to_the_exact_cpu_path() {
        struct FailingEngine;
        impl crate::t_cluster_sim::SimEngine for FailingEngine {
            fn kind(&self) -> crate::t_cluster_sim::SimKind {
                crate::t_cluster_sim::SimKind::Cuda
            }
            fn topk(
                &mut self,
                _queries: &[f32],
                _dim: usize,
                _base: &[f32],
                _n_base: usize,
                _k: usize,
            ) -> Result<crate::t_cluster_sim::TopKResult, String> {
                Err("injected runtime OOM".to_string())
            }
            fn max_exact_faces(&self) -> usize {
                100_000
            }
        }
        let mut engine = FailingEngine;
        let mut plain_outcome = ClusterOutcome::default();
        let mut fallback_outcome = ClusterOutcome::default();
        let plain = cluster_embeddings_core(
            crate::t_cluster::calibration_tests::bimodal_inputs(false),
            0.55,
            &mut plain_outcome,
            &mut rand::rngs::StdRng::seed_from_u64(0x1A9F_E8A1),
            |_| {},
            || false,
            None,
        )
        .unwrap();
        let fallback = cluster_embeddings_core(
            crate::t_cluster::calibration_tests::bimodal_inputs(false),
            0.55,
            &mut fallback_outcome,
            &mut rand::rngs::StdRng::seed_from_u64(0x1A9F_E8A1),
            |_| {},
            || false,
            Some(&mut engine),
        )
        .unwrap();
        assert_eq!(plain, fallback, "a broken accelerator must not change the result");
    }

    #[test]
    fn temporal_prior_boosts_bursts_and_stays_neutral_without_timestamps() {
        let times = vec![Some(1000), Some(1050), Some(5000), None];
        let files = vec![1, 2, 3, 4];
        assert!(temporal_near_boost(&times, &files, 0, 1) > 1.0);
        assert_eq!(temporal_near_boost(&times, &files, 0, 2), 1.0);
        assert_eq!(temporal_near_boost(&times, &files, 0, 3), 1.0);
        assert_eq!(temporal_near_boost(&times, &files, 0, 0), 1.0);
    }

    #[test]
    fn density_microclusters_refuse_a_sparse_bridge_between_dense_groups() {
        // Two tight groups (cosine distance ~0) connected by a lone bridge
        // face half-way between them (distance ~0.5 from both).
        let e = |x: f32, y: f32| Some(vec![x, y]);
        let embeddings = vec![
            e(1.0, 0.0),
            e(1.0, 0.01),
            e(1.0, -0.01),
            e(0.0, 1.0),
            e(0.01, 1.0),
            e(-0.01, 1.0),
            e(0.707, 0.707), // sparse bridge
        ];
        let n = embeddings.len();
        let eligible = vec![true; n];
        let mut candidates = vec![Vec::new(); n];
        for i in 0..n {
            for j in 0..n {
                if i == j {
                    continue;
                }
                let sim = 1.0 - cosine_distance(embeddings[i].as_deref().unwrap(), embeddings[j].as_deref().unwrap());
                candidates[i].push((j, sim * sim));
            }
        }
        // At a 0.20 distance scale the two dense groups are tight while the
        // bridge sits ~0.29 away from them in cosine distance.
        let labels = density_microcluster_labels(n, &eligible, &candidates, &embeddings, 0.20);
        // The bridge's core distance is large (~0.5), so mutual reachability
        // blocks it and the two dense groups stay separate.
        assert_ne!(labels[0], labels[3], "dense groups must not chain through the sparse bridge");
        assert_eq!(labels[0], labels[1]);
        assert_eq!(labels[3], labels[4]);
    }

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
    fn pose_and_occlusion_signals_down_weight_profile_and_small_faces() {
        let frontal = r#"{"x":0,"y":0,"width":100,"height":120,"confidence":0.9,"landmarks":[{"x":30,"y":40},{"x":70,"y":40},{"x":50,"y":70},{"x":35,"y":95},{"x":65,"y":95}]}"#;
        let profile = r#"{"x":0,"y":0,"width":100,"height":120,"confidence":0.9,"landmarks":[{"x":20,"y":40},{"x":45,"y":40},{"x":80,"y":70},{"x":35,"y":95},{"x":45,"y":95}]}"#;
        let tiny = r#"{"x":0,"y":0,"width":8,"height":8,"confidence":0.9,"landmarks":[{"x":2,"y":3},{"x":6,"y":3},{"x":4,"y":5},{"x":2,"y":7},{"x":6,"y":7}]}"#;
        let f = face_quality_signals(frontal);
        let p = face_quality_signals(profile);
        assert!(f.min_face_ok);
        assert!(!face_quality_signals(tiny).min_face_ok);
        assert!(p.yaw_proxy > f.yaw_proxy, "asymmetric eyes/nose detect yaw");
        assert!(parse_face_quality(profile) < parse_face_quality(frontal));
        assert!(parse_face_quality(tiny) < 0.10, "tiny faces stay below the cluster floor");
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
            &[],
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
            &[],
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
            &[],
            0.2,
        );
        assert_eq!(named_guard.len(), 3);
    }

    /// The engine path must find exactly the same edges as an exhaustive
    /// scan.
    ///
    /// The hard case is a dense neighbourhood: many faces are more similar
    /// than the ones the graph should keep, so the engine's candidate list
    /// has to grow until no usable edge can hide behind it. Without that,
    /// a good edge with a lower similarity but a better quality would be
    /// lost and the clustering would differ from the exhaustive path.
    #[test]
    fn the_engine_path_matches_an_exhaustive_scan() {
        const DIM: usize = 16;
        const THRESHOLD: f32 = 0.3;
        const NEIGHBORS: usize = 16;

        fn normalized(values: Vec<f32>) -> Vec<f32> {
            let length = values.iter().map(|value| value * value).sum::<f32>().sqrt();
            values.into_iter().map(|value| value / length).collect()
        }

        /// A unit vector whose first component is close to `similarity`.
        fn face(index: usize, similarity: f32) -> Vec<f32> {
            let mut values = vec![0.0f32; DIM];
            values[0] = similarity;
            let rest = (1.0 - similarity * similarity).max(0.0).sqrt();
            for (position, slot) in values.iter_mut().enumerate().skip(1) {
                *slot = rest * (((index * 7 + position * 3) % 11) as f32 / 11.0 - 0.5);
            }
            normalized(values)
        }

        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        let mut qualities: Vec<f32> = Vec::new();
        // The face everything else is compared against.
        embeddings.push(Some(face(1, 0.95)));
        qualities.push(1.0);
        // 100 faces that are more similar but have a poor quality.
        for index in 0..100usize {
            embeddings.push(Some(face(index + 10, 0.95)));
            qualities.push(0.2);
        }
        // 100 faces that are less similar but have the best quality: the
        // graph should prefer them.
        for index in 0..100usize {
            embeddings.push(Some(face(index + 200, 0.85)));
            qualities.push(1.0);
        }
        // 20 unrelated faces.
        for index in 0..20usize {
            embeddings.push(Some(face(index + 500, 0.1)));
            qualities.push(0.5);
        }
        let n = embeddings.len();
        let file_ids: Vec<i64> = (0..n)
            .map(|index| i64::try_from(index).unwrap_or(0))
            .collect();
        let custom_person_ids: Vec<Option<i64>> = vec![None; n];
        let folder_keys: Vec<Option<usize>> = vec![None; n];
        let eligible: Vec<bool> = vec![true; n];

        let mut engine = crate::t_cluster_sim::CpuSimEngine::new();
        let engine_lists = engine_candidate_lists(
            &mut engine,
            &embeddings,
            &qualities,
            &file_ids,
            &custom_person_ids,
            &folder_keys,
            &[],
            &[],
            &eligible,
            THRESHOLD,
            DIM,
            NEIGHBORS,
        )
        .expect("engine candidate lists");

        // The exhaustive reference: every pair, no candidate list at all.
        let quality_factor = |quality: f32| 0.2 + 0.8 * quality.clamp(0.0, 1.0);
        let mut reference: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
        for left in 0..n {
            for right in (left + 1)..n {
                let (Some(left_embedding), Some(right_embedding)) =
                    (embeddings[left].as_ref(), embeddings[right].as_ref())
                else {
                    continue;
                };
                let similarity: f32 = left_embedding
                    .iter()
                    .zip(right_embedding.iter())
                    .map(|(a, b)| a * b)
                    .sum();
                if 1.0 - similarity >= THRESHOLD {
                    continue;
                }
                let mut weight = similarity
                    * similarity
                    * quality_factor(qualities[left])
                    * quality_factor(qualities[right]);
                weight *= folder_prior_boost(
                    folder_keys[left],
                    folder_keys[right],
                    &[],
                    &[],
                );
                insert_top_k(&mut reference[left], (right, weight), NEIGHBORS);
                insert_top_k(&mut reference[right], (left, weight), NEIGHBORS);
            }
        }
        assert_eq!(
            engine_lists, reference,
            "the engine path must find the same edges as the exhaustive scan"
        );
    }}
#[cfg(test)]
mod calibration_tests {
    use super::calibrate_cluster_threshold;
    use super::StdRng;
    use super::SeedableRng;
    use rand::Rng;

    fn sample(modes: &[(f32, f32, usize)], seed: u64) -> Vec<f32> {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut sims = Vec::new();
        for &(mean, spread, count) in modes {
            for _ in 0..count {
                let noise: f32 = (0..3).map(|_| rng.r#gen::<f32>() - 0.5).sum::<f32>();
                sims.push((mean + spread * noise / 1.5).clamp(0.0, 0.999));
            }
        }
        sims
    }

    #[test]
    fn bimodal_library_finds_valley() {
        // 100 genuine faces (NN sim ~0.88) + 25 impostor-NN faces (~0.42):
        // the valley sits between the modes, well above the low 0.42 default.
        let sims = sample(&[(0.88, 0.05, 100), (0.42, 0.06, 40)], 7);
        let calibrated = calibrate_cluster_threshold(&sims, 0.55);
        assert!(calibrated > 0.55, "got {calibrated}");
        assert!(calibrated <= 0.65, "got {calibrated}");
    }

    #[test]
    fn single_identity_library_keeps_user_threshold() {
        // Unimodal high distribution (one person): no valley, no change.
        let sims = sample(&[(0.84, 0.05, 100)], 11);
        assert!((calibrate_cluster_threshold(&sims, 0.60) - 0.60).abs() < 1e-6);
    }

    #[test]
    fn tiny_library_keeps_user_threshold() {
        let sims = sample(&[(0.85, 0.06, 30), (0.45, 0.08, 10)], 13);
        let _ = &sims;
        assert!((calibrate_cluster_threshold(&sims, 0.55) - 0.55).abs() < 1e-6);
    }

    #[test]
    fn calibration_respects_user_slider_clamp() {
        // Even an extreme valley cannot move the threshold more than
        // 0.15 down / 0.10 up from the user's choice.
        let sims = sample(&[(0.90, 0.05, 90), (0.35, 0.10, 10)], 17);
        let calibrated = calibrate_cluster_threshold(&sims, 0.60);
        assert!(calibrated >= 0.45, "got {calibrated}");
        let calibrated_low = calibrate_cluster_threshold(&sims, 0.30);
        assert!(calibrated_low <= 0.40, "got {calibrated_low}");
    }

    /// A library whose best-neighbour distribution is bimodal: one tight
    /// group with genuine neighbours and a set of isolated faces whose
    /// nearest neighbour is an impostor.
    pub(super) fn bimodal_inputs(auto_calibrate: bool) -> super::ClusterCoreInputs {
        let mut embeddings = Vec::new();
        let mut qualities = Vec::new();
        let mut file_ids = Vec::new();
        for index in 0..80usize {
            let angle = (index % 8) as f32 * 0.005;
            embeddings.push(Some(vec![angle.cos(), angle.sin()]));
            qualities.push(0.9);
            file_ids.push(i64::try_from(index).unwrap_or(0));
        }
        // Isolated faces: each one points in its own direction, so the
        // nearest neighbour of every one of them is an impostor.
        for index in 0..30usize {
            let angle = index as f32 * 0.21;
            embeddings.push(Some(vec![angle.cos(), angle.sin()]));
            qualities.push(0.9);
            file_ids.push(i64::try_from(index + 80).unwrap_or(0));
        }
        let count = embeddings.len();
        super::ClusterCoreInputs {
            embeddings,
            qualities,
            file_ids,
            custom_person_ids: vec![None; count],
            folder_keys: vec![None; count],
            folder_parents: Vec::new(),
            folder_depths: Vec::new(),
            file_times: None,
            auto_calibrate,
        }
    }

    #[test]
    fn the_calibration_can_be_switched_off() {
        use super::{cluster_embeddings_core, ClusterOutcome};
        let mut outcome = ClusterOutcome::default();
        let mut rng = super::StdRng::seed_from_u64(0x1A9F_E8A1);
        cluster_embeddings_core(
            crate::t_cluster::calibration_tests::bimodal_inputs(false),
            0.60,
            &mut outcome,
            &mut rng,
            |_progress| {},
            || false,
            None,
        )
        .expect("clustering");
        // Off: the slider value is the threshold, unchanged.
        assert!((outcome.effective_threshold - 0.60).abs() < 1e-6);
        assert!(!outcome.auto_calibrated);
    }

    #[test]
    fn the_calibration_stays_inside_its_clamp() {
        use super::{cluster_embeddings_core, ClusterOutcome};
        let mut outcome = ClusterOutcome::default();
        let mut rng = super::StdRng::seed_from_u64(0x1A9F_E8A1);
        cluster_embeddings_core(
            bimodal_inputs(true),
            0.60,
            &mut outcome,
            &mut rng,
            |_progress| {},
            || false,
            None,
        )
        .expect("clustering");
        assert!(outcome.effective_threshold >= 0.45, "got {outcome:?}");
        assert!(outcome.effective_threshold <= 0.70, "got {outcome:?}");
        assert!((outcome.requested_threshold - 0.60).abs() < 1e-6);
    }
}

#[cfg(test)]
mod eval_tests {
    use super::evaluate_clusters;

    #[test]
    fn perfect_clustering_scores_one() {
        let truth = [0, 0, 1, 1, 2, 2];
        let pred = [5, 5, 3, 3, 9, 9];
        let metrics = evaluate_clusters(&truth, &pred).unwrap();
        assert!((metrics.bcubed_f1 - 1.0).abs() < 1e-6);
        assert!((metrics.pairwise_f1 - 1.0).abs() < 1e-6);
        assert!((metrics.cluster_count_ratio - 1.0).abs() < 1e-6);
    }

    #[test]
    fn everything_merged_scores_low() {
        // 3 true people collapsed into one predicted cluster.
        let truth = [0, 0, 1, 1, 2, 2];
        let pred = [7, 7, 7, 7, 7, 7];
        let metrics = evaluate_clusters(&truth, &pred).unwrap();
        assert!(metrics.pairwise_recall > 0.99);
        assert!(metrics.pairwise_precision < 0.5);
        assert!((metrics.cluster_count_ratio - 1.0 / 3.0).abs() < 1e-6);
    }

    #[test]
    fn over_split_halves_both_sides() {
        // Every face in its own predicted cluster.
        let truth = [0, 0, 0, 1, 1, 1];
        let pred = [0, 1, 2, 3, 4, 5];
        let metrics = evaluate_clusters(&truth, &pred).unwrap();
        assert!((metrics.pairwise_precision - 1.0).abs() < 1e-6);
        assert!(metrics.pairwise_recall < 0.01);
        assert!((metrics.cluster_count_ratio - 3.0).abs() < 1e-6);
    }

    #[test]
    fn error_shape_rates_are_zero_on_perfect_clustering() {
        let truth = [0, 0, 1, 1, 2, 2];
        let pred = [5, 5, 3, 3, 9, 9];
        let metrics = evaluate_clusters(&truth, &pred).unwrap();
        assert!(metrics.single_face_rate.abs() < 1e-6);
        assert!(metrics.mis_merged_cluster_rate.abs() < 1e-6);
        assert!(metrics.split_identity_rate.abs() < 1e-6);
    }

    #[test]
    fn error_shape_rates_localize_merge_and_split() {
        // Person 0 + person 1 merged into one cluster; person 2 split over
        // two two-member clusters.
        let truth = [0, 0, 1, 1, 2, 2, 2, 2];
        let pred = [0, 0, 0, 0, 1, 1, 2, 2];
        let metrics = evaluate_clusters(&truth, &pred).unwrap();
        // 1 of 3 predicted clusters mixes identities (the {0,1} cluster).
        assert!((metrics.mis_merged_cluster_rate - 1.0 / 3.0).abs() < 1e-6);
        // 1 of 3 identities (person 2) is spread over clusters {1, 2}.
        assert!((metrics.split_identity_rate - 1.0 / 3.0).abs() < 1e-6);
        assert!(metrics.single_face_rate.abs() < 1e-6);
    }
}

#[cfg(test)]
mod dataset_eval_tests {
    use super::{evaluate_embedding_dataset, EvalFace};

    fn face(embedding: [f32; 2], truth: usize, file_id: i64) -> EvalFace {
        let norm = (embedding[0] * embedding[0] + embedding[1] * embedding[1]).sqrt();
        EvalFace {
            embedding: vec![embedding[0] / norm, embedding[1] / norm],
            quality: 0.9,
            file_id,
            truth,
        }
    }

    #[test]
    fn dataset_eval_recovers_three_well_separated_identities() {
        // Three tight identity groups around (1,0), (0,1), (-1,0), two faces
        // each in distinct files.
        let faces = vec![
            face([1.0, 0.05], 0, 1),
            face([1.0, -0.05], 0, 2),
            face([0.05, 1.0], 1, 3),
            face([-0.05, 1.0], 1, 4),
            face([-1.0, 0.05], 2, 5),
            face([-1.0, -0.05], 2, 6),
        ];
        let metrics = evaluate_embedding_dataset(&faces, 0.55, None).unwrap();
        assert!(metrics.bcubed_f1 > 0.99, "f1 = {}", metrics.bcubed_f1);
        assert!(metrics.pairwise_f1 > 0.99);
        assert!((metrics.cluster_count_ratio - 1.0).abs() < 1e-6);
        assert!(metrics.mis_merged_cluster_rate.abs() < 1e-6);
        assert!(metrics.split_identity_rate.abs() < 1e-6);
        assert!(metrics.single_face_rate.abs() < 1e-6);
    }

    #[test]
    fn same_file_faces_never_merge() {
        // Two distinct identities rendered inside the same photo file: the
        // same-file constraint must keep them apart even at a generous
        // threshold.
        let mut faces = vec![
            face([1.0, 0.1], 0, 100),
            face([1.0, -0.1], 0, 101),
            face([-1.0, 0.1], 1, 100),
            face([-1.0, -0.1], 1, 102),
        ];
        // A same-file couple of near-identical crops of the same person is
        // also fine: same file still blocks the edge.
        faces.push(face([0.9, 0.0], 0, 100));
        let metrics = evaluate_embedding_dataset(&faces, 0.90, None).unwrap();
        assert!(
            metrics.mis_merged_cluster_rate.abs() < 1e-6,
            "rate = {}",
            metrics.mis_merged_cluster_rate
        );
    }

    #[test]
    fn low_quality_faces_stay_unassigned_as_singletons() {
        // Identity 0 has two eligible faces plus one below the quality floor;
        // identity 1 has two eligible faces. Only the low-quality face may
        // end up unassigned.
        let mut low = face([1.0, 0.02], 0, 1);
        low.quality = 0.05; // below MIN_CLUSTER_QUALITY
        let faces = vec![
            low,
            face([1.0, 0.05], 0, 2),
            face([1.0, -0.05], 0, 3),
            face([0.05, 1.0], 1, 4),
            face([-0.05, 1.0], 1, 5),
        ];
        let metrics = evaluate_embedding_dataset(&faces, 0.55, None).unwrap();
        assert!((metrics.single_face_rate - 0.20).abs() < 1e-6, "rate = {}", metrics.single_face_rate);
        assert!(metrics.mis_merged_cluster_rate.abs() < 1e-6);
        // The truth identities are each intact in one predicted cluster; the
        // singleton label of the low-quality face carries only its own
        // identity, so no identity is split.
        assert!(metrics.split_identity_rate.abs() < 1e-6, "sir = {}", metrics.split_identity_rate);
    }

    #[test]
    fn empty_dataset_is_an_error() {
        let faces: Vec<EvalFace> = Vec::new();
        assert!(evaluate_embedding_dataset(&faces, 0.55, None).is_err());
    }
}

#[cfg(test)]
#[allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
mod algorithm_bench {
    //! Deterministic synthetic benchmarks (P1-2): score the production
    //! clustering pipeline on scenarios that stress the stage-2 merge
    //! (chained over-splits), k-reciprocal reranking (hard negatives) and
    //! quality floors. Run with:
    //! cargo test --lib algorithm_bench -- --nocapture --ignored
    use super::{evaluate_embedding_dataset, refine_mixed_clusters, EvalFace};

    struct Lcg(u64);
    impl Lcg {
        fn next_f32(&mut self) -> f32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f32 / (u32::MAX >> 1) as f32) - 1.0
        }
        fn gauss(&mut self) -> f32 {
            // sum of 3 uniforms, centered: cheap bell-ish noise, deterministic
            (self.next_f32() + self.next_f32() + self.next_f32()) / 1.5
        }
    }

    fn face_at<const D: usize>(center: [f32; D], sigma: f32, rng: &mut Lcg, truth: usize, file_id: i64, quality: f32) -> EvalFace {
        // Production embeddings are L2-normalized at parse time; the bench
        // must match that semantics or the merge-evidence similarities (true
        // cosine) are wrong.
        let raw: Vec<f32> = center
            .iter()
            .map(|c| c + sigma * rng.gauss())
            .collect();
        let norm = raw.iter().map(|v| v * v).sum::<f32>().sqrt();
        let embedding = if norm > 0.0 {
            raw.iter().map(|v| v / norm).collect()
        } else {
            raw
        };
        EvalFace { embedding, quality, file_id, truth }
    }

    fn report(name: &str, threshold: f32, faces: &[EvalFace]) {
        let metrics = evaluate_embedding_dataset(faces, threshold, None).unwrap();
        eprintln!(
            "bench {name}: f1={:.4} pF1={:.4} ratio={:.3} sfr={:.3} mmr={:.3} sir={:.3}",
            metrics.bcubed_f1,
            metrics.pairwise_f1,
            metrics.cluster_count_ratio,
            metrics.single_face_rate,
            metrics.mis_merged_cluster_rate,
            metrics.split_identity_rate
        );
    }

    #[test]
    #[ignore = "benchmark: run with --ignored --nocapture"]
    fn synthetic_benchmarks() {
        // D1 easy: 20 identities x 12 faces, orthogonal one-hot centers on a
        // 32-dim basis, sigma 0.08. Truly well separated.
        let mut rng = Lcg(11);
        let mut faces = Vec::new();
        for id in 0..20usize {
            let mut center = [0.0f32; 32];
            center[id] = 0.9;
            for k in 0..12 {
                faces.push(face_at(center, 0.08, &mut rng, id, (id * 100 + k) as i64, 0.9));
            }
        }
        report("D1_easy", 0.55, &faces);

        // D2 hard negatives: 5 identity pairs whose centers sit at cosine
        // ~0.62 (distance ~0.38) from each other -- below the 0.55 threshold
        // in similarity terms, so a careless merge bridges them.
        let mut rng = Lcg(22);
        let mut faces = Vec::new();
        for pair in 0..5usize {
            let mut center_a = [0.0f32; 32];
            let mut center_b = [0.0f32; 32];
            center_a[2 * pair] = 0.9;
            center_a[2 * pair + 1] = 0.435;
            center_b[2 * pair] = 0.9;
            center_b[2 * pair + 1] = -0.435;
            for k in 0..10 {
                faces.push(face_at(center_a, 0.10, &mut rng, 2 * pair, ((2 * pair) * 100 + k) as i64, 0.85));
                faces.push(face_at(center_b, 0.10, &mut rng, 2 * pair + 1, ((2 * pair + 1) * 100 + k) as i64, 0.85));
            }
        }
        report("D2_hard_negatives", 0.55, &faces);

        // D3 viewpoint spread: each identity has 3 viewpoint sub-groups in a
        // 16-dim basis (per-id primary dim, per-id +/- view dims) so
        // different identities never share coordinates. The +/- view pair
        // sits at cosine ~0.39 (distance ~0.61, just above the threshold)
        // while the plain view is close to both -- stage-1 may split the
        // identity, and only a centroid merge that chains through the plain
        // view can recover it.
        let mut rng = Lcg(33);
        let mut faces = Vec::new();
        for id in 0..8usize {
            let mut center_v0 = [0.0f32; 16];
            let mut center_v1 = [0.0f32; 16];
            let mut center_v2 = [0.0f32; 16];
            center_v0[id] = 0.9;
            center_v1[id] = 0.9;
            center_v1[8 + id] = 0.55;
            center_v2[id] = 0.9;
            center_v2[8 + id] = -0.55;
            let centers = [center_v0, center_v1, center_v2];
            for (view, center) in centers.iter().enumerate() {
                for k in 0..8 {
                    faces.push(face_at(*center, 0.06, &mut rng, id, (id * 100 + view * 20 + k) as i64, 0.9));
                }
            }
        }
        report("D3_viewpoint_split", 0.55, &faces);
        report("D4_quality_noise", 0.55, &faces);

        // D5 same-photo pairs: two identities appear together in files.
        let mut rng = Lcg(55);
        let mut faces = Vec::new();
        for f in 0..10usize {
            faces.push(face_at([0.9, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 0.08, &mut rng, 0, f as i64, 0.9));
            faces.push(face_at([0.0, 0.9, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 0.08, &mut rng, 1, f as i64, 0.9));
            faces.push(face_at([0.0, 0.0, 0.9, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 0.08, &mut rng, 2, f as i64, 0.9));
        }
        report("D5_same_photo", 0.55, &faces);
    }

    /// Sticky human decisions: a reviewed person (confirmed / renamed / merged
    /// into) keeps its id, name, faces, and review marker through a full
    /// re-clustering run, even when the machine would group the faces
    /// differently. Unreviewed faces are still re-clustered.
    #[test]
    fn reviewed_persons_keep_their_faces_through_a_full_reclustering() {
        use rusqlite::params;

        let catalog = crate::t_sqlite::scan_test_support::Catalog::new();
        let (_, folder) = catalog.album("faces", true);
        let folder_id = folder.id.unwrap();
        let conn = crate::t_sqlite::open_conn().unwrap();
        conn.execute(
            "INSERT INTO afiles (id, folder_id, name, size)
             VALUES (1, ?1, 'a.jpg', 0), (2, ?1, 'b.jpg', 0), (3, ?1, 'c.jpg', 0), (4, ?1, 'd.jpg', 0)",
            [folder_id],
        )
        .unwrap();

        let bbox = r#"{"width":100,"height":100,"confidence":0.99}"#;
        let embedding = |axis: usize| -> Vec<u8> {
            let mut vector = [0.0f32; 8];
            vector[axis] = 1.0;
            vector
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect()
        };
        let insert_face = |id: i64, file_id: i64, axis: usize, person_id: Option<i64>| {
            conn.execute(
                "INSERT INTO faces (id, file_id, person_id, embedding, embedding_model, bbox) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    file_id,
                    person_id,
                    embedding(axis),
                    crate::t_common::EMBEDDING_TAG_FAST,
                    bbox
                ],
            )
            .unwrap();
        };
        // Faces 1/2 (axis 0) belong to the reviewed seed person "Alice".
        // Faces 3/4 (axis 1) are unreviewed; the machine may do what it wants.
        let seed_id: i64 = conn
            .query_row(
                "INSERT INTO persons (id, name, name_source, reviewed_at, created_at)
                 VALUES (100, 'Alice', 0, 12345, 1) RETURNING id",
                [],
                |row| row.get(0),
            )
            .unwrap();
        insert_face(1, 1, 0, Some(seed_id));
        insert_face(2, 2, 0, Some(seed_id));
        insert_face(3, 3, 1, None);
        insert_face(4, 4, 1, None);

        let assigned = crate::t_cluster::cluster_faces(0.5, false, crate::t_common::EMBEDDING_TAG_FAST, |_| {}, || false).unwrap();
        // 2 seed faces re-attached verbatim + 2 unreviewed faces machine-assigned.
        assert_eq!(assigned, 4);

        // The seed person survived verbatim: same id, name, marker, and faces.
        let (name, reviewed_at): (String, i64) = conn
            .query_row(
                "SELECT name, reviewed_at FROM persons WHERE id = 100",
                [],
                |row| Ok((row.get(0).unwrap(), row.get(1).unwrap())),
            )
            .unwrap();
        assert_eq!(name, "Alice");
        assert_eq!(reviewed_at, 12345);
        for face_id in [1, 2] {
            let owner: i64 = conn
                .query_row(
                    "SELECT person_id FROM faces WHERE id = ?1",
                    [face_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(owner, seed_id, "seed face must keep its person");
        }

        // The unreviewed pair was clustered into its own machine person.
        let machine_owner: i64 = conn
            .query_row(
                "SELECT person_id FROM faces WHERE id = 3",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let other_owner: i64 = conn
            .query_row(
                "SELECT person_id FROM faces WHERE id = 4",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            machine_owner, other_owner,
            "the unreviewed pair shares one machine person"
        );
        assert_ne!(machine_owner, seed_id);
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM persons", [], |row| row.get(0))
            .unwrap();
        assert_eq!(total, 2, "seed + one machine person, no duplicates");
    }

    fn unit(values: [f32; 4]) -> Vec<f32> {
        let norm = (values[0] * values[0] + values[1] * values[1] + values[2] * values[2] + values[3] * values[3]).sqrt();
        values.iter().map(|value| value / norm).collect()
    }

    /// A cluster that chained two identities together is divided again: the
    /// halves' centroids sit far below the split ceiling, so the bisection is
    /// accepted and each piece is one identity.
    #[test]
    fn refinement_splits_a_chained_cluster_into_its_identities() {
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        let mut qualities: Vec<f32> = Vec::new();
        let mut file_ids: Vec<i64> = Vec::new();
        for index in 0..10usize {
            let jitter = 0.02 * index as f32;
            embeddings.push(Some(unit([1.0, jitter, 0.0, 0.0])));
            qualities.push(0.9);
            file_ids.push(index as i64 + 1);
        }
        for index in 0..10usize {
            let jitter = 0.02 * index as f32;
            embeddings.push(Some(unit([0.1, 0.995, jitter, 0.0])));
            qualities.push(0.9);
            file_ids.push(index as i64 + 101);
        }
        let unnamed = vec![None; 20];
        let refined = refine_mixed_clusters(
            vec![(0..20).collect()],
            &embeddings,
            &qualities,
            &file_ids,
            &unnamed,
            0.55,
        );
        assert_eq!(refined.len(), 2, "a chained cluster splits into two identities");
        for cluster in &refined {
            assert_eq!(cluster.len(), 10);
            let all_first = cluster.iter().all(|&member| member < 10);
            let all_second = cluster.iter().all(|&member| member >= 10);
            assert!(all_first || all_second, "each piece is one identity: {cluster:?}");
        }
    }

    /// A viewpoint-spread identity (D3) has sub-centroids around 0.5 cosine:
    /// that is above the split ceiling, so it stays one person.
    #[test]
    fn refinement_keeps_a_viewpoint_spread_identity_together() {
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        let qualities: Vec<f32> = vec![0.9; 24];
        let file_ids: Vec<i64> = (0..24).map(|index| index as i64 + 1).collect();
        for center in [
            [0.9, 0.0, 0.0, 0.0],
            [0.9, 0.55, 0.0, 0.0],
            [0.9, -0.55, 0.0, 0.0],
        ] {
            for index in 0..8usize {
                let mut values = center;
                values[3] = 0.01 * index as f32;
                embeddings.push(Some(unit(values)));
            }
        }
        let unnamed = vec![None; 24];
        let refined = refine_mixed_clusters(
            vec![(0..24).collect()],
            &embeddings,
            &qualities,
            &file_ids,
            &unnamed,
            0.55,
        );
        assert_eq!(refined.len(), 1, "viewpoint spread must not be split: {refined:?}");
        assert_eq!(refined[0].len(), 24);
    }

    /// Loose faces leave the cluster they were dragged into: the one that
    /// resembles another cluster joins it, the one that resembles nothing is
    /// unassigned instead of contaminating a person.
    #[test]
    fn refinement_moves_or_drops_loose_members() {
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        let mut qualities: Vec<f32> = Vec::new();
        let mut file_ids: Vec<i64> = Vec::new();
        // Cluster A: 12 faces of identity 0.
        for _ in 0..12 {
            embeddings.push(Some(unit([1.0, 0.0, 0.0, 0.0])));
            qualities.push(0.9);
            file_ids.push(file_ids.len() as i64 + 1);
        }
        // Cluster B: 12 faces of identity 1.
        for _ in 0..12 {
            embeddings.push(Some(unit([0.0, 1.0, 0.0, 0.0])));
            qualities.push(0.9);
            file_ids.push(file_ids.len() as i64 + 1);
        }
        let bo = 216; // cross-photo loose face that resembles identity 1
        let orphan = 217; // loose face that resembles nothing
        embeddings.push(Some(unit([0.0, 1.0, 0.0, 0.0])));
        qualities.push(0.9);
        file_ids.push(bo);
        embeddings.push(Some(unit([0.0, 0.0, 1.0, 0.0])));
        qualities.push(0.9);
        file_ids.push(orphan);
        let unnamed = vec![None; embeddings.len()];
        // The loose faces were chained into cluster A.
        let mut cluster_a: Vec<usize> = (0..12).collect();
        cluster_a.push(24);
        cluster_a.push(25);
        let cluster_b: Vec<usize> = (12..24).collect();
        let refined = refine_mixed_clusters(
            vec![cluster_a, cluster_b],
            &embeddings,
            &qualities,
            &file_ids,
            &unnamed,
            0.55,
        );
        assert_eq!(refined.len(), 2);
        let identity_two = refined
            .iter()
            .find(|cluster| cluster.contains(&12))
            .expect("identity 1 cluster exists");
        assert_eq!(identity_two.len(), 13, "the resembling loose face joined");
        assert!(identity_two.contains(&24));
        let everyone: Vec<usize> = refined.iter().flatten().copied().collect();
        assert!(!everyone.contains(&25), "the unmatched loose face is unassigned");
        for cluster in &refined {
            assert!(!cluster.contains(&25));
        }
    }

    /// Real-gallery functional check (⑨): runs the temporal-prior A/B path on
    /// a local test gallery. HARD RULE (user, 2026-12-26): local galleries are
    /// FUNCTIONAL TEST MATERIAL ONLY — the printed numbers are ephemeral
    /// observations that must NEVER be recorded as a benchmark, reference, or
    /// baseline anywhere. Proxy labels (folder identities) too. Requires a v3
    /// dataset built by `lap face-dump --sample ... --identity-map ...`.
    #[test]
    #[ignore = "real-gallery A/B; needs .verify/dataset_west_s1.bin (v3 format)"]
    fn real_gallery_ab_temporal_prior() {
        use crate::t_face::dump::read_dataset;
        use std::collections::HashSet;

        let path = std::path::Path::new(".verify/dataset_west_s1.bin");
        if !path.exists() {
            eprintln!("dataset_west_s1.bin missing — build it with lap face-dump first");
            return;
        }
        let dataset = read_dataset(path).unwrap();
        let dim = dataset.dim;
        let faces: Vec<EvalFace> = (0..dataset.count)
            .map(|index| EvalFace {
                embedding: dataset.embeddings[index * dim..(index + 1) * dim].to_vec(),
                quality: dataset.quality[index],
                file_id: i64::from(dataset.file_ids[index]),
                truth: usize::try_from(dataset.identities[index]).unwrap_or(0),
            })
            .collect();
        let times: Vec<Option<i64>> = dataset
            .taken_dates
            .iter()
            .map(|&ts| if ts > 0 { Some(ts) } else { None })
            .collect();
        let with_times = times.iter().filter(|t| t.is_some()).count();
        eprintln!(
            "dataset: {} faces, {} identities, {} with EXIF capture time",
            dataset.count,
            dataset.identities.iter().collect::<HashSet<_>>().len(),
            with_times
        );

        eprintln!(
            "{:>8} {:>10} {:>12} {:>12} {:>12} {:>12}",
            "threshold", "prior", "bcubed_f1", "bcubed_p", "bcubed_r", "pairwise_f1"
        );
        for threshold in [0.40f32, 0.45, 0.50] {
            for (label, times) in [("on", Some(times.clone())), ("off", None)] {
                let metrics = evaluate_embedding_dataset(&faces, threshold, times).unwrap();
                eprintln!(
                    "{:>8} {:>10} {:>12.4} {:>12.4} {:>12.4} {:>12.4}",
                    threshold,
                    label,
                    metrics.bcubed_f1,
                    metrics.bcubed_precision,
                    metrics.bcubed_recall,
                    metrics.pairwise_f1
                );
            }
        }
    }
}

// Gated diagnostic: run the REAL clustering pipeline against a COPY of a
// user's library to surface errors that the indexing worker swallows
// (`eprintln!` + total_persons = 0). Activated only when
// LAP_CLUSTER_DEBUG_PROFILE points at a prepared profile dir containing
// data/libraries/default.db; skipped everywhere else (CI, normal runs).
#[cfg(test)]
mod cluster_debug_repro {
    #[test]
    fn debug_cluster_on_user_db_copy() {
        let Ok(profile) = std::env::var("LAP_CLUSTER_DEBUG_PROFILE") else {
            return;
        };
        if profile.is_empty() {
            return;
        }
        // Test builds short-circuit get_app_data_dir() to a temp root when the
        // identifier is unset, so pin the identifier first, then point the
        // profile override at the prepared copy.
        crate::t_config::set_app_identifier("com.julyx10.lap");
        // Safety: single-threaded gated diagnostic; env is read lazily by t_config.
        unsafe { std::env::set_var("LAP_PROFILE_DIR", &profile); }
        let started = std::time::Instant::now();
        let result = crate::t_cmds::with_current_library("default", || {
            crate::t_cluster::cluster_faces(0.60, true, "r50", |_| {}, || false)
        });
        let elapsed = started.elapsed();
        match result {
            Ok(persons) => println!("[cluster-debug] OK: {persons} persons in {elapsed:?}"),
            Err(e) => println!("[cluster-debug] FAILED after {elapsed:?}: {e}"),
        }
    }
}
