// Origin: 35ec8eb9a7124bc6d6bab13f863c82dff77abe1f34d608169afd6dcbd2f258dd
// Origin: 2e329577f8a4f1581126697081a23f064b274fa9c881ad96046d09e384e3acf2
// Origin: 95f52bee0a0dbf5a02a6b27bbd51b4ace32df41a5414ac0af4a1b0b74b37178e
// Origin: b3684f055e02a007b0430ee4aa4d0d9148f60be77f77b55c5ca27a6dd57848fc
// Origin: ac3bd9d8eae89de081195f7fc5b95e42d3b654ab25aefb4a6f90ad136cf1c272
// Origin: b321a2c28676fa66128bb16662fcba9a130fb303eea9f22899f2d133e0337205
//! LSTM on `f32` (026 T256, FR-117), from the original's `DeepCpuLstmOp` (`deep_cpu_lstm.cc`, `deep_cpu_lstm.h`),
//! `LSTMBase` (`lstm_base.cc`, `lstm_base.h`) and `UniDirectionalLstm` (`uni_directional_lstm.cc`,
//! `uni_directional_lstm.h`) of `core/providers/cpu/rnn`: per direction, `X · W[iofc]^T` for every step at once,
//! then step by step `H_{t-1} · R[iofc]^T` added, the input, forget and cell gates with their peepholes, bias and
//! clip, the cell `C_t = f (.) C_{t-1} + i (.) c`, the output gate on `C_t` and `H_t = h(C_t) (.) o`.
//!
//! The original registers `f64` too and then refuses it in `Compute`; so does this kernel. Its products run on the
//! gemm of `teseladb-infer-math` with the weights as they come (the original's pre-packing into MLAS's layout has no
//! counterpart here, D-237, and nor does the training mode). The work splits over the job's threads as the
//! original's (T280): the product by `W` on the pool, then more than 4 rows, or 2 rows or more of at most 256 cells,
//! go in groups of `⌈B / threads⌉` rows (`batch_parallel_`), each group stepping through the sequence on its own with
//! its products on no pool and writing its rows in place; otherwise every row steps at once with each step's product
//! on the pool. The forward direction writes `Y` in place and the reverse one through its own buffer, as the
//! original's. [`LstmBase::compute_impl`] also runs DynamicQuantizeLSTM, whose weights are quantized
//! ([`Weights::Quant`]).

use teseladb_infer::exec::parallel::{
    TensorOpCost, degree_of_parallelism, try_parallel_for_result,
};
use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
    Parallel, Sequential,
};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::inplace::{Region, RegionError, StridedMut, split_regions};
use teseladb_infer_math::platform::FloatKernel;

use super::deepcpu::{GateActivation, clip_with_bias};
use super::gru::{RANGES, Sizes, common_attributes, read_activations};
use super::helpers::{
    ActivationEntry, CommonInputs, Direction, QuantWeights, calculate_output_step_length,
    compute_gemm, compute_quant_gemm, reverse_sequence, validate_rnn_inputs_of_layout,
};
use super::simple_rnn::def;
use crate::nn::conv::conv_attributes::{dims_string, invalid, signed_dims};
use crate::nn::conv::convolution::shape_of;

/// The original's `LSTMBase`: the attributes LSTM and DynamicQuantizeLSTM share.
pub(crate) struct LstmBase {
    direction: Direction,
    num_directions: usize,
    activations: Vec<ActivationEntry>,
    clip: f32,
    input_forget: bool,
    hidden_size: i64,
    kernel: FloatKernel,
}

/// The original's `UniDirectionalLstm`: one direction's bias, peepholes, initial state and activations.
struct UniDirectionalLstm<'a> {
    sizes: Sizes,
    direction: Direction,
    num_directions: usize,
    /// `[Wb[iofc], Rb[iofc]]` of the direction.
    bias: Option<&'a [f32]>,
    /// `P[iof]` of the direction.
    peepholes: Option<&'a [f32]>,
    initial_hidden: Option<&'a [f32]>,
    initial_cell: Option<&'a [f32]>,
    input_forget: bool,
    clip: f32,
    f: GateActivation,
    g: GateActivation,
    h: GateActivation,
    kernel: FloatKernel,
}

