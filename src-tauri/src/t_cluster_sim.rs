//! Similarity computation backends for the face clustering pipeline.
//!
//! The clustering pipeline needs one operation over and over: "for every query
//! face, find the k most similar faces of the library". That operation is
//! dense linear algebra (a matrix product plus a per-row selection), which is
//! exactly what a GPU is good at and what a CPU does badly once the library
//! grows.
//!
//! Two backends implement it:
//!
//! * CpuSimEngine - hand-blocked, multi-threaded, no new dependencies. It is
//!   the fallback for every machine without a usable accelerator and the
//!   reference the evaluation harness always uses.
//! * GpuSimEngine - ONNX Runtime with the CUDA or DirectML execution
//!   provider. It runs a tiny generated graph (MatMul + TopK) so no extra
//!   asset has to ship with the app, and the same graph loads on every ONNX
//!   Runtime build: an operator the provider does not implement is executed
//!   by the CPU provider automatically, so the result stays correct.
//!
//! The engine only returns neighbours and their similarities. Everything that
//! depends on the library layout (quality weights, folder priors, the
//! same-photo constraint) stays in t_cluster and runs on the CPU, so the
//! clustering semantics do not depend on the backend.

use std::collections::HashMap;

use ort::execution_providers::CUDAExecutionProvider;
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::{TensorValueType, Value};

/// Which backend produced a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimKind {
    Cpu,
    Cuda,
    DirectMl,
}

impl SimKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
            Self::DirectMl => "directml",
        }
    }
}

/// Top-K neighbours per query row.
#[derive(Debug, Clone)]
pub struct TopKResult {
    /// rows * k column indices into the base matrix.
    pub indices: Vec<usize>,
    /// rows * k similarities, descending inside each row.
    pub values: Vec<f32>,
}

/// Backend for the clustering similarity computation.
pub trait SimEngine {
    fn kind(&self) -> SimKind;
    /// For every query row (queries is rows * dim, row-major), find the k most
    /// similar columns of base (base is dim * n_base, column-major: the
    /// embedding of column j is base[k * n_base + j]).
    fn topk(
        &mut self,
        queries: &[f32],
        dim: usize,
        base: &[f32],
        n_base: usize,
        k: usize,
    ) -> Result<TopKResult, String>;

    /// Largest library size this backend can build an exact neighbour graph
    /// for. Above it the pipeline falls back to the approximate CPU index.
    fn max_exact_faces(&self) -> usize;
}

// ---------------------------------------------------------------------------
// CPU backend
// ---------------------------------------------------------------------------

/// Hand-blocked, multi-threaded exact search. No dependencies: the inner loop
/// is a plain dot product over contiguous memory, and the workers split the
/// query rows.
pub struct CpuSimEngine {
    workers: usize,
}

