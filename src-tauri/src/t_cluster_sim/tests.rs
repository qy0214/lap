use super::{CpuSimEngine, GpuSimEngine, SimEngine, SimKind};

fn random_vec(len: usize, seed: u64) -> Vec<f32> {
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let value = ((state >> 33) as f32 / (u32::MAX as f32)) * 2.0 - 1.0;
        out.push(value);
    }
    out
}

/// Column-major base: the embedding of column j is base[k * n + j].
fn base_matrix(columns: &[Vec<f32>], dim: usize) -> Vec<f32> {
    let n = columns.len();
    let mut base = vec![0.0f32; dim * n];
    for (j, column) in columns.iter().enumerate() {
        for (k, value) in column.iter().enumerate().take(dim) {
            base[k * n + j] = *value;
        }
    }
    base
}

#[test]
fn cpu_engine_finds_the_closest_column() {
    let dim = 32;
    let columns: Vec<Vec<f32>> = (0..64usize)
        .map(|index| random_vec(dim, index as u64 + 1))
        .collect();
    let base = base_matrix(&columns, dim);
    let queries: Vec<f32> = columns[7].clone();
    let mut engine = CpuSimEngine::new();
    let result = engine
        .topk(&queries, dim, &base, columns.len(), 3)
        .expect("cpu topk");
    assert_eq!(result.indices[0], 7, "the query must find itself");
    // The engine returns the raw dot product; the production embeddings are
    // normalised, so the dot product is the cosine there.
    let self_dot: f32 = queries.iter().map(|value| value * value).sum();
    assert!(
        (result.values[0] - self_dot).abs() < 1e-4,
        "the query must match itself"
    );
    assert!(result.values[0] >= result.values[1]);
    assert!(result.values[1] >= result.values[2]);
    // The neighbours outside the list must not be better than the last one
    // inside it.
    let outside = (0..columns.len())
        .filter(|index| {
            *index != result.indices[0]
                && *index != result.indices[1]
                && *index != result.indices[2]
        })
        .map(|index| {
            queries
                .iter()
                .zip(columns[index].iter())
                .map(|(left, right)| left * right)
                .sum::<f32>()
        })
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        result.values[2] >= outside - 1e-5,
        "the third neighbour must beat every column outside the list"
    );
}

#[test]
fn cpu_engine_matches_a_brute_force_scan() {
    let dim = 16;
    let columns: Vec<Vec<f32>> = (0..48usize)
        .map(|index| random_vec(dim, index as u64 + 100))
        .collect();
    let base = base_matrix(&columns, dim);
    let queries = random_vec(dim * 5, 7);
    let mut engine = CpuSimEngine::new();
    let result = engine.topk(&queries, dim, &base, columns.len(), 4).expect("cpu topk");
    for row in 0..5 {
        let query = &queries[row * dim..(row + 1) * dim];
        let mut scores: Vec<(f32, usize)> = columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let dot: f32 = query
                    .iter()
                    .zip(column.iter())
                    .map(|(left, right)| left * right)
                    .sum();
                (dot, index)
            })
            .collect();
        scores.sort_by(|left, right| right.0.total_cmp(&left.0));
        assert_eq!(result.indices[row * 4], scores[0].1);
        assert!((result.values[row * 4] - scores[0].0).abs() < 1e-5);
    }
}

#[test]
fn the_engine_falls_back_to_the_cpu_backend() {
    let engine = super::build_engine(None, 512);
    assert_eq!(engine.kind(), SimKind::Cpu);
}

/// A tiny library must stay on the CPU: one accelerator session run costs
/// more than the whole computation. A large library must use it.
#[test]
fn the_accelerator_is_only_used_when_it_pays_off() {
    assert!(!super::gpu_pays_off(0, 512));
    assert!(!super::gpu_pays_off(10, 512));
    assert!(!super::gpu_pays_off(150, 512));
    assert!(super::gpu_pays_off(200, 512));
    assert!(super::gpu_pays_off(4096, 512));
    // A degenerate embedding size never reaches the accelerator.
    assert!(!super::gpu_pays_off(100_000, 0));
}

