// Origin: 819da1c2029224db1cf43621a3ce1e2263ddbd38c5a2090dcebb6cce0b5e8e8f
//! The attention by blocks of GroupQueryAttention, the original's `MlasFlashAttentionGQA` (`flashattn_gqa.cpp`): the
//! online softmax of [`super::FlashAttention`] over a float key-value cache `(B, N_kv, M, H)` read by the key-value
//! head of each group of query heads, with the causal mask after the past, the local window and an additive bias.
//! A prefill (more than one query) goes by blocks of `Br` queries and `Bc` keys with the products of [`crate::gemm`];
//! a decode (one query) runs two products of a row and a matrix written out (`MlasGQADecodeQK`, `MlasGQADecodeSV`),
//! over the whole cache in one pass, or, with [`FlashAttentionGqa::flash_decoding`], over chunks of `Bc` keys whose
//! partial outputs, maxima and sums are then reduced into one row (the original's flash decoding). The kernel has no
//! softcap, smooth softmax or head sink; the operator takes its plain attention for them.
//!
//! The original splits the tasks (batch, head and query block, or batch, head and chunk) among the threads of a pool,
//! each task writing rows of the output no other task writes; [`FlashAttentionGqa::run_threaded`] splits them the
//! same way, [`FlashAttentionGqa::run`] runs them all on the caller's thread and [`FlashAttentionGqa::run_batch`]
//! those of one batch. The split does not change a result: each task computes its rows alone.

use super::flash_split::{Shape, shares};
use super::{FuncError, reduce_max, same_length, sum_exp};
use crate::gemm::{Gemm, Transpose};
use crate::inplace::StridedMut;
use crate::parallel::{
    CallingThread, Parallel, maximum_thread_count, partition_work, try_simple_parallel,
};
use crate::platform::FloatKernel;

/// The value of a masked score, the original's `std::numeric_limits<float>::lowest()`.
const MASKED: f32 = f32::MIN;

/// The independent accumulators of the decode's dot product, the original's `kLanes`.
const DECODE_LANES: usize = 8;

/// The additive attention bias `(B or 1, N or 1, S, stride)` of [`FlashAttentionGqa`].
#[derive(Clone, Copy, Debug)]
pub struct GqaAttentionBias<'a> {
    /// The values.
    pub data: &'a [f32],
    /// The distance between two rows of the bias, its last dimension.
    pub seqlen_stride: usize,
    /// The bias has one batch for all of them.
    pub broadcast_batch: bool,
    /// The bias has one head for all of them.
    pub broadcast_head: bool,
}

/// The arguments of the attention by blocks of GroupQueryAttention, the original's `MlasFlashAttentionGQAArgs` without
/// its threads and buffers: the queries `(B, N, S, H)`, batch after batch `q_batch_stride` apart, against the first
/// `T` rows of each head of the key and value caches `(B, N_kv, M, H)`, into an output of `(B, S, N, H)`.
#[derive(Clone, Copy, Debug)]
pub struct FlashAttentionGqa<'a> {
    /// The batches, `B`.
    pub batch_size: usize,
    /// The query heads, `N`.
    pub num_heads: usize,
    /// The key-value heads, `N_kv`, which divide `N`.
    pub kv_num_heads: usize,
    /// The new queries of each head, `S`; one is a decode.
    pub sequence_length: usize,
    /// The keys each query may read, past and new, `T`.
    pub total_seqlen: usize,
    /// The size of a query, key and value, `H`.
    pub head_size: usize,
    /// The keys before the new ones, where the causal mask of the first query starts.
    pub past_seqlen: usize,
    /// The keys a query reads back from its own, or every key when `None`.
    pub local_window_size: Option<usize>,
    /// The rows of each head of the caches, `M`, at least `T`.
    pub seqlen_present_kv: usize,
    /// The queries of a block, `Br`, at least 1.
    pub q_block_size: usize,
    /// The keys of a block, and of a chunk of the flash decoding, `Bc`, at least 1.
    pub kv_block_size: usize,
    /// The factor of the scores `Q·Kᵀ`.
    pub scale: f32,
    /// The queries.
    pub query: &'a [f32],
    /// The distance between the queries of two batches: `N · S · H`, or `(N + 2 N_kv) · S · H` for a packed query.
    pub q_batch_stride: usize,
    /// The key cache.
    pub k_cache: &'a [f32],
    /// The value cache.
    pub v_cache: &'a [f32],
    /// The additive bias of the scores, if any.
    pub attention_bias: Option<GqaAttentionBias<'a>>,
    /// For a decode, the keys split into chunks of `Bc` whose partial results are reduced afterwards.
    pub flash_decoding: bool,
}