/// The rows a group of [`UniDirectionalLstm::compute`] steps through the sequence on its own: the original's
/// `num_seq_to_compute` rows from `seq_start` of `sequences_calculator`, with what they read and write.
struct Group<'a> {
    /// The first row.
    first: usize,
    /// The rows.
    rows: usize,
    /// `X · W[iofc]^T` of the rows at every step, `rows · 4H` elements a step, `B · 4H` apart.
    iofc: StridedMut<'a, f32>,
    /// The output of the rows at every step, `rows · H` elements a step, `output_step_length` apart in `Y` (or `B · H`
    /// apart in the reverse direction's buffer), when the node produces `Y`.
    out: Option<StridedMut<'a, f32>>,
    /// The cells of the rows, updated in place.
    cell: &'a mut [f32],
    /// The hidden states of the rows the next step reads.
    prev_h: &'a mut [f32],
    /// The rows of `Y_c`.
    final_cell: &'a mut [f32],
    /// The rows of `Y_h`, the output of each step when the node does not produce `Y`.
    final_hidden: &'a mut [f32],
}

/// The sequence lengths of the rows and the bounds of the steps.
struct Steps<'a> {
    lengths: &'a [i32],
    min_len: usize,
    max_len: usize,
}

/// Rows above which the original splits the batch into groups (`SetNumThreads`).
const BATCH_PARALLEL_ROWS: usize = 4;
/// Cells up to which two rows or more split into groups.
const BATCH_PARALLEL_HIDDEN: usize = 256;

/// The weights of one direction, the original's `GemmWeights`: floats of `{gates, inner}` for LSTM, or quantized
/// weights of `{inner, gates}` for DynamicQuantizeLSTM.
#[derive(Clone, Copy)]
pub(crate) enum Weights<'a> {
    Float(&'a [f32]),
    Quant(QuantWeights<'a>),
}

/// The original's `elementwise_product`: `dest += op1 (.) op2`.
fn elementwise_product(op1: &[f32], op2: &[f32], dest: &mut [f32]) {
    for ((d, &a), &b) in dest.iter_mut().zip(op1).zip(op2) {
        *d += a * b;
    }
}

/// `Wb + Rb` of the gates i, o, f and c.
type BiasGates = (Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>);
/// The peepholes of the gates i, o and f.
type Peepholes = (Vec<f32>, Vec<f32>, Vec<f32>);

/// The final states of one direction: `Y_h` and `Y_c`.
struct FinalStates<'a> {
    hidden: &'a mut [f32],
    cell: &'a mut [f32],
}

