// Origin: 8edf278685828e030e5594de01e48fc2777ff7929e2cb0d2959c677b05dfef36
//! The attention by blocks of the original's `MlasFlashAttention` (`flashattn.cpp`), the FlashAttention of its
//! paper: for each head and each block of `Br` queries, the keys and values go by blocks of `Bc`, and a running maximum
//! `m` and sum `l` of each query row rescale what the earlier blocks left in the output, so the scores of a row are
//! never held whole. The products are those of [`crate::gemm`], the row maximum and the sum of exponentials the
//! kernels of the softmax. [`FlashAttention::run_threaded`] splits the tasks (batch, head, query block) among the
//! threads of a pool as the original does; [`FlashAttention::run`] runs them all on the caller's thread and
//! [`FlashAttention::run_batch`] those of one batch.

use super::flash_split::{Shape, shares};
use super::{FuncError, reduce_max, same_length, sum_exp};
use crate::gemm::{Gemm, Transpose};
use crate::inplace::StridedMut;
use crate::parallel::{CallingThread, Parallel, maximum_thread_count, try_simple_parallel};
use crate::platform::FloatKernel;

/// The arguments of the attention by blocks, the original's `MlasFlashAttentionThreadedArgs` without its threads and
/// buffer: `query` of `(B, N, S, H)`, `key` of `(B, N, L, H)` and `value` of `(B, N, L, H_v)`, into an output of
/// `(B, S, N, H_v)`.
#[derive(Clone, Copy, Debug)]
pub struct FlashAttention<'a> {
    /// The batches, `B`.
    pub batch_size: usize,
    /// The heads, `N`.
    pub num_heads: usize,
    /// The queries of each head, `S`.
    pub q_sequence_length: usize,
    /// The keys and values of each head, `L`.
    pub kv_sequence_length: usize,
    /// The size of a query and of a key, `H`.
    pub qk_head_size: usize,
    /// The size of a value, `H_v`.
    pub v_head_size: usize,
    /// The queries of a block, `Br`, at least 1.
    pub q_block_size: usize,
    /// The keys and values of a block, `Bc`, at least 1.
    pub kv_block_size: usize,
    /// The factor of the scores `Q·Kᵀ`.
    pub scale: f32,
    /// The queries.
    pub query: &'a [f32],
    /// The keys.
    pub key: &'a [f32],
    /// The values.
    pub value: &'a [f32],
}

/// The original's buffer of one thread: `l` and `m` of each query row of the block, the scores of the block and the
/// output of the block before its division by `l`; and one row of scores, which the sum of exponentials writes over.
struct Scratch {
    l: Vec<f32>,
    m: Vec<f32>,
    intermediate: Vec<f32>,
    temp_output: Vec<f32>,
    row: Vec<f32>,
}