/// The original's buffer of one thread in a prefill: the scores of the block, and the state of its query rows.
struct Scratch {
    scores: Vec<f32>,
    rows: RowState,
}

/// `l` and `m` of each query row of the block and its output before the division by `l`; and one row of scores, which
/// the sum of exponentials writes over.
struct RowState {
    l: Vec<f32>,
    m: Vec<f32>,
    temp_output: Vec<f32>,
    row: Vec<f32>,
}

impl RowState {
    /// The online softmax of row `irow` of a block of scores `p` that starts at key `ir`: the running maximum and
    /// sum of the row updated, the output so far (rows of `h`) rescaled, `p` turned into its exponentials. A row the
    /// masks cover whole is zeroed and leaves the running state as it is.
    fn online_softmax(
        &mut self,
        kernel: FloatKernel,
        (ir, irow): (usize, usize),
        p: &mut [f32],
        h: usize,
    ) {
        let rowmax = reduce_max(kernel, p);
        if rowmax == MASKED {
            p.fill(0.0);
            return;
        }
        let m_old = self.m[irow];
        self.m[irow] = m_old.max(rowmax);
        let m_diff = m_old - self.m[irow];
        let row = &mut self.row[..p.len()];
        row.copy_from_slice(p);
        let rowsum = sum_exp(kernel, row, Some(p), -self.m[irow]);
        if ir == 0 {
            self.l[irow] = rowsum;
        } else {
            let exp_diff = m_diff.exp();
            self.l[irow] = exp_diff * self.l[irow] + rowsum;
            for x in &mut self.temp_output[irow * h..(irow + 1) * h] {
                *x *= exp_diff;
            }
        }
    }
}

/// The original's `MlasGQADecodeQK`: `scores[t] = scale · q·K[t]` for the `scores.len()` rows of `k_cache`, each dot
/// product over eight accumulators and then the tail.
fn decode_qk(q: &[f32], k_cache: &[f32], head_size: usize, scale: f32, scores: &mut [f32]) {
    for (t, score) in scores.iter_mut().enumerate() {
        let krow = &k_cache[t * head_size..(t + 1) * head_size];
        let mut acc = [0.0f32; DECODE_LANES];
        let mut h = 0;
        while h + DECODE_LANES <= head_size {
            for (j, a) in acc.iter_mut().enumerate() {
                *a += q[h + j] * krow[h + j];
            }
            h += DECODE_LANES;
        }
        let mut sum =
            ((acc[0] + acc[1]) + (acc[2] + acc[3])) + ((acc[4] + acc[5]) + (acc[6] + acc[7]));
        for (&a, &b) in q[h..head_size].iter().zip(&krow[h..]) {
            sum += a * b;
        }
        *score = sum * scale;
    }
}

/// The original's `MlasGQADecodeSV`: `out = Σ_t probs[t] · V[t]`, `out` overwritten.
fn decode_sv(probs: &[f32], v_cache: &[f32], out: &mut [f32]) {
    let head_size = out.len();
    out.fill(0.0);
    for (t, &p) in probs.iter().enumerate() {
        let vrow = &v_cache[t * head_size..(t + 1) * head_size];
        for (o, &v) in out.iter_mut().zip(vrow) {
            *o += p * v;
        }
    }
}

/// The values before the output in an entry of the flash decoding's partials, `m` and `l`.
const PARTIAL_HEADER: usize = 2;

