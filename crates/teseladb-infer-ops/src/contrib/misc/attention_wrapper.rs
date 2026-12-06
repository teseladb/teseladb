// Origin: 3f42018de3cf2ee06b20883659c0ba52b300bc943af14e3bb3bc5ca80137ba16
// Origin: 7c867a2f219ac85e0859a2c4275d800620bbe42c98eaf4515f28e7add08385bd
//! The attention wrapper of AttnLSTM (026 T268, FR-117), from the original's `AttentionWrapper`
//! (`attention_wrapper.cc`, `attention_wrapper.h` of `contrib_ops/cpu/attnlstm`): after each step the cell's output
//! asks the attention mechanism for the context; with an attention layer the state the next step reads is
//! `[output, context] · AW`, without one it is the context itself. Before the first step it is zero.

use teseladb_infer::exec::KernelError;
use teseladb_infer_math::platform::FloatKernel;

use super::bahdanau_attention::{BahdanauAttention, Product};

/// The original's `AttentionWrapper<float>`.
pub(super) struct AttentionWrapper<'a> {
    batch_size: usize,
    attn_context_depth: usize,
    attn_layer_depth: usize,
    inner_cell_hidden_size: usize,
    has_attn_layer: bool,
    mechanism: BahdanauAttention<'a>,
    alignments: Vec<f32>,
    attn_context: Vec<f32>,
    attn_states: Vec<f32>,
    attn_layer_cell_weights: &'a [f32],
    attn_layer_attn_weights: &'a [f32],
    kernel: FloatKernel,
}

impl<'a> AttentionWrapper<'a> {
    /// The original's constructor and `SetWeights`: `wrapper_weights`, the attention layer of
    /// `[inner_cell_hidden_size + attn_context_depth, attn_layer_depth]`, empty for none.
    pub(super) fn new(
        (batch_size, attn_context_depth, attn_layer_depth, inner_cell_hidden_size): (
            usize,
            usize,
            usize,
            usize,
        ),
        mechanism: BahdanauAttention<'a>,
        wrapper_weights: &'a [f32],
        kernel: FloatKernel,
    ) -> AttentionWrapper<'a> {
        let has_attn_layer = !wrapper_weights.is_empty();
        let mem_max_steps = mechanism.max_memory_steps();
        let (cell_weights, attn_weights) = if has_attn_layer {
            // cell weight size and attn weight size in the attn layer
            let cws = inner_cell_hidden_size * attn_layer_depth;
            let aws = attn_context_depth * attn_layer_depth;
            (&wrapper_weights[..cws], &wrapper_weights[cws..cws + aws])
        } else {
            (&wrapper_weights[..0], &wrapper_weights[..0])
        };
        AttentionWrapper {
            batch_size,
            attn_context_depth,
            attn_layer_depth,
            inner_cell_hidden_size,
            has_attn_layer,
            mechanism,
            alignments: vec![0.0; batch_size * mem_max_steps],
            attn_context: vec![0.0; batch_size * attn_context_depth],
            attn_states: vec![0.0; if has_attn_layer { batch_size * attn_layer_depth } else { 0 }],
            attn_layer_cell_weights: cell_weights,
            attn_layer_attn_weights: attn_weights,
            kernel,
        }
    }

    /// The original's `GetAttentionSize`: the depth of the state the next step reads.
    pub(super) fn attention_size(&self) -> usize {
        if self.has_attn_layer { self.attn_layer_depth } else { self.attn_context_depth }
    }

    /// The original's `GetAttnStates`.
    pub(super) fn attn_states(&self) -> &[f32] {
        if self.has_attn_layer { &self.attn_states } else { &self.attn_context }
    }

    /// The original's `ProcessOutput`: `rnn_cell_output` of `[batch_size, inner_cell_hidden_size]`.
    ///
    /// # Errors
    ///
    /// Those of the products.
    pub(super) fn process_output(&mut self, rnn_cell_output: &[f32]) -> Result<(), KernelError> {
        let (batch, depth) = (self.batch_size, self.attn_layer_depth);
        let layer = |k: usize, beta: f32| Product {
            trans_b: false,
            m: batch,
            n: depth,
            k,
            alpha: 1.0,
            lda: k,
            ldb: depth,
            beta,
            ldc: depth,
        };
        if self.has_attn_layer {
            // rnn_cell_output * cell_weights, (part of the attention layer above the attention mechanism).
            layer(self.inner_cell_hidden_size, 0.0).run(
                self.kernel,
                rnn_cell_output,
                self.attn_layer_cell_weights,
                &mut self.attn_states,
            )?;
        }
        // Get the context which is calculated within attention mechanism. Bahdanau's needs no previous alignment.
        self.mechanism.compute(rnn_cell_output, &mut self.attn_context, &mut self.alignments)?;
        if self.has_attn_layer {
            // concat([p_cell_output, context]) * stack([attn_layer_cell_weights_, attn_layer_attn_weights_]):
            // the context's part added to the cell's.
            layer(self.attn_context_depth, 1.0).run(
                self.kernel,
                &self.attn_context,
                self.attn_layer_attn_weights,
                &mut self.attn_states,
            )?;
        }
        Ok(())
    }
}