impl UniDirectionalLstm<'_> {
    /// The original's `ComputeGemm` of either kind of weights on the threads of `parallel`: `C = A · W + beta · C`,
    /// with `A` of `m × k` and `C` of `m × n` with leading dimension `ldc`.
    fn gemm(
        &self,
        parallel: &dyn Parallel,
        weights: &Weights<'_>,
        (m, n, k): (usize, usize, usize),
        (beta, a): (f32, &[f32]),
        c: &mut [f32],
        ldc: usize,
    ) -> Result<(), KernelError> {
        match weights {
            Weights::Float(w) => {
                compute_gemm(parallel, self.kernel, (m, n, k), (1.0, beta), a, w, c, ldc)
            }
            Weights::Quant(q) => {
                compute_quant_gemm(parallel, self.kernel, (m, n, k), beta, a, q, c, ldc)
            }
        }
    }

    /// The original's `ComputeImpl`: `outputs` gets each step's state when the node produces `Y`.
    fn compute(
        &self,
        parallel: &dyn Parallel,
        inputs: &[f32],
        sequence_lengths: &[i32],
        (w, r): (Weights<'_>, Weights<'_>),
        outputs: Option<&mut [f32]>,
        last: FinalStates<'_>,
    ) -> Result<(), KernelError> {
        let Sizes { seq, batch, input, hidden } = self.sizes;
        let frame = self.sizes.count(&[batch, hidden])?;
        let h4 = 4 * hidden;
        let reversed;
        let inputs = if self.direction == Direction::Reverse {
            let mut buffer = vec![0.0f32; seq * batch * input];
            reverse_sequence(inputs, &mut buffer, sequence_lengths, seq, (batch, input), 1);
            reversed = buffer;
            &reversed[..]
        } else {
            inputs
        };
        let output_sequence = outputs.is_some();
        // The forward direction writes `Y` in place, its steps `output_step_length` apart; the reverse direction
        // writes a buffer of its own, reversed into `Y` at the end (`uni_directional_lstm.cc:249-267, 454-456`).
        let reverse = self.direction == Direction::Reverse;
        let mut y = outputs;
        let mut reversed_out = vec![
            0.0f32;
            if output_sequence && reverse {
                self.sizes.count(&[seq, batch, hidden])?
            } else {
                0
            }
        ];
        let (mut out, out_ld) = if reverse {
            (output_sequence.then_some(&mut reversed_out[..]), frame)
        } else {
            let step_length =
                calculate_output_step_length(batch, hidden, self.num_directions, self.direction);
            (y.as_deref_mut(), step_length)
        };

        let max_len = sequence_lengths.iter().copied().max().unwrap_or(0).max(0) as usize;
        let min_len =
            (sequence_lengths.iter().copied().min().unwrap_or(0).max(0) as usize).min(seq);
        let total_rows = max_len * batch;

        // apply the weights to all the inputs and save to output_IOFC
        let mut iofc = vec![0.0f32; self.sizes.count(&[h4, total_rows])?];
        let first_inputs = &inputs[..total_rows * input];
        self.gemm(parallel, &w, (total_rows, h4, input), (0.0, first_inputs), &mut iofc, h4)?;

        // Wb + Rb of each gate, in the order i, o, f, c
        let bias: Option<Vec<f32>> =
            self.bias.map(|b| b[..h4].iter().zip(&b[h4..2 * h4]).map(|(x, y)| x + y).collect());
        let gate = |v: &[f32], i: usize| -> Vec<f32> { v[i * hidden..(i + 1) * hidden].to_vec() };
        let bias_gates = bias.as_ref().map(|b| (gate(b, 0), gate(b, 1), gate(b, 2), gate(b, 3)));
        let peep = self.peepholes.map(|p| (gate(p, 0), gate(p, 1), gate(p, 2)));

        let mut prev_h = vec![0.0f32; frame];
        if let Some(h0) = self.initial_hidden {
            prev_h.copy_from_slice(h0);
        }
        let mut c_prev = vec![0.0f32; frame];
        if let Some(c0) = self.initial_cell {
            c_prev.copy_from_slice(c0);
        }

        if max_len > 0 && batch > 0 {
            // `SetNumThreads` and `ComputeImpl` (`uni_directional_lstm.cc:304-413, 604-622`): more than 4 rows, or 2
            // rows or more of at most 256 cells, go in groups of `⌈B / threads⌉` rows, `TryParallelFor` over the
            // groups at `max_len · (rows · 4H · H + rows)` cycles each, each group's products on no pool; else every
            // row steps at once with the products on the pool.
            let threads = degree_of_parallelism(parallel);
            let batch_parallel =
                batch > BATCH_PARALLEL_ROWS || (batch >= 2 && hidden <= BATCH_PARALLEL_HIDDEN);
            let per_group = if batch_parallel { batch.div_ceil(threads) } else { batch };
            let steps = Steps { lengths: sequence_lengths, min_len, max_len };
            let gates = (&bias_gates, &peep);
            let last = (&mut *last.cell, &mut *last.hidden);
            let mut groups = self.groups(
                &mut iofc,
                (out.as_deref_mut(), out_ld),
                (&mut c_prev, &mut prev_h),
                last,
                max_len,
                per_group,
            )?;
            if batch_parallel {
                let cycles = max_len * (per_group * h4 * hidden + per_group);
                try_parallel_for_result(
                    parallel,
                    &mut groups,
                    1,
                    &TensorOpCost::cycles(cycles as f64),
                    |_, groups| {
                        groups
                            .iter_mut()
                            .try_for_each(|g| self.run_group(&Sequential, g, &r, &steps, gates))
                    },
                )?;
            } else {
                for g in &mut groups {
                    self.run_group(parallel, g, &r, &steps, gates)?;
                }
            }
        }

        for (i, &len) in sequence_lengths.iter().enumerate() {
            let dst = &mut last.hidden[i * hidden..(i + 1) * hidden];
            if len <= 0 {
                // zero out final_hidden_state if seq_len == 0
                dst.fill(0.0);
            } else if let Some(out) = out.as_deref() {
                // copy last output to final_hidden_state
                let src = (len as usize - 1) * out_ld + i * hidden;
                dst.copy_from_slice(&out[src..src + hidden]);
            }
        }
        if reverse && let Some(y) = y {
            reverse_sequence(
                &reversed_out,
                y,
                sequence_lengths,
                seq,
                (batch, hidden),
                self.num_directions,
            );
        }
        Ok(())
    }

    /// The groups of `per_group` rows: each takes its rows of `iofc`, of `out` (`max_len` steps `out_ld` apart), of
    /// the cells and hidden states and of `Y_c` and `Y_h`, written in place.
    fn groups<'g>(
        &self,
        iofc: &'g mut [f32],
        (out, out_ld): (Option<&'g mut [f32]>, usize),
        (cells, prev_h): (&'g mut [f32], &'g mut [f32]),
        (final_cell, final_hidden): (&'g mut [f32], &'g mut [f32]),
        max_len: usize,
        per_group: usize,
    ) -> Result<Vec<Group<'g>>, KernelError> {
        let Sizes { batch, hidden, .. } = self.sizes;
        let h4 = 4 * hidden;
        let firsts: Vec<usize> = (0..batch).step_by(per_group).collect();
        let rows = |first: usize| per_group.min(batch - first);
        let regions = |width: usize, ld: usize| -> Vec<Region> {
            firsts
                .iter()
                .map(|&first| Region {
                    offset: first * width,
                    rows: max_len,
                    cols: rows(first) * width,
                    ld,
                })
                .collect()
        };
        let region_error = |e: RegionError| invalid(format!("{e:?}"));
        let iofc = split_regions(iofc, &regions(h4, batch * h4)).map_err(region_error)?;
        let mut outs: Vec<Option<StridedMut<'g, f32>>> = match out {
            Some(out) => split_regions(out, &regions(hidden, out_ld))
                .map_err(region_error)?
                .into_iter()
                .map(Some)
                .collect(),
            None => firsts.iter().map(|_| None).collect(),
        };
        let stretch = per_group * hidden;
        Ok(iofc
            .into_iter()
            .zip(outs.drain(..))
            .zip(cells.chunks_mut(stretch).zip(prev_h.chunks_mut(stretch)))
            .zip(final_cell.chunks_mut(stretch).zip(final_hidden.chunks_mut(stretch)))
            .zip(&firsts)
            .map(|((((iofc, out), (cell, prev_h)), (final_cell, final_hidden)), &first)| Group {
                first,
                rows: rows(first),
                iofc,
                out,
                cell,
                prev_h,
                final_cell,
                final_hidden,
            })
            .collect())
    }

    /// The original's `sequences_calculator` for one group: every step of its rows, the product of the step on
    /// `parallel`.
    fn run_group(
        &self,
        parallel: &dyn Parallel,
        g: &mut Group<'_>,
        r: &Weights<'_>,
        steps: &Steps<'_>,
        gates: (&Option<BiasGates>, &Option<Peepholes>),
    ) -> Result<(), KernelError> {
        let hidden = self.sizes.hidden;
        let h4 = 4 * hidden;
        let mut scratch = Vec::with_capacity(hidden);
        let Group { first, rows, iofc, out, cell, prev_h, final_cell, final_hidden } = g;
        let output_sequence = out.is_some();
        for step in 0..steps.max_len {
            let step_iofc = iofc.row_mut(step);
            // calculate Xt*(W[iofc]^T) + Ht-t*R[iofc]
            self.gemm(parallel, r, (*rows, h4, hidden), (1.0, prev_h), step_iofc, h4)?;
            let output: &mut [f32] = match out {
                Some(out) => out.row_mut(step),
                None => final_hidden,
            };
            for local in 0..*rows {
                let len = steps.lengths[*first + local].max(0) as usize;
                let at = local * hidden..(local + 1) * hidden;
                if step >= steps.min_len && step >= len {
                    if output_sequence {
                        output[at].fill(0.0);
                    }
                    continue;
                }
                let row = &mut step_iofc[local * h4..(local + 1) * h4];
                let (pi, rest) = row.split_at_mut(hidden);
                let (po, rest) = rest.split_at_mut(hidden);
                let (pf, pc) = rest.split_at_mut(hidden);
                let c = &mut cell[at.clone()];
                self.gates((pi, po, pf, pc), c, gates, &mut scratch)?;
                self.h.merge(self.kernel, (c, po), &mut output[at])?;
            }
            // copy last row to final_cell_state
            for local in 0..*rows {
                let len = steps.lengths[*first + local];
                let at = local * hidden..(local + 1) * hidden;
                if step + 1 == len.max(0) as usize {
                    final_cell[at.clone()].copy_from_slice(&cell[at.clone()]);
                }
                if step == 0 && len == 0 {
                    final_cell[at].fill(0.0);
                }
            }
            prev_h.copy_from_slice(output);
        }
        Ok(())
    }

    /// The original's `GateComputations` for one row: the gates `i`, `f`, `c` and `o` in place and the cell `c`
    /// updated in place.
    fn gates(
        &self,
        (pi, po, pf, pc): (&mut [f32], &mut [f32], &mut [f32], &mut [f32]),
        c: &mut [f32],
        (bias, peep): (&Option<BiasGates>, &Option<Peepholes>),
        scratch: &mut Vec<f32>,
    ) -> Result<(), KernelError> {
        // Input Gate
        if let Some((p_i, _, _)) = peep {
            elementwise_product(c, p_i, pi);
        }
        clip_with_bias(self.clip, bias.as_ref().map(|b| &b.0[..]), pi);
        self.f.apply(self.kernel, pi, scratch)?;
        // Forget Gate
        if self.input_forget {
            for (f, &i) in pf.iter_mut().zip(pi.iter()) {
                *f = 1.0 - i;
            }
        } else {
            if let Some((_, _, p_f)) = peep {
                elementwise_product(c, p_f, pf);
            }
            clip_with_bias(self.clip, bias.as_ref().map(|b| &b.2[..]), pf);
            self.f.apply(self.kernel, pf, scratch)?;
        }
        // Block Gate
        clip_with_bias(self.clip, bias.as_ref().map(|b| &b.3[..]), pc);
        self.g.apply(self.kernel, pc, scratch)?;
        // C_current. use previous C value as input, and update in-place
        for (((cur, &f), &i), &g) in c.iter_mut().zip(pf.iter()).zip(pi.iter()).zip(pc.iter()) {
            *cur = *cur * f + i * g;
        }
        // Output Gate
        if let Some((_, p_o, _)) = peep {
            elementwise_product(c, p_o, po);
        }
        clip_with_bias(self.clip, bias.as_ref().map(|b| &b.1[..]), po);
        self.f.apply(self.kernel, po, scratch)
    }
}