/// The original's `MlasFlashDecodingGQAReduceThreaded` for one head: the partials `[m, l, output]` of its chunks,
/// `stride` apart, rescaled to the largest maximum and divided by their sum, into `out`.
fn reduce_partials(partials: &[f32], stride: usize, out: &mut [f32]) {
    let global_m = partials.chunks(stride).fold(MASKED, |m, p| m.max(p[0]));
    out.fill(0.0);
    if global_m == MASKED {
        return;
    }
    let mut global_l = 0.0f32;
    for partial in partials.chunks(stride) {
        let (chunk_m, chunk_l) = (partial[0], partial[1]);
        if chunk_l <= 0.0 {
            continue;
        }
        let rescale = (chunk_m - global_m).exp();
        global_l += rescale * chunk_l;
        for (o, &x) in out.iter_mut().zip(&partial[PARTIAL_HEADER..]) {
            *o += rescale * x;
        }
    }
    let inv_l = if global_l > 0.0 { 1.0 / global_l } else { 0.0 };
    for o in out.iter_mut() {
        *o *= inv_l;
    }
}

/// `total` tasks over `out`, each writing `width` elements in turn, shared among `threads` threads with
/// `MlasPartitionWork`: one share per thread, run with `MlasExecuteThreaded`.
fn split_rows(
    parallel: &dyn Parallel,
    out: &mut [f32],
    (total, width): (usize, usize),
    threads: usize,
    f: &(dyn Fn(usize, &mut [f32]) + Sync),
) -> Result<(), FuncError> {
    same_length(total * width, out.len())?;
    let mut rest = out;
    let mut work = Vec::with_capacity(threads);
    for thread in 0..threads {
        let tasks = partition_work(thread, threads, total);
        let (mine, tail) = std::mem::take(&mut rest).split_at_mut(tasks.len() * width);
        rest = tail;
        work.push(move || -> Result<(), FuncError> {
            mine.chunks_mut(width.max(1)).zip(tasks.clone()).for_each(|(row, task)| f(task, row));
            Ok(())
        });
    }
    try_simple_parallel(parallel, work)
}

/// The elements a buffer needs, or an error when it holds fewer.
fn at_least(expected: usize, found: usize) -> Result<(), FuncError> {
    if found < expected { Err(FuncError::Length { expected, found }) } else { Ok(()) }
}

