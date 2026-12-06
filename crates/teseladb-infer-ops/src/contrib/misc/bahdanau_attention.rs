// Origin: d45d386a5ebe4c9096ec2013a630cb1c4bc93cb83aeedc0c8e37f5cf88d454e1
// Origin: ca453c8d729e658581e6fdde282ef9b12a502cf3922d9a913b3cc7347a4ba93b
// Origin: 886c14235c316bbec050f81dd6591d98e033997d1feae0ac4eac3f94af12c028
//! The Bahdanau attention of AttnLSTM (026 T268, FR-117), from the original's `BahdanauAttention`
//! (`bahdanau_attention.cc`, `bahdanau_attention.h`) and its interface `IAttentionMechanism`
//! (`attention_mechanism.h`) of `contrib_ops/cpu/attnlstm`: the memory through its dense layer gives the keys once;
//! at each step the query through its own layer is added to the keys of each memory step, and
//! `sum(v · tanh(keys + query))` over the attention depth, a softmax over the memory's real steps, weighs the memory
//! into the context. The original has no normalized form (it refuses `normalize`), and neither has this one.

use teseladb_infer::exec::KernelError;
use teseladb_infer_math::gemm::{Gemm, Transpose};
use teseladb_infer_math::platform::FloatKernel;

use crate::nn::conv::conv_attributes::invalid;

/// A product of matrices, the original's `math::GemmEx` (or `ComputeGemm` when `trans_b` holds):
/// `C = alpha · A · op(B) + beta · C`.
pub(super) struct Product {
    pub(super) trans_b: bool,
    pub(super) m: usize,
    pub(super) n: usize,
    pub(super) k: usize,
    pub(super) alpha: f32,
    pub(super) lda: usize,
    pub(super) ldb: usize,
    pub(super) beta: f32,
    pub(super) ldc: usize,
}

impl Product {
    /// Runs the product on `a`, `b` and `c`.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] when a slice is shorter than its matrix.
    pub(super) fn run(
        &self,
        kernel: FloatKernel,
        a: &[f32],
        b: &[f32],
        c: &mut [f32],
    ) -> Result<(), KernelError> {
        Gemm {
            trans_a: Transpose::No,
            trans_b: if self.trans_b { Transpose::Yes } else { Transpose::No },
            m: self.m,
            n: self.n,
            k: self.k,
            alpha: self.alpha,
            a,
            lda: self.lda,
            b,
            ldb: self.ldb,
            beta: self.beta,
        }
        .run(kernel, c, self.ldc)
        .map_err(|e| invalid(e.to_string()))
    }
}

/// The original's `BahdanauAttention<float>`.
pub(super) struct BahdanauAttention<'a> {
    batch_size: usize,
    max_memory_steps: usize,
    memory_depth: usize,
    query_depth: usize,
    attn_depth: usize,
    /// The memory, `[batch_size, max_memory_steps, memory_depth]`.
    values: Vec<f32>,
    /// The memory through its layer, `[batch_size, max_memory_steps, attn_depth]`.
    keys: Vec<f32>,
    processed_query: Vec<f32>,
    mem_seq_lengths: Vec<usize>,
    attention_v: &'a [f32],
    query_layer_weights: &'a [f32],
    memory_layer_weights: &'a [f32],
    kernel: FloatKernel,
}

/// The sizes of a [`BahdanauAttention`]: batch, memory steps, memory depth, query depth and attention depth.
pub(super) type AttentionSizes = (usize, usize, usize, usize, usize);

impl<'a> BahdanauAttention<'a> {
    /// The original's constructor and `SetWeights`: `v` of `[attn_depth]`, the query layer of
    /// `[query_depth, attn_depth]` and the memory layer of `[memory_depth, attn_depth]`.
    pub(super) fn new(
        (batch_size, max_memory_steps, memory_depth, query_depth, attn_depth): AttentionSizes,
        (attention_v, query_layer_weights, memory_layer_weights): (&'a [f32], &'a [f32], &'a [f32]),
        kernel: FloatKernel,
    ) -> BahdanauAttention<'a> {
        BahdanauAttention {
            batch_size,
            max_memory_steps,
            memory_depth,
            query_depth,
            attn_depth,
            values: vec![0.0; batch_size * max_memory_steps * memory_depth],
            keys: vec![0.0; batch_size * max_memory_steps * attn_depth],
            processed_query: vec![0.0; batch_size * attn_depth],
            mem_seq_lengths: vec![0; batch_size],
            attention_v,
            query_layer_weights,
            memory_layer_weights,
            kernel,
        }
    }