/// Store a decision in the (temporary) test profile.
fn store_test_decision(effective: crate::t_ep::EpKind) {
    store_test_decision_for("auto", effective);
}

/// Store a decision that answers a specific preference.
fn store_test_decision_for(requested: &str, effective: crate::t_ep::EpKind) {
    let decided_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| u64::try_from(value.as_millis()).unwrap_or(u64::MAX));
    crate::t_ep::store_decision(&crate::t_ep::EpDecision {
        requested: requested.to_string(),
        effective,
        device: Some(0),
        adapter: None,
        probes: Vec::new(),
        decided_at,
    });
}

/// The production path follows the cached decision, and the user's
/// preference can veto it.
#[test]
fn the_clustering_backend_follows_the_cached_decision() {
    let _ = crate::t_ep::set_preference("auto");
    store_test_decision(crate::t_ep::EpKind::Cuda);
    assert_eq!(
        super::cached_provider(),
        Some(crate::t_ep::EpKind::Cuda)
    );
    // A forced CPU preference vetoes a cached GPU decision. The decision
    // file still holds it: the veto has to come from the preference, not
    // from the missing file.
    let _ = crate::t_ep::set_preference("cpu");
    store_test_decision_for("cpu", crate::t_ep::EpKind::Cuda);
    assert_eq!(super::cached_provider(), None);
    // Leave the test profile as it was found.
    crate::t_ep::clear_cached_decision();
    let _ = crate::t_ep::set_preference("auto");
}

/// The cached decision really reaches the GPU engine. Needs the accelerator
/// pack, so it is an opt-in test.
#[test]
#[ignore = "needs the CUDA accelerator pack"]
fn the_clustering_backend_uses_the_gpu_when_the_decision_says_so() {
    let _ = crate::t_ep::set_preference("auto");
    store_test_decision(crate::t_ep::EpKind::Cuda);
    let engine = super::build_engine(super::cached_provider(), 512);
    assert_eq!(engine.kind(), SimKind::Cuda);
    crate::t_ep::clear_cached_decision();
    let _ = crate::t_ep::set_preference("auto");
}

/// The GPU backend must agree with the CPU backend. Needs the CUDA
/// accelerator pack, so it is an opt-in test.
#[test]
#[ignore = "needs the CUDA accelerator pack"]
fn gpu_engine_matches_the_cpu_engine() {
    let dim = 512;
    let columns: Vec<Vec<f32>> = (0..512usize)
        .map(|index| random_vec(dim, index as u64 + 9))
        .collect();
    let base = base_matrix(&columns, dim);
    let queries = random_vec(dim * 64, 21);
    let mut cpu = CpuSimEngine::new();
    let cpu_result = cpu.topk(&queries, dim, &base, columns.len(), 8).expect("cpu");
    let mut gpu = GpuSimEngine::new(SimKind::Cuda, dim).expect("gpu engine");
    let gpu_result = gpu.topk(&queries, dim, &base, columns.len(), 8).expect("gpu");
    for row in 0..64 {
        let cpu_top = cpu_result.indices[row * 8];
        let gpu_top = gpu_result.indices[row * 8];
        let cpu_value = cpu_result.values[row * 8];
        let gpu_value = gpu_result.values[row * 8];
        assert_eq!(
            cpu_top, gpu_top,
            "row {row}: cpu neighbour {cpu_top} vs gpu {gpu_top}"
        );
        assert!(
            (cpu_value - gpu_value).abs() < 1e-2,
            "row {row}: cpu {cpu_value} vs gpu {gpu_value}"
        );
    }
}