/// The `f32` data of an optional input.
fn data_of<'a>(t: Option<&'a Tensor<'_>>) -> Result<Option<&'a [f32]>, KernelError> {
    Ok(t.map(Tensor::as_slice::<f32>).transpose()?)
}

/// Direction `d`'s block of `frame` elements of an initial state, `None` for an absent or empty one.
fn direction_state(state: Option<&[f32]>, d: usize, frame: usize) -> Option<&[f32]> {
    state.filter(|s| !s.is_empty()).map(|s| &s[d * frame..(d + 1) * frame])
}

/// The original's `LSTMBase::ValidateInputs` for the inputs `ValidateCommonRnnInputs` does not check.
fn validate_inputs(
    (initial_c, p): (Option<&[i64]>, Option<&[i64]>),
    num_directions: i64,
    batch_size: i64,
    hidden_size: i64,
) -> Result<(), KernelError> {
    if let Some(c) = initial_c
        && (c.len() != 3 || c[0] != num_directions || c[1] != batch_size || c[2] != hidden_size)
    {
        return Err(invalid(format!(
            "Input initial_c must have shape {{{num_directions},{batch_size},{hidden_size}}}. Actual:{}",
            dims_string(c)
        )));
    }
    if let Some(p) = p
        && (p.len() != 2 || p[0] != num_directions || p[1] != 3 * hidden_size)
    {
        return Err(invalid(format!(
            "Input P must have shape {{{num_directions},{}}}. Actual:{}",
            3 * hidden_size,
            dims_string(p)
        )));
    }
    Ok(())
}

