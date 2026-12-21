use crate::t_common;
use crate::t_sqlite::{Face, Person};
use rand::seq::SliceRandom;
use std::collections::HashMap;

/// Clustering progress information
#[derive(Clone, serde::Serialize)]
pub struct ClusterProgress {
    pub phase: String, // "graph", "iterate", "converged", "assign", "thumbnail"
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

/// Edge in the similarity graph
#[derive(Clone)]
struct Edge {
    to: usize,   // Target node index
    weight: f32, // Edge weight (similarity = 1 - distance)
}

/// Insert edge into candidate list, maintaining at most max_edges entries sorted by weight descending.
/// If list is full and new weight is smaller than the smallest, it is dropped.
fn insert_top_k(candidates: &mut Vec<(usize, f32)>, edge: (usize, f32), max_edges: usize) {
    if candidates.len() < max_edges {
        candidates.push(edge);
        candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    } else {
        // Find the smallest weight (last element after sort)
        if let Some(&(_, min_weight)) = candidates.last() {
            if edge.1 > min_weight {
                candidates.pop();
                candidates.push(edge);
                candidates
                    .sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            }
        }
    }
}

/// Run Chinese Whispers clustering on ALL faces
///
/// Memory-optimized:
/// 1. Uses slim face data (id, file_id, embedding_bytes) instead of full Face structs
/// 2. Prunes candidate edges to Top-K during build (not after), bounding memory at N * K_NEIGHBORS
/// 3. Pre-parses all embeddings once to avoid allocations in inner loop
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

    if is_cancelled_fn() {
        return Ok(0);
    }

    // 1. Reset all existing assignments and delete persons
    Face::reset_all_assignments()?;

    // 2. Get ALL faces for clustering — slim: (face_id, file_id, embedding_bytes)
    let mut slim_faces = Face::get_all_for_clustering()?;
    let n = slim_faces.len();
    if n == 0 {
        return Ok(0);
    }

    // 3. Pre-parse embeddings (do this once)
    let mut parsed_embeddings: Vec<Option<Vec<f32>>> = Vec::with_capacity(n);
    for (_id, _file_id, embedding_bytes) in &mut slim_faces {
        parsed_embeddings.push(embedding_bytes.as_deref().and_then(parse_embedding));
        embedding_bytes.take();
    }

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
            .filter_map(|(index, embedding)| embedding.as_ref().map(|value| (value, index)))
            .collect();
        hnsw.parallel_insert(&indexed);

        for (i, embedding) in parsed_embeddings.iter().enumerate() {
            if i % 256 == 0 && is_cancelled_fn() {
                return Ok(0);
            }
            let Some(emb_i) = embedding else { continue };
            for neighbour in hnsw.search(emb_i, K_NEIGHBORS * 2, SEARCH_EF) {
                let j = neighbour.d_id;
                if j == i || j >= n {
                    continue;
                }
                // Faces in the same file cannot be edges (prevents merging
                // distinct people in the same photo).
                if slim_faces[i].1 == slim_faces[j].1 {
                    continue;
                }
                let dist = neighbour.distance;
                if dist < threshold {
                    let weight = 1.0 - dist;
                    let adjusted_weight = weight * weight;
                    insert_top_k(&mut candidate_lists[i], (j, adjusted_weight), K_NEIGHBORS);
                    insert_top_k(&mut candidate_lists[j], (i, adjusted_weight), K_NEIGHBORS);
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

    // Free graph-building allocations before Chinese Whispers
    drop(candidate_lists);
    drop(parsed_embeddings);

    // 6. Run Chinese Whispers Algorithm
    let mut labels: Vec<usize> = (0..n).collect();
    let mut order: Vec<usize> = (0..n).collect();
    let mut rng = rand::thread_rng();
    let max_iterations = 20;

    for iter in 0..max_iterations {
        // Check for cancellation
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

            // Count weighted votes
            let mut label_weights: HashMap<usize, f32> = HashMap::new();
            for edge in &graph[node] {
                let neighbor_label = labels[edge.to];
                *label_weights.entry(neighbor_label).or_insert(0.0) += edge.weight;
            }

            // Find best label
            let best_label = label_weights
                .into_iter()
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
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

    // Check for cancellation before assignment
    if is_cancelled_fn() {
        return Ok(0);
    }

    // 6. Collect clusters
    let mut cluster_map: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, &label) in labels.iter().enumerate() {
        // if !graph[i].is_empty() {
        cluster_map.entry(label).or_default().push(i);
        // }
    }
    drop(graph);
    drop(labels);
    drop(order);

    // 7. Filter clusters
    const MIN_SAMPLES: usize = t_common::MIN_SAMPLES;
    let valid_clusters: Vec<_> = cluster_map
        .into_iter()
        .filter(|(_, face_indices)| face_indices.len() >= MIN_SAMPLES)
        .collect();

    let total_clusters = valid_clusters.len();

    // 8. Assign faces to persons in one transaction. Previously every person
    // and every face ran as its own autocommit statement (thousands of fsyncs
    // on a large result); batching keeps this phase sub-second.
    let total_assigned;
    {
        let conn = crate::t_sqlite::open_conn()?;
        conn.execute("BEGIN IMMEDIATE", [])
            .map_err(|e| e.to_string())?;
        let mut assigned = 0usize;
        for (cluster_idx, (_, cluster_face_indices)) in valid_clusters.into_iter().enumerate() {
            if is_cancelled_fn() {
                break;
            }

            progress_fn(ClusterProgress {
                phase: "assign".to_string(),
                current: cluster_idx + 1,
                total: total_clusters,
            });

            let person_name = format!("Person {}", cluster_idx + 1);
            let person_id = match Person::create_with_conn(&conn, Some(&person_name)) {
                Ok(id) => id,
                Err(error) => {
                    let _ = conn.execute("ROLLBACK", []);
                    return Err(error);
                }
            };

            for face_idx in cluster_face_indices {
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

    // 9. Generate thumbnails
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