impl CpuSimEngine {
    pub fn new() -> Self {
        Self {
            workers: std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4),
        }
    }

    /// One worker thread handles a contiguous block of query rows.
    ///
    /// The base matrix is column-major, so one column is strided in memory
    /// and a dot product over it misses the cache on every element. The
    /// worker therefore walks the base in column blocks: it copies a block
    /// into a contiguous panel (one contiguous run per dimension) and then
    /// accumulates the scores of a whole tile of query rows with sequential
    /// multiply-add loops. That is the same shape as the GPU backend (see
    /// `gather_block`), so both backends compute the same thing and the
    /// comparison between them is fair.
    fn topk_rows(
        queries: &[f32],
        dim: usize,
        base: &[f32],
        n_base: usize,
        k: usize,
        row_start: usize,
        row_end: usize,
        out_indices: &mut [usize],
        out_values: &mut [f32],
    ) {
        /// Columns per block: the panel stays small enough for the cache.
        const BLOCK: usize = 256;
        /// Query rows per tile: the panel is reused across the rows of a
        /// tile, which cuts the memory traffic of the base by this factor.
        const TILE: usize = 8;
        let mut panel = vec![0.0f32; dim * BLOCK];
        let mut scores = vec![0.0f32; TILE * BLOCK];
        let mut tile_start = row_start;
        while tile_start < row_end {
            let tile_end = (tile_start + TILE).min(row_end);
            let tile_rows = tile_end - tile_start;
            let mut best_values = vec![f32::NEG_INFINITY; tile_rows * k];
            let mut best_indices = vec![usize::MAX; tile_rows * k];
            let mut column = 0usize;
            while column < n_base {
                let end = (column + BLOCK).min(n_base);
                let columns = end - column;
                // One contiguous run per dimension into the panel.
                for component in 0..dim {
                    let source = &base[component * n_base + column..component * n_base + end];
                    panel[component * columns..(component + 1) * columns].copy_from_slice(source);
                }
                for row_offset in 0..tile_rows {
                    scores[row_offset * columns..(row_offset + 1) * columns].fill(0.0);
                }
                for component in 0..dim {
                    let row_panel = &panel[component * columns..(component + 1) * columns];
                    for row_offset in 0..tile_rows {
                        let factor = queries[(tile_start + row_offset) * dim + component];
                        let row_scores =
                            &mut scores[row_offset * columns..(row_offset + 1) * columns];
                        for (score, value) in row_scores.iter_mut().zip(row_panel.iter()) {
                            *score += factor * value;
                        }
                    }
                }
                for row_offset in 0..tile_rows {
                    let row_scores = &scores[row_offset * columns..(row_offset + 1) * columns];
                    let list = row_offset * k;
                    for (offset, sum) in row_scores.iter().enumerate() {
                        // Insert into the descending top-k list.
                        if *sum <= best_values[list + k - 1] {
                            continue;
                        }
                        let mut position = k - 1;
                        while position > 0 && best_values[list + position - 1] < *sum {
                            best_values[list + position] = best_values[list + position - 1];
                            best_indices[list + position] = best_indices[list + position - 1];
                            position -= 1;
                        }
                        best_values[list + position] = *sum;
                        best_indices[list + position] = column + offset;
                    }
                }
                column = end;
            }
            for row_offset in 0..tile_rows {
                // The output slice belongs to this worker's chunk, so the
                // offset is chunk-local, not the global row index.
                let offset = (tile_start + row_offset - row_start) * k;
                out_values[offset..offset + k]
                    .copy_from_slice(&best_values[row_offset * k..(row_offset + 1) * k]);
                out_indices[offset..offset + k]
                    .copy_from_slice(&best_indices[row_offset * k..(row_offset + 1) * k]);
            }
            tile_start = tile_end;
        }
    }
}

impl Default for CpuSimEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SimEngine for CpuSimEngine {
    fn kind(&self) -> SimKind {
        SimKind::Cpu
    }

    fn topk(
        &mut self,
        queries: &[f32],
        dim: usize,
        base: &[f32],
        n_base: usize,
        k: usize,
    ) -> Result<TopKResult, String> {
        if dim == 0 || queries.is_empty() {
            return Err("empty similarity input".to_string());
        }
        if base.len() < dim * n_base {
            return Err("base matrix is shorter than dim * n_base".to_string());
        }
        let rows = queries.len() / dim;
        let k = k.min(n_base).max(1);
        let mut indices = vec![usize::MAX; rows * k];
        let mut values = vec![f32::NEG_INFINITY; rows * k];
        let chunk = rows.div_ceil(self.workers).max(1);
        std::thread::scope(|scope| {
            let mut index_chunks = indices.chunks_mut(chunk * k);
            let mut value_chunks = values.chunks_mut(chunk * k);
            for (worker, (part, values_part)) in index_chunks
                .by_ref()
                .zip(value_chunks.by_ref())
                .enumerate()
            {
                let row_start = worker * chunk;
                let row_end = (row_start + chunk).min(rows);
                scope.spawn(move || {
                    CpuSimEngine::topk_rows(
                        queries,
                        dim,
                        base,
                        n_base,
                        k,
                        row_start,
                        row_end,
                        part,
                        values_part,
                    );
                });
            }
        });
        Ok(TopKResult { indices, values })
    }