/// The GPU path hands the graph a row-major block, but the base matrix of the
/// engine is column-major. The transpose has to be exact, otherwise the GPU
/// silently returns the neighbours of a scrambled matrix.
#[test]
fn gather_block_transposes_the_column_block() {
    let dim = 3;
    let n = 5;
    let columns: Vec<Vec<f32>> = (0..n)
        .map(|j| vec![j as f32, j as f32 + 10.0, j as f32 + 20.0])
        .collect();
    let base = base_matrix(&columns, dim);
    let block = super::gather_block(&base, n, 1, 4, dim);
    assert_eq!(block.len(), dim * 3);
    assert_eq!(&block[0..3], &[1.0, 2.0, 3.0], "first component of the block");
    assert_eq!(&block[3..6], &[11.0, 12.0, 13.0], "second component");
    assert_eq!(&block[6..9], &[21.0, 22.0, 23.0], "third component");
}

/// The GPU backend computes one matrix product per column block and merges the
/// per-block top-K lists. That blocked path has to return exactly what the
/// single-pass CPU backend returns. The test runs the blocked path on the CPU,
/// so it covers the transpose and the merge without needing a GPU.
#[test]
fn the_blocked_path_matches_the_cpu_engine() {
    let dim = 8;
    let n: usize = 37;
    let columns: Vec<Vec<f32>> = (0..n)
        .map(|index| random_vec(dim, index as u64 + 31))
        .collect();
    let base = base_matrix(&columns, dim);
    let queries = random_vec(dim * 9, 5);
    let k = 5;
    let rows = queries.len() / dim;

    let mut cpu = CpuSimEngine::new();
    let expected = cpu.topk(&queries, dim, &base, n, k).expect("cpu topk");

    let block_size = 11;
    let mut values = vec![f32::NEG_INFINITY; rows * k];
    let mut indices = vec![usize::MAX; rows * k];
    let mut column = 0usize;
    while column < n {
        let end = (column + block_size).min(n);
        let block_columns = end - column;
        let block_base = super::gather_block(&base, n, column, end, dim);
        let mut block_values = vec![f32::NEG_INFINITY; rows * k];
        let mut block_indices = vec![usize::MAX; rows * k];
        for row in 0..rows {
            let query = &queries[row * dim..(row + 1) * dim];
            let mut best = vec![(f32::NEG_INFINITY, usize::MAX); k];
            for candidate in 0..block_columns {
                let mut dot = 0.0f32;
                for component in 0..dim {
                    dot += query[component] * block_base[component * block_columns + candidate];
                }
                let mut position = k - 1;
                if dot <= best[position].0 {
                    continue;
                }
                while position > 0 && best[position - 1].0 < dot {
                    best[position] = best[position - 1];
                    position -= 1;
                }
                // Block-local index: merge_topk adds the block offset.
                best[position] = (dot, candidate);
            }
            for position in 0..k {
                block_values[row * k + position] = best[position].0;
                block_indices[row * k + position] = best[position].1;
            }
        }
        super::merge_topk(
            &block_values,
            &block_indices,
            column,
            &mut values,
            &mut indices,
            rows,
            k,
        );
        column = end;
    }

    for row in 0..rows {
        assert_eq!(
            indices[row * k],
            expected.indices[row * k],
            "row {row}: blocked top-1 neighbour differs"
        );
        for position in 0..k {
            let delta = (values[row * k + position] - expected.values[row * k + position]).abs();
            assert!(delta < 1e-4, "row {row} position {position}: delta {delta}");
        }
    }
}

/// A large library makes the candidate list grow past the memory-derived
/// block width (120k faces asked for K = 1280 against 1024-column blocks),
/// and the TopK node rejects K > block columns. The block must therefore
/// never be narrower than the requested K.
#[test]
fn block_width_covers_the_requested_k() {
    let block_bytes = 256 * 1024 * 1024;
    // 103,964 query rows: the memory target gives a 1024-column block, but
    // the caller asks for 1280 neighbours.
    let width = super::block_width(block_bytes, 103_964, 1280);
    assert!(width >= 1280, "K must fit in one block, got {width}");
    // K still wins when it exceeds the memory target by a lot.
    assert_eq!(super::block_width(block_bytes, 1_000_000, 5120), 5120);
    // And a tiny problem keeps the 1024-column floor even when the memory
    // target alone would pick a narrower block.
    assert_eq!(super::block_width(1024, 16, 8), 1024);
}