    /// The original's `GetMaxMemorySteps`.
    pub(super) fn max_memory_steps(&self) -> usize {
        self.max_memory_steps
    }

    /// The original's `PrepareMemory`: the memory kept as the values, its real lengths (all of it without them) and
    /// the keys.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] for a length outside `(0, max_memory_steps]`.
    pub(super) fn prepare_memory(
        &mut self,
        memory: &[f32],
        memory_sequence_lengths: Option<&[i32]>,
    ) -> Result<(), KernelError> {
        self.values.copy_from_slice(memory);
        for b in 0..self.batch_size {
            let mem_steps = memory_sequence_lengths
                .map_or(self.max_memory_steps as i64, |lengths| i64::from(lengths[b]));
            if mem_steps <= 0 || mem_steps > self.max_memory_steps as i64 {
                return Err(invalid(format!(
                    "Real memory steps {mem_steps} is not in (0, {}]",
                    self.max_memory_steps
                )));
            }
            self.mem_seq_lengths[b] = mem_steps as usize;
        }
        Product {
            trans_b: false,
            m: self.batch_size * self.max_memory_steps,
            n: self.attn_depth,
            k: self.memory_depth,
            alpha: 1.0,
            lda: self.memory_depth,
            ldb: self.attn_depth,
            beta: 0.0,
            ldc: self.attn_depth,
        }
        .run(self.kernel, memory, self.memory_layer_weights, &mut self.keys)
    }

    /// The original's `Compute`: `queries` of `[batch_size, query_depth]` give the context `output` of
    /// `[batch_size, memory_depth]` and the alignments `aligns` of `[batch_size, max_memory_steps]`.
    ///
    /// # Errors
    ///
    /// Those of the products.
    pub(super) fn compute(
        &mut self,
        queries: &[f32],
        output: &mut [f32],
        aligns: &mut [f32],
    ) -> Result<(), KernelError> {
        // process query in dense query layer without bias
        Product {
            trans_b: false,
            m: self.batch_size,
            n: self.attn_depth,
            k: self.query_depth,
            alpha: 1.0,
            lda: self.query_depth,
            ldb: self.attn_depth,
            beta: 0.0,
            ldc: self.attn_depth,
        }
        .run(self.kernel, queries, self.query_layer_weights, &mut self.processed_query)?;
        aligns.fill(0.0);
        let (steps, depth, attn) = (self.max_memory_steps, self.memory_depth, self.attn_depth);
        for b in 0..self.batch_size {
            let alignments = &mut aligns[b * steps..(b + 1) * steps];
            let keys = &self.keys[b * steps * attn..(b + 1) * steps * attn];
            let query = &self.processed_query[b * attn..(b + 1) * attn];
            let mem_steps = self.mem_seq_lengths[b];
            // reduce_sum(v * tanh(keys[step] + query)) on last dimension
            for (dest, keys_on_step) in
                alignments.iter_mut().zip(keys.chunks_exact(attn)).take(mem_steps)
            {
                *dest = 0.0;
                for ((&v, &key), &q) in self.attention_v.iter().zip(keys_on_step).zip(query) {
                    *dest += v * (key + q).tanh();
                }
            }
            softmax_in_place(&mut alignments[..mem_steps]);
            // Calculate the context
            Product {
                trans_b: false,
                m: 1,
                n: depth,
                k: steps,
                alpha: 1.0,
                lda: steps,
                ldb: depth,
                beta: 0.0,
                ldc: depth,
            }
            .run(
                self.kernel,
                alignments,
                &self.values[b * steps * depth..(b + 1) * steps * depth],
                &mut output[b * depth..(b + 1) * depth],
            )?;
        }
        Ok(())
    }
}

/// The original's `SoftmaxInplace`: each value's exponential over their sum, added in double; all equal when the sum
/// is zero.
fn softmax_in_place(x: &mut [f32]) {
    let mut sum = 0.0f64;
    for v in x.iter_mut() {
        let e = v.exp();
        sum += f64::from(e);
        *v = e;
    }
    let len = x.len();
    for v in x.iter_mut() {
        *v = if sum == 0.0 { (1.0 / len as f64) as f32 } else { (f64::from(*v) / sum) as f32 };
    }
}