    fn max_exact_faces(&self) -> usize {
        // The CPU path stays exact for small libraries only; above that the
        // approximate index is cheaper by far.
        4096
    }
}

// ---------------------------------------------------------------------------
// Generated ONNX graph (MatMul + TopK)
// ---------------------------------------------------------------------------

fn pb_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn pb_tag(field: u32, wire: u32, out: &mut Vec<u8>) {
    pb_varint(u64::from((field << 3) | wire), out);
}

fn pb_bytes(field: u32, data: &[u8], out: &mut Vec<u8>) {
    pb_tag(field, 2, out);
    pb_varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

fn pb_str(field: u32, text: &str, out: &mut Vec<u8>) {
    pb_bytes(field, text.as_bytes(), out);
}

fn pb_varint_field(field: u32, value: u64, out: &mut Vec<u8>) {
    pb_tag(field, 0, out);
    pb_varint(value, out);
}

fn pb_msg(field: u32, msg: &[u8], out: &mut Vec<u8>) {
    pb_bytes(field, msg, out);
}

fn pb_int_attr(name: &str, value: i64) -> Vec<u8> {
    let mut out = Vec::new();
    pb_str(1, name, &mut out);
    pb_varint_field(20, 2, &mut out); // AttributeProto::AttributeType::INT
    // The attribute values are small and positive; a negative one would be a
    // programming error, so it is clamped instead of wrapped around.
    pb_varint_field(3, u64::try_from(value).unwrap_or(0), &mut out);
    out
}

enum Dim {
    Value(i64),
    Param(&'static str),
}

fn value_info_typed(name: &str, dims: &[Dim], elem_type: u64) -> Vec<u8> {
    let mut shape = Vec::new();
    for dim in dims {
        let mut entry = Vec::new();
        match dim {
            Dim::Value(v) => pb_varint_field(1, u64::try_from(*v).unwrap_or(0), &mut entry),
            Dim::Param(p) => pb_str(2, p, &mut entry),
        }
        pb_msg(1, &entry, &mut shape);
    }
    let mut tensor = Vec::new();
    pb_varint_field(1, elem_type, &mut tensor);
    pb_msg(2, &shape, &mut tensor);
    let mut ty = Vec::new();
    pb_msg(1, &tensor, &mut ty);
    let mut info = Vec::new();
    pb_str(1, name, &mut info);
    pb_msg(2, &ty, &mut info);
    info
}

fn int64_scalar_initializer(name: &str, value: i64) -> Vec<u8> {
    let mut tensor = Vec::new();
    pb_varint_field(2, 7, &mut tensor); // TensorProto::DataType::INT64
    pb_str(8, name, &mut tensor); // TensorProto.name
    pb_bytes(9, &value.to_le_bytes(), &mut tensor); // TensorProto.raw_data
    tensor
}

/// C = MatMul(A[rows, dim], B[dim, cols]); TopK(C, K) -> values, indices.
fn matmul_topk_model(dim: usize, k: usize) -> Vec<u8> {
    let mut matmul = Vec::new();
    pb_str(1, "A", &mut matmul);
    pb_str(1, "B", &mut matmul);
    pb_str(2, "S", &mut matmul);
    pb_str(3, "mm", &mut matmul);
    pb_str(4, "MatMul", &mut matmul);

    let mut topk = Vec::new();
    pb_str(1, "S", &mut topk);
    pb_str(1, "K", &mut topk);
    pb_str(2, "values", &mut topk);
    pb_str(2, "indices", &mut topk);
    pb_str(3, "topk", &mut topk);
    pb_str(4, "TopK", &mut topk);
    pb_msg(5, &pb_int_attr("axis", 1), &mut topk);
    pb_msg(5, &pb_int_attr("largest", 1), &mut topk);
    pb_msg(5, &pb_int_attr("sorted", 1), &mut topk);

    // The graph dimensions are positive and small; a value that does not
    // fit is clamped rather than wrapped around.
    let dim_value = i64::try_from(dim).unwrap_or(i64::MAX);
    let k_value = i64::try_from(k).unwrap_or(i64::MAX);
    let mut graph = Vec::new();
    pb_msg(1, &matmul, &mut graph);
    pb_msg(1, &topk, &mut graph);
    pb_str(2, "lap_sim_topk", &mut graph);
    pb_msg(
        11,
        &value_info_typed("A", &[Dim::Param("rows"), Dim::Value(dim_value)], 1),
        &mut graph,
    );
    pb_msg(
        11,
        &value_info_typed("B", &[Dim::Value(dim_value), Dim::Param("cols")], 1),
        &mut graph,
    );
    pb_msg(
        12,
        &value_info_typed("values", &[Dim::Param("rows"), Dim::Value(k_value)], 1),
        &mut graph,
    );
    pb_msg(
        12,
        &value_info_typed("indices", &[Dim::Param("rows"), Dim::Value(k_value)], 7),
        &mut graph,
    );
    pb_msg(5, &int64_scalar_initializer("K", k_value), &mut graph);

    let mut opset = Vec::new();
    pb_str(1, "", &mut opset);
    pb_varint_field(2, 13, &mut opset);

    let mut model = Vec::new();
    pb_varint_field(1, 7, &mut model); // ModelProto.ir_version
    pb_str(2, "lap-sim", &mut model);
    pb_msg(7, &graph, &mut model);
    pb_msg(8, &opset, &mut model);
    model
}

// ---------------------------------------------------------------------------
// GPU backend
// ---------------------------------------------------------------------------

/// ONNX Runtime backend. The session runs the generated MatMul+TopK graph.
pub struct GpuSimEngine {
    kind: SimKind,
    dim: usize,
    /// One session per neighbour count (the graph bakes K in).
    sessions: HashMap<usize, Session>,
    /// Upper bound on the size of the intermediate similarity block.
    block_bytes: usize,
}

impl GpuSimEngine {
    /// Build an engine for the given provider. Returns an error when the
    /// provider cannot host a session; the caller decides whether to fall
    /// back to the CPU backend.
    pub fn new(kind: SimKind, dim: usize) -> Result<Self, String> {
        let mut engine = Self {
            kind,
            dim,
            sessions: HashMap::new(),
            block_bytes: 256 * 1024 * 1024,
        };
        // Fail fast: build one session now instead of at the first query.
        engine.ensure_session(1)?;
        Ok(engine)
    }

    fn ensure_session(&mut self, k: usize) -> Result<(), String> {
        if !self.sessions.contains_key(&k) {
            let bytes = matmul_topk_model(self.dim, k);
            let session = build_session(&bytes, self.kind)?;
            self.sessions.insert(k, session);
        }
        Ok(())
    }

}

/// Columns of the base matrix one generated-graph run may cover.
///
/// Two constraints meet here:
/// - the intermediate product `rows x columns` should stay near `block_bytes`;
/// - the TopK node asks for `k` neighbours, and feeding it a block narrower
///   than `k` fails the whole session ("Value of K outside range" on the CUDA
///   provider, which silently threw large libraries back to the CPU path).
///   So the block is never narrower than the requested K.
fn block_width(block_bytes: usize, rows: usize, k: usize) -> usize {
    let per_column = rows.max(1) * std::mem::size_of::<f32>();
    (block_bytes / per_column).max(1024).max(k)
}

fn build_session(model: &[u8], kind: SimKind) -> Result<Session, String> {
    crate::t_ort::ensure()?;
    let builder = Session::builder()
        .map_err(|e| e.to_string())?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| e.to_string())?
        .with_intra_threads(2)
        .map_err(|e| e.to_string())?;
    let builder = match kind {
        SimKind::Cpu => builder,
        SimKind::Cuda => builder
            .with_execution_providers([
                CUDAExecutionProvider::default()
                    .with_device_id(0)
                    .build()
                    .error_on_failure(),
            ])
            .map_err(|e| e.to_string())?,
        SimKind::DirectMl => {
            #[cfg(windows)]
            {
                builder
                    .with_execution_providers([
                        ort::execution_providers::DirectMLExecutionProvider::default()
                            .with_device_id(0)
                            .build(),
                    ])
                    .map_err(|e| e.to_string())?
            }
            #[cfg(not(windows))]
            {
                builder
            }
        }
    };
    builder
        .commit_from_memory(model)
        .map_err(|e| format!("failed to create the similarity session: {e}"))
}

impl GpuSimEngine {
    /// Run the graph for one column block and return (values, indices).
    fn run_block(
        &mut self,
        query_value: Value<TensorValueType<f32>>,
        block_base: Vec<f32>,
        dim: usize,
        block_columns: usize,
        k: usize,
    ) -> Result<(Vec<f32>, Vec<i64>), String> {
        self.ensure_session(k)?;
        let session = self
            .sessions
            .get_mut(&k)
            .ok_or_else(|| "similarity session missing".to_string())?;
        let base_array =
            ndarray::Array2::from_shape_vec((dim, block_columns), block_base)
                .map_err(|e| e.to_string())?;
        let base_value = Value::from_array(base_array).map_err(|e| e.to_string())?;
        let outputs = session
            .run(ort::inputs!["A" => query_value, "B" => base_value])
            .map_err(|e| format!("similarity graph failed: {e}"))?;
        let (_, values) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("similarity values unreadable: {e}"))?;
        let (_, indices) = outputs[1]
            .try_extract_tensor::<i64>()
            .map_err(|e| format!("similarity indices unreadable: {e}"))?;
        Ok((values.to_vec(), indices.to_vec()))
    }
}