impl FlashAttention<'_> {
    fn check(&self) -> Result<(), FuncError> {
        if self.q_block_size == 0 || self.kv_block_size == 0 {
            return Err(FuncError::BlockSize);
        }
        let heads = self.batch_size * self.num_heads;
        same_length(heads * self.q_sequence_length * self.qk_head_size, self.query.len())?;
        same_length(heads * self.kv_sequence_length * self.qk_head_size, self.key.len())?;
        same_length(heads * self.kv_sequence_length * self.v_head_size, self.value.len())
    }

    /// The elements of the output of one batch, `S · N · H_v`.
    fn batch_len(&self) -> usize {
        self.q_sequence_length * self.num_heads * self.v_head_size
    }

    /// The attention of every batch into `output` of `(B, S, N, H_v)`, on the caller's thread.
    ///
    /// # Errors
    ///
    /// [`FuncError::BlockSize`] for a block of no rows, [`FuncError::Length`] for buffers that do not hold the shape.
    pub fn run(&self, kernel: FloatKernel, output: &mut [f32]) -> Result<(), FuncError> {
        self.run_threaded(&CallingThread, kernel, output)
    }

    /// The attention of every batch into `output` of `(B, S, N, H_v)`, the tasks (batch, head, query block) split
    /// over the threads of `parallel` as the original's `MlasFlashAttention`: one share per thread of the pool, thread
    /// `t` taking `MlasPartitionWork(t, threads, tasks)` with a scratch of its own and writing its rows in place; a pool
    /// of one thread runs every task on the calling thread.
    ///
    /// # Errors
    ///
    /// Those of [`FlashAttention::run`].
    pub fn run_threaded(
        &self,
        parallel: &dyn Parallel,
        kernel: FloatKernel,
        output: &mut [f32],
    ) -> Result<(), FuncError> {
        self.check()?;
        same_length(self.batch_size * self.batch_len(), output.len())?;
        if self.batch_len() == 0 {
            return Ok(());
        }
        let shape = Shape {
            bn: self.batch_size * self.num_heads,
            s: self.q_sequence_length,
            n: self.num_heads,
            h: self.v_head_size,
            q_block: self.q_block_size,
        };
        let q_chunks = shape.q_chunks();
        let work: Vec<_> = shares(output, shape, maximum_thread_count(parallel))?
            .into_iter()
            .map(|mut share| {
                move || -> Result<(), FuncError> {
                    let mut scratch = self.scratch();
                    for task in share.tasks.clone() {
                        let (bh, q_idx) = (task / q_chunks, task % q_chunks * self.q_block_size);
                        self.task(kernel, bh, q_idx, &mut scratch)?;
                        if let Some((view, first)) = share.rows(bh, q_idx) {
                            self.write_rows(q_idx, &scratch.temp_output, &scratch.l, view, first);
                        }
                    }
                    Ok(())
                }
            })
            .collect();
        try_simple_parallel(parallel, work)
    }

    /// The attention of batch `batch` into `output` of `(S, N, H_v)`, that batch's part of the whole output.
    ///
    /// # Errors
    ///
    /// Those of [`FlashAttention::run`], and [`FuncError::Batch`] for a batch past the last one.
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
        let mut scratch = self.scratch();
        self.batch(kernel, batch, output, &mut scratch)
    }

    fn scratch(&self) -> Scratch {
        let (br, bc) = (self.q_block_size, self.kv_block_size);
        Scratch {
            l: vec![0.0; br],
            m: vec![f32::MIN; br],
            intermediate: vec![0.0; br * bc],
            temp_output: vec![0.0; br * self.v_head_size],
            row: vec![0.0; bc],
        }
    }

    /// The tasks of one batch in the original's order: each head, and each block of queries of the head.
    fn batch(
        &self,
        kernel: FloatKernel,
        batch: usize,
        output: &mut [f32],
        scratch: &mut Scratch,
    ) -> Result<(), FuncError> {
        let q_chunk_count = self.q_sequence_length.div_ceil(self.q_block_size);
        let (s, n, hv) = (self.q_sequence_length, self.num_heads, self.v_head_size);
        for head in 0..n {
            let len = output.len();
            let mut view = StridedMut::new(&mut output[head * hv..], s, hv, n * hv)
                .map_err(|_| FuncError::Length { expected: len, found: len })?;
            for chunk in 0..q_chunk_count {
                let q_idx = chunk * self.q_block_size;
                self.task(kernel, batch * n + head, q_idx, scratch)?;
                self.write_rows(q_idx, &scratch.temp_output, &scratch.l, &mut view, q_idx);
            }
        }
        Ok(())
    }

    /// One task of the original's `MlasFlashAttentionThreaded`: the queries `q_idx..` of head `h` (batch and head
    /// together) against every block of keys, the output of the block left in `temp_output` with its sums in `l`.
    fn task(
        &self,
        kernel: FloatKernel,
        h: usize,
        q_idx: usize,
        scratch: &mut Scratch,
    ) -> Result<(), FuncError> {
        let (hk, hv) = (self.qk_head_size, self.v_head_size);
        let (s, l) = (self.q_sequence_length, self.kv_sequence_length);
        scratch.m.fill(f32::MIN);
        let rows_q = self.q_block_size.min(s - q_idx);
        let input_q = &self.query[(h * s + q_idx) * hk..(h * s + q_idx + rows_q) * hk];
        for ir in (0..l).step_by(self.kv_block_size) {
            let rows_kv = self.kv_block_size.min(l - ir);
            let input_k = &self.key[(h * l + ir) * hk..(h * l + ir + rows_kv) * hk];
            let input_v = &self.value[(h * l + ir) * hv..(h * l + ir + rows_kv) * hv];
            let intermediate = &mut scratch.intermediate[..rows_q * rows_kv];
            Gemm {
                trans_a: Transpose::No,
                trans_b: Transpose::Yes,
                m: rows_q,
                n: rows_kv,
                k: hk,
                alpha: self.scale,
                a: input_q,
                lda: hk,
                b: input_k,
                ldb: hk,
                beta: 0.0,
            }
            .run(kernel, intermediate, rows_kv)
            .map_err(FuncError::Product)?;
            for (irow, p) in intermediate.chunks_mut(rows_kv).enumerate() {
                let rowmax = reduce_max(kernel, p);
                let old_m = scratch.m[irow];
                scratch.m[irow] = old_m.max(rowmax);
                let negmax = -scratch.m[irow];
                let m_diff = old_m - scratch.m[irow];
                let row = &mut scratch.row[..rows_kv];
                row.copy_from_slice(p);
                let rowsum = sum_exp(kernel, row, Some(p), negmax);
                if ir == 0 {
                    // The output of the first block is written, not scaled.
                    scratch.l[irow] = rowsum;
                } else {
                    let exp_diff = m_diff.exp();
                    scratch.l[irow] = exp_diff * scratch.l[irow] + rowsum;
                    for x in &mut scratch.temp_output[irow * hv..(irow + 1) * hv] {
                        *x *= exp_diff;
                    }
                }
            }
            Gemm {
                trans_a: Transpose::No,
                trans_b: Transpose::No,
                m: rows_q,
                n: hv,
                k: rows_kv,
                alpha: 1.0,
                a: intermediate,
                lda: rows_kv,
                b: input_v,
                ldb: hv,
                beta: if ir == 0 { 0.0 } else { 1.0 },
            }
            .run(kernel, &mut scratch.temp_output[..rows_q * hv], hv)
            .map_err(FuncError::Product)?;
        }
        Ok(())
    }

    /// The rows of the task of queries `q_idx..`, each divided by its sum, into the rows of its head from `first` on.
    fn write_rows(
        &self,
        q_idx: usize,
        temp_output: &[f32],
        l: &[f32],
        view: &mut StridedMut<'_, f32>,
        first: usize,
    ) {
        let hv = self.v_head_size;
        let rows = self.q_block_size.min(self.q_sequence_length - q_idx);
        for irow in 0..rows {
            for (o, &t) in view.row_mut(first + irow).iter_mut().zip(&temp_output[irow * hv..]) {
                *o = t / l[irow];
            }
        }
    }
}