impl LstmBase {
    /// The original's constructor of `LSTMBase`.
    pub(crate) fn new(info: &KernelInfo<'_>) -> Result<LstmBase, KernelError> {
        let (direction, hidden_size, clip) = common_attributes(info)?;
        let num_directions = if direction == Direction::Bidirectional { 2 } else { 1 };
        let activations = read_activations(info, num_directions, &["sigmoid", "tanh", "tanh"])?;
        Ok(LstmBase {
            direction,
            num_directions,
            activations,
            clip,
            input_forget: info.attr_int_or("input_forget", 0)? != 0,
            hidden_size,
            kernel: crate::cpu::float_kernel(info),
        })
    }

    pub(crate) fn num_directions(&self) -> usize {
        self.num_directions
    }

    pub(crate) fn hidden_size(&self) -> i64 {
        self.hidden_size
    }

    /// The original's `LSTMBase::ComputeImpl` with the shapes of `W` and `R` (of the quantized layout when
    /// `weights_transposed` holds) and the weights of each direction from `weights`.
    pub(crate) fn compute_impl<'w>(
        &self,
        ctx: &mut KernelContext<'_>,
        (w_dims, r_dims): (&[i64], &[i64]),
        weights_transposed: bool,
        weights: &dyn Fn(usize) -> (Weights<'w>, Weights<'w>),
    ) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let (b, sequence_lens, initial_h, initial_c, p) =
            (ctx.input(3), ctx.input(4), ctx.input(5), ctx.input(6), ctx.input(7));

        let nd = self.num_directions;
        let x_dims = signed_dims(x.shape());
        let lens = sequence_lens.map(Tensor::as_slice::<i32>).transpose()?;
        let dims_of = |t: Option<&Tensor<'_>>| t.map(|t| signed_dims(t.shape()));
        let (lens_dims, b_dims, h_dims) = (dims_of(sequence_lens), dims_of(b), dims_of(initial_h));
        let common = CommonInputs {
            x: &x_dims,
            w: w_dims,
            r: r_dims,
            b: b_dims.as_deref(),
            sequence_lens: lens_dims.as_deref().zip(lens),
            initial_h: h_dims.as_deref(),
        };
        validate_rnn_inputs_of_layout(
            &common,
            4,
            (nd as i64, self.hidden_size),
            weights_transposed,
        )?;
        let (seq_length, batch_size) = (x_dims[0], x_dims[1]);
        let (c_dims, p_dims) = (dims_of(initial_c), dims_of(p));
        validate_inputs(
            (c_dims.as_deref(), p_dims.as_deref()),
            nd as i64,
            batch_size,
            self.hidden_size,
        )?;

        // The original's check of 1.31.1: the output strides must fit an int (the sequence lengths are int too), and
        // it runs before any output or buffer is allocated.
        if self.hidden_size > 0 && batch_size > i64::from(i32::MAX) / self.hidden_size / nd as i64 {
            return Err(KernelError::Invalid(format!(
                "LSTM output stride exceeds the maximum supported int value. batch_size={batch_size}, \
                 hidden_size={}, num_directions={nd}",
                self.hidden_size
            )));
        }

        let y_dims = [seq_length, nd as i64, batch_size, self.hidden_size];
        let state_dims = [nd as i64, batch_size, self.hidden_size];
        let produce_y = ctx.output(0, shape_of(&y_dims)?)?.is_some();
        let produce_y_h = ctx.output(1, shape_of(&state_dims)?)?.is_some();
        let produce_y_c = ctx.output(2, shape_of(&state_dims)?)?.is_some();
        // Reset output and return if max sequence length is 0: the outputs are created zero.
        if lens.is_some_and(|l| l.iter().max() == Some(&0)) {
            return Ok(());
        }

        let sizes = Sizes {
            seq: seq_length as usize,
            batch: batch_size as usize,
            input: x_dims[2] as usize,
            hidden: self.hidden_size as usize,
        };
        let frame = sizes.batch * sizes.hidden;
        let all_lengths = vec![seq_length as i32; sizes.batch];
        let lens = lens.unwrap_or(&all_lengths);
        let slice = data_of;
        let x_data = x.as_slice::<f32>()?;
        let (b_data, p_data, h0, c0) = (slice(b)?, slice(p)?, slice(initial_h)?, slice(initial_c)?);
        let mut y_h = vec![0.0f32; nd * frame];
        let mut y_c = vec![0.0f32; nd * frame];
        let h = sizes.hidden;
        let parallel = ctx.parallel();
        // `Y` is written in place, as the original's directions write into its span (`lstm_base.cc:104-167`).
        let mut y = match ctx.output(0, shape_of(&y_dims)?)? {
            Some(t) if produce_y => Some(t.as_mut_slice::<f32>()?),
            _ => None,
        };
        for d in 0..nd {
            let direction = match self.direction {
                Direction::Bidirectional if d == 0 => Direction::Forward,
                Direction::Bidirectional => Direction::Reverse,
                other => other,
            };
            let state = |s| direction_state(s, d, frame);
            let lstm = UniDirectionalLstm {
                sizes,
                direction,
                num_directions: nd,
                bias: b_data.map(|b| &b[d * 8 * h..(d + 1) * 8 * h]),
                peepholes: p_data.filter(|p| !p.is_empty()).map(|p| &p[d * 3 * h..(d + 1) * 3 * h]),
                initial_hidden: state(h0),
                initial_cell: state(c0),
                input_forget: self.input_forget,
                clip: self.clip,
                f: GateActivation::new(&self.activations[3 * d])?,
                g: GateActivation::new(&self.activations[3 * d + 1])?,
                h: GateActivation::new(&self.activations[3 * d + 2])?,
                kernel: self.kernel,
            };
            let outputs = y.as_deref_mut().map(|y| &mut y[d * frame..]);
            let last = FinalStates {
                hidden: &mut y_h[d * frame..(d + 1) * frame],
                cell: &mut y_c[d * frame..(d + 1) * frame],
            };
            lstm.compute(parallel, x_data, lens, weights(d), outputs, last)?;
        }
        for (index, produced, data, dims) in
            [(1, produce_y_h, &y_h, &state_dims[..]), (2, produce_y_c, &y_c, &state_dims[..])]
        {
            if produced && let Some(t) = ctx.output(index, shape_of(dims)?)? {
                t.as_mut_slice::<f32>()?.copy_from_slice(data);
            }
        }
        Ok(())
    }
}