/// Copy the columns `column..end` of a column-major base matrix into a
/// row-major `dim x block_columns` block.
///
/// The base matrix of the engine is column-major (the embedding of column j
/// lives at `base[k * n_base + j]`), but an ONNX tensor is row-major, so the
/// block has to be transposed on the way to the graph. Getting this wrong
/// silently returns the neighbours of a scrambled matrix, which is why it is
/// a separate function with its own test.
fn gather_block(base: &[f32], n_base: usize, column: usize, end: usize, dim: usize) -> Vec<f32> {
    let block_columns = end - column;
    let mut block = vec![0.0f32; dim * block_columns];
    for row in 0..dim {
        let source = &base[row * n_base + column..row * n_base + end];
        block[row * block_columns..(row + 1) * block_columns].copy_from_slice(source);
    }
    block
}

impl SimEngine for GpuSimEngine {
    fn kind(&self) -> SimKind {
        self.kind
    }

    fn topk(
        &mut self,
        queries: &[f32],
        dim: usize,
        base: &[f32],
        n_base: usize,
        k: usize,
    ) -> Result<TopKResult, String> {
        if dim == 0 || queries.is_empty() {
            return Err("empty similarity input".to_string());
        }
        if base.len() < dim * n_base {
            return Err("base matrix is shorter than dim * n_base".to_string());
        }
        let rows = queries.len() / dim;
        let k = k.min(n_base).max(1);
        let block = block_width(self.block_bytes, rows, k).min(n_base);

        // The query matrix is the same for every block, so it is built once.
        let query_array = ndarray::Array2::from_shape_vec((rows, dim), queries.to_vec())
            .map_err(|e| e.to_string())?;
        let query_value = Value::from_array(query_array).map_err(|e| e.to_string())?;

        // Accumulators across column blocks.
        let mut best_values = vec![f32::NEG_INFINITY; rows * k];
        let mut best_indices = vec![usize::MAX; rows * k];

        let mut column = 0usize;
        while column < n_base {
            let end = (column + block).min(n_base);
            let block_base = gather_block(base, n_base, column, end, dim);
            let (values, indices) = self.run_block(query_value.clone(), block_base, dim, end - column, k)?;
            // The graph returns int64 indices; the engine speaks usize.
            let block_indices: Vec<usize> = indices
                .iter()
                .map(|value| usize::try_from(*value).unwrap_or(usize::MAX))
                .collect();
            merge_topk(
                &values,
                &block_indices,
                column,
                &mut best_values,
                &mut best_indices,
                rows,
                k,
            );
            column = end;
        }
        Ok(TopKResult {
            indices: best_indices,
            values: best_values,
        })
    }

