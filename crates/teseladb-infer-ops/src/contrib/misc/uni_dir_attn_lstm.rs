// Origin: d6b9fa86826c4d4f6c75c0c2c9952f349383bffbf93219f71bb6a207f47d49f5
// Origin: 9a471e4ad7c5bb58f254b703907659dcac48c7cb666916430e7fb429e5acbfd1
// Origin: 41ddc6bfaa08192b1f44e305b3d7bc5618d552b53eb79363ad2dc107a213249b
//! One direction of AttnLSTM (026 T268, FR-117), from the original's `UniDirectionalAttnLstm`
//! (`uni_dir_attn_lstm.cc`, `uni_dir_attn_lstm.h`) and its `ActivationInfo` (`activation_info.h`) of
//! `contrib_ops/cpu/attnlstm`: the LSTM of `core/providers/cpu/rnn` whose input at each step is the step of `X`
//! followed by the attention state of the step before. `X · W[iofc]^T` is computed for every step at once from the
//! first columns of `W`; at each step the attention state times the last columns of `W` and `H_{t-1} · R[iofc]^T` are
//! added, the gates run as the LSTM's (the gate functions of [`crate::rnn::deepcpu`]) and the step's output goes to
//! the attention wrapper. The original's thread split of the hidden rows is not used by its computation, and has no
//! counterpart here.

use teseladb_infer::exec::KernelError;
use teseladb_infer_math::platform::FloatKernel;

use super::attention_wrapper::AttentionWrapper;
use super::bahdanau_attention::Product;
use crate::rnn::deepcpu::{GateActivation, clip_with_bias};
use crate::rnn::helpers::{Direction, reverse_sequence};

/// `Wb + Rb` of the gates i, o, f and c.
struct BiasGates {
    i: Vec<f32>,
    o: Vec<f32>,
    f: Vec<f32>,
    c: Vec<f32>,
}

/// The original's `UniDirectionalAttnLstm<float>`.
pub(super) struct UniDirectionalAttnLstm<'a> {
    pub(super) seq_length: usize,
    pub(super) batch_size: usize,
    pub(super) input_size: usize,
    pub(super) hidden_size: usize,
    pub(super) direction: Direction,
    pub(super) input_forget: bool,
    pub(super) clip: f32,
    /// `[Wb[iofc], Rb[iofc]]` of the direction, empty for none.
    pub(super) bias: &'a [f32],
    /// `P[iof]` of the direction, empty for none.
    pub(super) peepholes: &'a [f32],
    /// The initial hidden and cell states of the direction, empty for zeros.
    pub(super) initial_states: (&'a [f32], &'a [f32]),
    /// The activations f, g and h.
    pub(super) activations: (GateActivation, GateActivation, GateActivation),
    pub(super) attention_wrapper: AttentionWrapper<'a>,
    pub(super) kernel: FloatKernel,
}

/// Where one direction writes: its part of `Y` (laid out `[seq, num_directions, batch, hidden]` from the direction's
/// first row), and `Y_h` and `Y_c` of the direction.
pub(super) struct DirectionOutputs<'o> {
    pub(super) outputs: Option<&'o mut [f32]>,
    pub(super) final_hidden_state: &'o mut [f32],
    pub(super) final_cell_state: &'o mut [f32],
}

/// The original's `elementwise_product`: `dest += op1 (.) op2`.
fn elementwise_product(op1: &[f32], op2: &[f32], dest: &mut [f32]) {
    for ((d, &a), &b) in dest.iter_mut().zip(op1).zip(op2) {
        *d += a * b;
    }
}