impl FlashAttentionGqa<'_> {
    fn check(&self) -> Result<(), FuncError> {
        if self.q_block_size == 0 || self.kv_block_size == 0 {
            return Err(FuncError::BlockSize);
        }
        if self.kv_num_heads == 0 || !self.num_heads.is_multiple_of(self.kv_num_heads) {
            return Err(FuncError::Heads {
                num_heads: self.num_heads,
                kv_num_heads: self.kv_num_heads,
            });
        }
        at_least(self.total_seqlen, self.seqlen_present_kv)?;
        let (b, h) = (self.batch_size, self.head_size);
        if b > 0 {
            let q_len = (b - 1) * self.q_batch_stride + self.num_heads * self.sequence_length * h;
            at_least(q_len, self.query.len())?;
        }
        let cache = b * self.kv_num_heads * self.seqlen_present_kv * h;
        at_least(cache, self.k_cache.len())?;
        at_least(cache, self.v_cache.len())?;
        if let Some(bias) = &self.attention_bias {
            at_least(self.total_seqlen, bias.seqlen_stride)?;
            let batches = if bias.broadcast_batch { 1 } else { b };
            let heads = if bias.broadcast_head { 1 } else { self.num_heads };
            at_least(batches * heads * self.sequence_length * bias.seqlen_stride, bias.data.len())?;
        }
        Ok(())
    }

    /// The elements of the output of one batch, `S · N · H`.
    fn batch_len(&self) -> usize {
        self.sequence_length * self.num_heads * self.head_size
    }

    /// The attention of every batch into `output` of `(B, S, N, H)`, on the caller's thread.
    ///
    /// # Errors
    ///
    /// [`FuncError::BlockSize`] for a block of no rows, [`FuncError::Heads`] for query heads the key-value heads do
    /// not divide, [`FuncError::Length`] for buffers that do not hold the shape or a cache shorter than `T`.
    pub fn run(&self, kernel: FloatKernel, output: &mut [f32]) -> Result<(), FuncError> {
        self.run_threaded(&CallingThread, kernel, output)
    }

    /// The attention of every batch into `output` of `(B, S, N, H)` with the tasks split over the threads of
    /// `parallel` as the original's `MlasFlashAttentionGQA` (`flashattn_gqa.cpp:774-817`): one share per thread of the
    /// pool, thread `t` taking `MlasPartitionWork(t, threads, tasks)`, for the prefill's (batch, head, query block),
    /// the decode's (batch, head), and the flash decoding's (batch, head, chunk) and then (batch, head) for the
    /// reduction; each share writes its rows in place. A pool of one thread runs every task on the calling thread.
    ///
    /// # Errors
    ///
    /// Those of [`FlashAttentionGqa::run`].
    pub fn run_threaded(
        &self,
        parallel: &dyn Parallel,
        kernel: FloatKernel,
        output: &mut [f32],
    ) -> Result<(), FuncError> {
        self.check()?;
        let batch_len = self.batch_len();
        same_length(self.batch_size * batch_len, output.len())?;
        if batch_len == 0 {
            return Ok(());
        }
        let threads = maximum_thread_count(parallel);
        if self.sequence_length != 1 {
            return self.prefill_threaded(parallel, kernel, output, threads);
        }
        let (n, h) = (self.num_heads, self.head_size);
        let bn = self.batch_size * n;
        if !self.flash_decoding {
            return split_rows(parallel, output, (bn, h), threads, &|bh, out| {
                self.decode(kernel, bh / n, bh % n, out);
            });
        }
        let chunks = self.total_seqlen.div_ceil(self.kv_block_size);
        let stride = PARTIAL_HEADER + h;
        let mut partials = vec![0.0f32; bn * chunks * stride];
        split_rows(parallel, &mut partials, (bn * chunks, stride), threads, &|task, partial| {
            let bh = task / chunks;
            self.decode_chunk(
                kernel,
                (bh / n, bh % n),
                task % chunks * self.kv_block_size,
                partial,
            );
        })?;
        let partials = &partials;
        split_rows(parallel, output, (bn, h), threads, &|bh, out| {
            reduce_partials(
                &partials[bh * chunks * stride..(bh + 1) * chunks * stride],
                stride,
                out,
            );
        })
    }

    /// The prefill's tasks split as `MlasFlashAttentionGQAThreaded` splits them.
    fn prefill_threaded(
        &self,
        parallel: &dyn Parallel,
        kernel: FloatKernel,
        output: &mut [f32],
        threads: usize,
    ) -> Result<(), FuncError> {
        let n = self.num_heads;
        let shape = Shape {
            bn: self.batch_size * n,
            s: self.sequence_length,
            n,
            h: self.head_size,
            q_block: self.q_block_size,
        };
        let q_chunks = shape.q_chunks();
        let work: Vec<_> = shares(output, shape, threads)?
            .into_iter()
            .map(|mut share| {
                move || -> Result<(), FuncError> {
                    let mut scratch = self.scratch();
                    for task in share.tasks.clone() {
                        let (bh, q_idx) = (task / q_chunks, task % q_chunks * self.q_block_size);
                        self.prefill_task(kernel, (bh / n, bh % n, q_idx), &mut scratch)?;
                        if let Some((view, first)) = share.rows(bh, q_idx) {
                            self.write_rows(q_idx, &scratch.rows, view, first);
                        }
                    }
                    Ok(())
                }
            })
            .collect();
        try_simple_parallel(parallel, work)
    }

    /// The scratch of one thread of the prefill.
    fn scratch(&self) -> Scratch {
        let (br, bc, h) = (self.q_block_size, self.kv_block_size, self.head_size);
        Scratch {
            scores: vec![0.0; br * bc],
            rows: RowState {
                l: vec![0.0; br],
                m: vec![MASKED; br],
                temp_output: vec![0.0; br * h],
                row: vec![0.0; bc],
            },
        }
    }

    /// The attention of batch `batch` into `output` of `(S, N, H)`, that batch's part of the whole output.
    ///
    /// # Errors
    ///
    /// Those of [`FlashAttentionGqa::run`], and [`FuncError::Batch`] for a batch past the last one.
    pub fn run_batch(
        &self,
        kernel: FloatKernel,
        batch: usize,
        output: &mut [f32],
    ) -> Result<(), FuncError> {
        self.check()?;
        if batch >= self.batch_size {
            return Err(FuncError::Batch(batch));
        }
        same_length(self.batch_len(), output.len())?;
        self.batch(kernel, batch, output)
    }

    /// The tasks of one batch, as the original's `MlasFlashAttentionGQA` picks its kernel.
    fn batch(
        &self,
        kernel: FloatKernel,
        batch: usize,
        output: &mut [f32],
    ) -> Result<(), FuncError> {
        if self.sequence_length != 1 {
            return self.prefill(kernel, batch, output);
        }
        for head in 0..self.num_heads {
            let out = &mut output[head * self.head_size..(head + 1) * self.head_size];
            if self.flash_decoding {
                self.split_decode(kernel, batch, head, out);
            } else {
                self.decode(kernel, batch, head, out);
            }
        }
        Ok(())
    }

    /// The offset of the cache rows of the key-value head that query head `head` of batch `batch` reads.
    fn kv_offset(&self, batch: usize, head: usize) -> usize {
        let factor = self.num_heads / self.kv_num_heads;
        (batch * self.kv_num_heads + head / factor) * self.seqlen_present_kv * self.head_size
    }

    /// The bias of query row `row` of head `head` of batch `batch`, from its first key.
    fn bias_row(&self, batch: usize, head: usize, row: usize) -> Option<&[f32]> {
        self.attention_bias.as_ref().map(|bias| {
            let stride = bias.seqlen_stride;
            let matrix = self.sequence_length * stride;
            let head_extent = if bias.broadcast_head { 1 } else { self.num_heads };
            let mut offset = row * stride;
            if !bias.broadcast_batch {
                offset += batch * head_extent * matrix;
            }
            if !bias.broadcast_head {
                offset += head * matrix;
            }
            &bias.data[offset..offset + stride]
        })
    }

    /// The first key the local window leaves to a query whose causal limit is `causal_limit`.
    fn window_start(&self, causal_limit: usize) -> usize {
        match self.local_window_size {
            Some(w) if causal_limit > w => causal_limit - w,
            _ => 0,
        }
    }

    /// The original's `MlasFlashAttentionGQAThreaded` for the tasks of one batch: each head and each block of queries.
    fn prefill(
        &self,
        kernel: FloatKernel,
        batch: usize,
        output: &mut [f32],
    ) -> Result<(), FuncError> {
        let (br, h, n, s) =
            (self.q_block_size, self.head_size, self.num_heads, self.sequence_length);
        let mut scratch = self.scratch();
        let q_chunk_count = s.div_ceil(br);
        for head in 0..n {
            let len = output.len();
            let mut view = StridedMut::new(&mut output[head * h..], s, h, n * h)
                .map_err(|_| FuncError::Length { expected: len, found: len })?;
            for chunk in 0..q_chunk_count {
                let q_idx = chunk * br;
                self.prefill_task(kernel, (batch, head, q_idx), &mut scratch)?;
                self.write_rows(q_idx, &scratch.rows, &mut view, q_idx);
            }
        }
        Ok(())
    }

    /// One task of the prefill: the queries `q_idx..` of a head against every block of keys before their causal
    /// limit, the output of the block left in `temp_output` with its sums in `l`.
    fn prefill_task(
        &self,
        kernel: FloatKernel,
        (batch, head, q_idx): (usize, usize, usize),
        scratch: &mut Scratch,
    ) -> Result<(), FuncError> {
        let (bc, h, s) = (self.kv_block_size, self.head_size, self.sequence_length);
        let Scratch { scores: all_scores, rows } = scratch;
        rows.m.fill(MASKED);
        rows.l.fill(0.0);
        rows.temp_output.fill(0.0);
        let rows_q = self.q_block_size.min(s - q_idx);
        let kv = self.kv_offset(batch, head);
        let q_start = batch * self.q_batch_stride + (head * s + q_idx) * h;
        let q = &self.query[q_start..q_start + rows_q * h];
        // A block of keys at or past the causal limit of the block's last query is masked for every row: skipped.
        let kv_causal_limit = self.past_seqlen + q_idx + rows_q;
        for ir in (0..self.total_seqlen).step_by(bc) {
            if ir >= kv_causal_limit {
                break;
            }
            let rows_kv = bc.min(self.total_seqlen - ir);
            let k_block = &self.k_cache[kv + ir * h..kv + (ir + rows_kv) * h];
            let scores = &mut all_scores[..rows_q * rows_kv];
            Gemm {
                trans_a: Transpose::No,
                trans_b: Transpose::Yes,
                m: rows_q,
                n: rows_kv,
                k: h,
                alpha: self.scale,
                a: q,
                lda: h,
                b: k_block,
                ldb: h,
                beta: 0.0,
            }
            .run(kernel, scores, rows_kv)
            .map_err(FuncError::Product)?;
            for (irow, p) in scores.chunks_mut(rows_kv).enumerate() {
                if let Some(bias) = self.bias_row(batch, head, q_idx + irow) {
                    p.iter_mut().zip(&bias[ir..ir + rows_kv]).for_each(|(x, y)| *x += y);
                }
                let causal_limit = self.past_seqlen + q_idx + irow + 1;
                let window_start = self.window_start(causal_limit);
                for (jcol, x) in p.iter_mut().enumerate() {
                    let kv_pos = ir + jcol;
                    if kv_pos >= causal_limit || kv_pos < window_start {
                        *x = MASKED;
                    }
                }
                rows.online_softmax(kernel, (ir, irow), p, h);
            }
            let v_block = &self.v_cache[kv + ir * h..kv + (ir + rows_kv) * h];
            Gemm {
                trans_a: Transpose::No,
                trans_b: Transpose::No,
                m: rows_q,
                n: h,
                k: rows_kv,
                alpha: 1.0,
                a: &all_scores[..rows_q * rows_kv],
                lda: rows_kv,
                b: v_block,
                ldb: h,
                beta: if ir == 0 { 0.0 } else { 1.0 },
            }
            .run(kernel, &mut rows.temp_output[..rows_q * h], h)
            .map_err(FuncError::Product)?;
        }
        Ok(())
    }

    /// The rows of the task of queries `q_idx..`, each divided by its sum (zero for a row with no key), into the rows
    /// of its head from `first` on.
    fn write_rows(
        &self,
        q_idx: usize,
        scratch: &RowState,
        view: &mut StridedMut<'_, f32>,
        first: usize,
    ) {
        let h = self.head_size;
        let rows = self.q_block_size.min(self.sequence_length - q_idx);
        for irow in 0..rows {
            let l = scratch.l[irow];
            let inv_l = if l > 0.0 { 1.0 / l } else { 0.0 };
            let src = &scratch.temp_output[irow * h..(irow + 1) * h];
            for (o, &t) in view.row_mut(first + irow).iter_mut().zip(src) {
                *o = t * inv_l;
            }
        }
    }

    /// The original's `MlasGQADecodeGQAThreaded` for one head: the single query against the whole cache with two
    /// products of a row and a matrix and a softmax in two passes. The new token is the last position, so only the
    /// local window masks keys.
    fn decode(&self, kernel: FloatKernel, batch: usize, head: usize, out: &mut [f32]) {
        let (t, h) = (self.total_seqlen, self.head_size);
        let kv = self.kv_offset(batch, head);
        let q_start = batch * self.q_batch_stride + head * h;
        let mut scores = vec![0.0f32; t];
        decode_qk(
            &self.query[q_start..q_start + h],
            &self.k_cache[kv..],
            h,
            self.scale,
            &mut scores,
        );
        if let Some(bias) = self.bias_row(batch, head, 0) {
            scores.iter_mut().zip(bias).for_each(|(x, y)| *x += y);
        }
        let window_start = self.window_start(t);
        scores[..window_start].fill(MASKED);
        let rowmax = reduce_max(kernel, &scores);
        if rowmax == MASKED {
            out.fill(0.0);
            return;
        }
        let row = scores.clone();
        let rowsum = sum_exp(kernel, &row, Some(&mut scores), -rowmax);
        let mut temp_output = vec![0.0f32; h];
        decode_sv(&scores, &self.v_cache[kv..kv + t * h], &mut temp_output);
        let inv_l = if rowsum > 0.0 { 1.0 / rowsum } else { 0.0 };
        for (o, &x) in out.iter_mut().zip(&temp_output) {
            *o = x * inv_l;
        }
    }

    /// The original's flash decoding for one head: `MlasFlashDecodingGQAThreaded` computes, for each chunk of `Bc`
    /// keys, its maximum, its sum and its output before division (`[m, l, output]`), and
    /// `MlasFlashDecodingGQAReduceThreaded` rescales the chunks to the largest maximum and divides by their sum.
    fn split_decode(&self, kernel: FloatKernel, batch: usize, head: usize, out: &mut [f32]) {
        let (t, bc) = (self.total_seqlen, self.kv_block_size);
        let stride = PARTIAL_HEADER + self.head_size;
        let mut partials = vec![0.0f32; t.div_ceil(bc) * stride];
        for (chunk, partial) in partials.chunks_mut(stride).enumerate() {
            self.decode_chunk(kernel, (batch, head), chunk * bc, partial);
        }
        reduce_partials(&partials, stride, out);
    }

    /// One task of `MlasFlashDecodingGQAThreaded`: the chunk of keys from `ir`, its `[m, l, output]` into `partial`;
    /// a chunk the masks cover whole is `[lowest, 0, zeros]`.
    fn decode_chunk(
        &self,
        kernel: FloatKernel,
        (batch, head): (usize, usize),
        ir: usize,
        partial: &mut [f32],
    ) {
        let (m, l, output) = self.chunk_partial(kernel, (batch, head), ir);
        partial[0] = m;
        partial[1] = l;
        partial[PARTIAL_HEADER..].copy_from_slice(&output);
    }

    /// The `(m, l, output)` of the chunk of keys from `ir`.
    fn chunk_partial(
        &self,
        kernel: FloatKernel,
        (batch, head): (usize, usize),
        ir: usize,
    ) -> (f32, f32, Vec<f32>) {
        let h = self.head_size;
        let rows_kv = self.kv_block_size.min(self.total_seqlen - ir);
        let kv = self.kv_offset(batch, head);
        let q_start = batch * self.q_batch_stride + head * h;
        let mut scores = vec![0.0f32; rows_kv];
        let k_block = &self.k_cache[kv + ir * h..];
        decode_qk(&self.query[q_start..q_start + h], k_block, h, self.scale, &mut scores);
        if let Some(bias) = self.bias_row(batch, head, 0) {
            scores.iter_mut().zip(&bias[ir..ir + rows_kv]).for_each(|(x, y)| *x += y);
        }
        let causal_limit = self.past_seqlen + 1;
        let window_start = self.window_start(causal_limit);
        for (jcol, x) in scores.iter_mut().enumerate() {
            let kv_pos = ir + jcol;
            if kv_pos >= causal_limit || kv_pos < window_start {
                *x = MASKED;
            }
        }
        let rowmax = reduce_max(kernel, &scores);
        let mut output = vec![0.0f32; h];
        if rowmax == MASKED {
            return (MASKED, 0.0, output);
        }
        let row = scores.clone();
        let rowsum = sum_exp(kernel, &row, Some(&mut scores), -rowmax);
        decode_sv(&scores, &self.v_cache[kv + ir * h..kv + (ir + rows_kv) * h], &mut output);
        (rowmax, rowsum, output)
    }
}