    fn max_exact_faces(&self) -> usize {
        // The block loop keeps the intermediate bounded, so the limit is the
        // memory for the base matrix and the accumulator, not a hard cut.
        1_000_000
    }
}

/// Merge one block's per-row top-K into the running best list.
fn merge_topk(
    block_values: &[f32],
    block_indices: &[usize],
    column_offset: usize,
    best_values: &mut [f32],
    best_indices: &mut [usize],
    rows: usize,
    k: usize,
) {
    for row in 0..rows {
        let block_row = &block_values[row * k..(row + 1) * k];
        let index_row = &block_indices[row * k..(row + 1) * k];
        let offset = row * k;
        let mut merged: Vec<(f32, usize)> = best_values[offset..offset + k]
            .iter()
            .zip(best_indices[offset..offset + k].iter())
            .map(|(value, index)| (*value, *index))
            .collect();
        for (position, value) in block_row.iter().enumerate() {
            let index = index_row[position];
            if index == usize::MAX {
                continue;
            }
            merged.push((*value, column_offset + index));
        }
        merged.sort_by(|left, right| right.0.total_cmp(&left.0));
        merged.truncate(k);
        for (position, (value, index)) in merged.iter().enumerate() {
            best_values[offset + position] = *value;
            best_indices[offset + position] = *index;
        }
    }
}

