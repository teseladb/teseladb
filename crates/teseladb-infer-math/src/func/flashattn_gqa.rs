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
//! each task writing rows of the output no other task writes; here [`FlashAttentionGqa::run_batch`] runs the tasks of
//! one batch, so a caller can hand the batches to its threads, and [`FlashAttentionGqa::run`] runs them all on the
//! caller's thread. The split does not change a result: each task computes its rows alone.

use super::{FuncError, reduce_max, same_length, sum_exp};
use crate::gemm::{Gemm, Transpose};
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
        self.check()?;
        let batch_len = self.batch_len();
        same_length(self.batch_size * batch_len, output.len())?;
        if batch_len == 0 {
            return Ok(());
        }
        for (batch, out) in output.chunks_mut(batch_len).enumerate() {
            self.batch(kernel, batch, out)?;
        }
        Ok(())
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
        let (br, bc, h) = (self.q_block_size, self.kv_block_size, self.head_size);
        let mut scratch = Scratch {
            scores: vec![0.0; br * bc],
            rows: RowState {
                l: vec![0.0; br],
                m: vec![MASKED; br],
                temp_output: vec![0.0; br * h],
                row: vec![0.0; bc],
            },
        };
        let q_chunk_count = self.sequence_length.div_ceil(br);
        for head in 0..self.num_heads {
            for chunk in 0..q_chunk_count {
                let q_idx = chunk * br;
                self.prefill_task(kernel, (batch, head, q_idx), &mut scratch)?;
                self.write_rows(head, q_idx, &scratch.rows, output);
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

    /// The rows of a task, each divided by its sum (zero for a row with no key), into the output of the batch at
    /// `(q_idx.., head)`.
    fn write_rows(&self, head: usize, q_idx: usize, scratch: &RowState, output: &mut [f32]) {
        let (n, h) = (self.num_heads, self.head_size);
        let rows = self.q_block_size.min(self.sequence_length - q_idx);
        for irow in 0..rows {
            let l = scratch.l[irow];
            let inv_l = if l > 0.0 { 1.0 / l } else { 0.0 };
            let dest = ((q_idx + irow) * n + head) * h;
            let src = &scratch.temp_output[irow * h..(irow + 1) * h];
            for (o, &t) in output[dest..dest + h].iter_mut().zip(src) {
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
        let partials: Vec<(f32, f32, Vec<f32>)> = (0..t.div_ceil(bc))
            .map(|chunk| self.decode_chunk(kernel, (batch, head), chunk * bc))
            .collect();
        let global_m = partials.iter().fold(MASKED, |m, &(chunk_m, _, _)| m.max(chunk_m));
        out.fill(0.0);
        if global_m == MASKED {
            return;
        }
        let mut global_l = 0.0f32;
        for (chunk_m, chunk_l, chunk_output) in &partials {
            if *chunk_l <= 0.0 {
                continue;
            }
            let rescale = (chunk_m - global_m).exp();
            global_l += rescale * chunk_l;
            for (o, &x) in out.iter_mut().zip(chunk_output) {
                *o += rescale * x;
            }
        }
        let inv_l = if global_l > 0.0 { 1.0 / global_l } else { 0.0 };
        for o in out.iter_mut() {
            *o *= inv_l;
        }
    }

    /// One task of `MlasFlashDecodingGQAThreaded`: the chunk of keys from `ir`, its `(m, l, output)`; a chunk the
    /// masks cover whole is `(lowest, 0, zeros)`.
    fn decode_chunk(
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