impl UniDirectionalAttnLstm<'_> {
    /// The original's `LoadBias`: `Wb + Rb` of each gate.
    fn bias_gates(&self) -> Option<BiasGates> {
        let h = self.hidden_size;
        if self.bias.is_empty() {
            return None;
        }
        let fused = |gate: usize| -> Vec<f32> {
            (0..h).map(|j| self.bias[gate * h + j] + self.bias[gate * h + j + 4 * h]).collect()
        };
        Some(BiasGates { i: fused(0), o: fused(1), f: fused(2), c: fused(3) })
    }

    /// The original's `Compute`.
    ///
    /// # Errors
    ///
    /// Those of the products and the activations.
    pub(super) fn compute(
        &mut self,
        inputs: &[f32],
        sequence_lengths: Option<&[i32]>,
        num_directions: usize,
        (input_weights, recurrent_weights): (&[f32], &[f32]),
        outs: DirectionOutputs<'_>,
    ) -> Result<(), KernelError> {
        let (seq, batch, input, hidden) =
            (self.seq_length, self.batch_size, self.input_size, self.hidden_size);
        // if sequence lengths weren't provided, use internal array and init all to seq_length
        let all = vec![seq as i32; batch];
        let lengths = sequence_lengths.unwrap_or(&all);
        let lens: Vec<usize> = lengths.iter().map(|&l| l.max(0) as usize).collect();
        let batch_hidden = batch * hidden;
        let output_step_length = if self.direction == Direction::Forward && num_directions == 2 {
            2 * batch_hidden
        } else {
            batch_hidden
        };
        let output_sequence = outs.outputs.is_some();
        let reversed;
        let inputs = if self.direction == Direction::Reverse {
            let mut buffer = vec![0.0f32; seq * batch * input];
            reverse_sequence(inputs, &mut buffer, lengths, seq, (batch, input), 1);
            reversed = buffer;
            &reversed[..]
        } else {
            inputs
        };
        // The steps' outputs as the original writes them: with its step length, or the final state alone.
        let mut out =
            vec![0.0f32; if output_sequence { seq * output_step_length } else { batch_hidden }];

        let max_len = lens.iter().copied().max().unwrap_or(0);
        let min_len = lens.iter().copied().min().unwrap_or(0).min(seq);
        let h4 = 4 * hidden;
        let attention_size = self.attention_wrapper.attention_size();
        let total_rows = max_len * batch;
        let step_iofc_stride = batch * h4;
        let mut iofc = vec![0.0f32; h4 * batch * seq];

        // apply the weights to all the inputs and save to output_IOFC
        Product {
            trans_b: true,
            m: total_rows,
            n: h4,
            k: input,
            alpha: 1.0,
            lda: input,
            ldb: input + attention_size,
            beta: 0.0,
            ldc: h4,
        }
        .run(self.kernel, &inputs[..total_rows * input], input_weights, &mut iofc)?;

        let bias = self.bias_gates();
        let mut prev_h = vec![0.0f32; batch_hidden];
        if !self.initial_states.0.is_empty() {
            prev_h.copy_from_slice(self.initial_states.0);
        }
        let mut c_prev = vec![0.0f32; batch_hidden];
        if !self.initial_states.1.is_empty() {
            c_prev.copy_from_slice(self.initial_states.1);
        }
        let mut scratch = Vec::with_capacity(hidden);

        for step in 0..max_len {
            let step_iofc = &mut iofc[step * step_iofc_stride..(step + 1) * step_iofc_stride];
            // Xt*(W[iofc]^T) = INPUTt * W[iofc]^T + At-1 * WA[iofc]
            Product {
                trans_b: true,
                m: batch,
                n: h4,
                k: attention_size,
                alpha: 1.0,
                lda: attention_size,
                ldb: input + attention_size,
                beta: 1.0,
                ldc: h4,
            }
            .run(
                self.kernel,
                self.attention_wrapper.attn_states(),
                &input_weights[input..],
                step_iofc,
            )?;
            // calculate Xt*(W[iofc]^T) + Ht-1*R[iofc]
            Product {
                trans_b: true,
                m: batch,
                n: h4,
                k: hidden,
                alpha: 1.0,
                lda: hidden,
                ldb: hidden,
                beta: 1.0,
                ldc: h4,
            }
            .run(self.kernel, &prev_h, recurrent_weights, step_iofc)?;

            let offset = if output_sequence { step * output_step_length } else { 0 };
            for (b, &len) in lens.iter().enumerate() {
                let row = offset + b * hidden;
                if step >= min_len && step >= len {
                    if output_sequence {
                        out[row..row + hidden].fill(0.0);
                    }
                    continue;
                }
                let gates = &mut step_iofc[b * h4..(b + 1) * h4];
                let c = &mut c_prev[b * hidden..(b + 1) * hidden];
                self.gate_computations(gates, c, &bias, &mut scratch)?;
                let (_, rest) = gates.split_at(hidden);
                let po = &rest[..hidden];
                self.activations.2.merge(self.kernel, (c, po), &mut out[row..row + hidden])?;
            }
            // copy last row to final_cell_state
            for (row, &len) in lens.iter().enumerate() {
                if step + 1 == len {
                    outs.final_cell_state[row * hidden..(row + 1) * hidden]
                        .copy_from_slice(&c_prev[row * hidden..(row + 1) * hidden]);
                }
            }
            let step_output = &out[offset..offset + batch_hidden];
            prev_h.copy_from_slice(step_output);
            self.attention_wrapper.process_output(step_output)?;
        }

        match outs.outputs {
            None => outs.final_hidden_state.copy_from_slice(&out[..batch_hidden]),
            Some(y) => {
                // copy last output to final_hidden_state
                for (i, &len) in lens.iter().enumerate() {
                    let src = (len.max(1) - 1) * output_step_length + i * hidden;
                    outs.final_hidden_state[i * hidden..(i + 1) * hidden]
                        .copy_from_slice(&out[src..src + hidden]);
                }
                if self.direction == Direction::Reverse {
                    reverse_sequence(&out, y, lengths, max_len, (batch, hidden), num_directions);
                } else {
                    for step in 0..seq {
                        let at = step * output_step_length;
                        y[at..at + batch_hidden].copy_from_slice(&out[at..at + batch_hidden]);
                    }
                }
            }
        }
        Ok(())
    }

    /// The original's `GateComputations` for one row: the gates `i`, `f`, `c` and `o` in place and the cell `c`
    /// updated in place.
    fn gate_computations(
        &self,
        gates: &mut [f32],
        c: &mut [f32],
        bias: &Option<BiasGates>,
        scratch: &mut Vec<f32>,
    ) -> Result<(), KernelError> {
        let hidden = self.hidden_size;
        let (f, g, _) = &self.activations;
        let (pi, rest) = gates.split_at_mut(hidden);
        let (po, rest) = rest.split_at_mut(hidden);
        let (pf, pc) = rest.split_at_mut(hidden);
        let peep = |gate: usize| {
            (!self.peepholes.is_empty())
                .then(|| &self.peepholes[gate * hidden..(gate + 1) * hidden])
        };
        // Input Gate
        if let Some(p_i) = peep(0) {
            elementwise_product(c, p_i, pi);
        }
        clip_with_bias(self.clip, bias.as_ref().map(|b| &b.i[..]), pi);
        f.apply(self.kernel, pi, scratch)?;
        // Forget Gate
        if self.input_forget {
            for (pf, &pi) in pf.iter_mut().zip(pi.iter()) {
                *pf = 1.0 - pi;
            }
        } else {
            if let Some(p_f) = peep(2) {
                elementwise_product(c, p_f, pf);
            }
            clip_with_bias(self.clip, bias.as_ref().map(|b| &b.f[..]), pf);
            f.apply(self.kernel, pf, scratch)?;
        }
        // Block Gate
        clip_with_bias(self.clip, bias.as_ref().map(|b| &b.c[..]), pc);
        g.apply(self.kernel, pc, scratch)?;
        // C_current. use previous C value as input, and update in-place
        for (((cur, &f), &i), &g) in c.iter_mut().zip(pf.iter()).zip(pi.iter()).zip(pc.iter()) {
            *cur = *cur * f + i * g;
        }
        // Output Gate
        if let Some(p_o) = peep(1) {
            elementwise_product(c, p_o, po);
        }
        clip_with_bias(self.clip, bias.as_ref().map(|b| &b.o[..]), po);
        f.apply(self.kernel, po, scratch)
    }
}