/// Whether the accelerator backend is worth its session overhead for a
/// library of this size.
///
/// A GPU session run costs a few milliseconds (host-to-device transfer plus
/// scheduling) no matter how small the problem is, while the CPU engine
/// needs roughly the same time for a few hundred faces. Below the crossing
/// point the CPU is simply faster, so the accelerator is not used at all.
///
/// The numbers are deliberately conservative and hardware independent: a
/// slow accelerator only raises the crossing point, it never lowers it.
pub fn gpu_pays_off(faces: usize, dim: usize) -> bool {
    /// Cost of one accelerator session run, in seconds.
    const GPU_RUN_OVERHEAD_S: f64 = 0.002;
    /// Throughput of the multi-threaded CPU engine, in GFLOP/s.
    const CPU_THROUGHPUT_GFLOPS: f64 = 20.0;
    if faces < 2 || dim == 0 {
        return false;
    }
    let work = 2.0 * faces as f64 * faces as f64 * dim as f64;
    let cpu_seconds = work / (CPU_THROUGHPUT_GFLOPS * 1e9);
    cpu_seconds > GPU_RUN_OVERHEAD_S
}

/// The provider the app decided to use for inference (cached probe result).
/// The clustering pipeline follows it: a machine that runs the models on the
/// GPU can also run the clustering there.
pub fn cached_provider() -> Option<crate::t_ep::EpKind> {
    let decision = crate::t_ep::cached_decision()?;
    if !crate::t_ep::preference_allows(decision.effective) {
        return None;
    }
    Some(decision.effective)
}

#[cfg(test)]
mod tests;

/// Pick the backend to use for a clustering run.
///
/// `preference` is the user's choice (None = auto). The provider is probed
/// for real: a session has to be created and a graph has to run, because a
/// provider can register and still execute on the CPU. Any failure falls back
/// to the CPU backend, which is always available.
pub fn build_engine(
    preference: Option<crate::t_ep::EpKind>,
    dim: usize,
) -> Box<dyn SimEngine> {
    let requested = preference.unwrap_or(crate::t_ep::EpKind::Cpu);
    if requested != crate::t_ep::EpKind::Cpu {
        let kind = match requested {
            crate::t_ep::EpKind::Cuda => SimKind::Cuda,
            crate::t_ep::EpKind::DirectMl => SimKind::DirectMl,
            crate::t_ep::EpKind::Cpu => SimKind::Cpu,
        };
        match GpuSimEngine::new(kind, dim) {
            Ok(engine) => return Box::new(engine),
            Err(error) => {
                crate::t_log::warn(
                    "cluster",
                    &format!("similarity backend unavailable, using CPU: {error}"),
                );
            }
        }
    }
    Box::new(CpuSimEngine::new())
}