/// The kernel of LSTM.
struct Lstm {
    base: LstmBase,
}

impl OpKernel for Lstm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        match x.dtype() {
            DataType::F32 => {}
            DataType::F64 => return Err(invalid("LSTM operator does not support double yet")),
            other => {
                return Err(invalid(format!("Invalid data type for LSTM operator of {other:?}")));
            }
        }
        let w = ctx.required_input(1)?;
        let r = ctx.required_input(2)?;
        let (w_data, r_data) = (w.as_slice::<f32>()?, r.as_slice::<f32>()?);
        let (w_dims, r_dims) = (signed_dims(w.shape()), signed_dims(r.shape()));
        let nd = self.base.num_directions.max(1);
        let (w_size, r_size) = (w_data.len() / nd, r_data.len() / nd);
        let direction_weights = |d: usize| {
            (
                Weights::Float(&w_data[d * w_size..(d + 1) * w_size]),
                Weights::Float(&r_data[d * r_size..(d + 1) * r_size]),
            )
        };
        self.base.compute_impl(ctx, (&w_dims, &r_dims), false, &direction_weights)
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Lstm { base: LstmBase::new(info)? }))
}

/// Registers the kernels of LSTM.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for range in RANGES {
        registry.register(def("LSTM", range, &[DataType::F32, DataType::F64]), create)?;
    }
    Ok(())
}
