// Origin: 04a6b5a45dfdaba29ec10ae47a2486a9837ce4b65b7355c22ed7ca6546528b6c
// Origin: 8fa6fe264031c637ec299a791ddb7fcc15910dcd1942de4bbadaba3156479281
//! GRU on `f32` (026 T256, FR-117), from the original's `DeepCpuGruOp` and `UniDirectionalGru` (`deep_cpu_gru.cc`
//! and `deep_cpu_gru.h` of `core/providers/cpu/rnn`): per direction, `X · W[zrh]^T` for every step at once, then
//! step by step the update and reset gates on `H_{t-1} · R[zr]^T`, the candidate with the reset applied before
//! (`linear_before_reset`) or after the product by `Rh`, and `H_t = (1 - z) (.) h + z (.) H_{t-1}`. The reverse
//! direction runs on the sequence reversed batch by batch, and its output is reversed back.
//!
//! The original registers `f64` too and then refuses it in `Compute`; so does this kernel. Its products run on the
//! gemm of `teseladb-infer-math` where the original calls MLAS, with the weights as they come: the original's
//! pre-packing of `W` and `R` into MLAS's layout has no counterpart, so the kernel keeps no weight (T280, D-237). The
//! products split over the job's threads, as the original passes its pool to every `ComputeGemm`.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::platform::FloatKernel;

use super::deepcpu::{GateActivation, clip_with_bias};
use super::helpers::{
    ActivationEntry, CommonInputs, Direction, activation_funcs, attr_floats_or_empty, attr_strings,
    calculate_buffer_element_count, calculate_output_step_length, compute_gemm, make_direction,
    reverse_sequence, validate_common_rnn_inputs,
};
use super::simple_rnn::def;
use crate::nn::conv::conv_attributes::{invalid, overflow, signed_dims};
use crate::nn::conv::convolution::shape_of;

/// The kernel of GRU.
struct Gru {
    direction: Direction,
    num_directions: usize,
    activations: Vec<ActivationEntry>,
    clip: f32,
    linear_before_reset: bool,
    hidden_size: i64,
    kernel: FloatKernel,
}

/// The sizes of one run: `seq_length`, `batch_size`, `input_size` and `hidden_size`.
#[derive(Clone, Copy)]
pub(crate) struct Sizes {
    pub(crate) seq: usize,
    pub(crate) batch: usize,
    pub(crate) input: usize,
    pub(crate) hidden: usize,
}

impl Sizes {
    /// The original's `CalculateBufferElementCount` of a buffer of `dims`.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] when a dimension is past `i32` or the count overflows.
    pub(crate) fn count(&self, dims: &[usize]) -> Result<usize, KernelError> {
        let dims = dims
            .iter()
            .map(|&d| i32::try_from(d).map_err(|_| overflow()))
            .collect::<Result<Vec<i32>, _>>()?;
        calculate_buffer_element_count(&dims)
    }
}

/// The original's `UniDirectionalGru`: one direction's weights, bias, initial state and activations.
struct UniDirectionalGru<'a> {
    sizes: Sizes,
    linear_before_reset: bool,
    direction: Direction,
    num_directions: usize,
    /// `[Wb[zrh], Rb[zrh]]` of the direction.
    bias: Option<&'a [f32]>,
    initial_hidden: Option<&'a [f32]>,
    f: GateActivation,
    g: GateActivation,
    clip: f32,
    kernel: FloatKernel,
}

impl UniDirectionalGru<'_> {
    /// The original's `ComputeImpl`: `outputs` gets each step's state (`[seq_length, batch_size, hidden_size]`, in
    /// the input's order) when the node produces `Y`, `final_hidden_state` the last state of each batch.
    fn compute(
        &self,
        parallel: &dyn Parallel,
        inputs: &[f32],
        sequence_lengths: &[i32],
        (w, r): (&[f32], &[f32]),
        outputs: Option<&mut [f32]>,
        final_hidden_state: &mut [f32],
    ) -> Result<(), KernelError> {
        let Sizes { seq, batch, input, hidden } = self.sizes;
        let frame = self.sizes.count(&[batch, hidden])?;
        let (h2, h3) = (2 * hidden, 3 * hidden);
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
        let mut out =
            vec![
                0.0f32;
                if output_sequence { self.sizes.count(&[seq, batch, hidden])? } else { 0 }
            ];

        let max_len = sequence_lengths.iter().copied().max().unwrap_or(0).max(0) as usize;
        let min_len =
            (sequence_lengths.iter().copied().min().unwrap_or(0).max(0) as usize).min(seq);
        let total_rows = max_len * batch;

        // apply weights to all the inputs
        let mut zrh = vec![0.0f32; self.sizes.count(&[h3, total_rows])?];
        compute_gemm(
            parallel,
            self.kernel,
            (total_rows, h3, input),
            (1.0, 0.0),
            &inputs[..total_rows * input],
            w,
            &mut zrh,
            h3,
        )?;

        let add =
            |a: &[f32], b: &[f32]| -> Vec<f32> { a.iter().zip(b).map(|(x, y)| x + y).collect() };
        let bias = self.bias.map(|b| {
            let part = |i: usize| &b[i * hidden..(i + 1) * hidden];
            // Wb[zr] + Rb[zr]; Wb[h] and Rb[h] apart with linear_before_reset, else added
            (
                add(part(0), part(3)),
                add(part(1), part(4)),
                part(2).to_vec(),
                part(5).to_vec(),
                add(part(2), part(5)),
            )
        });
        let (r_zr, r_h) = r.split_at(h2 * hidden);

        let mut prev = vec![0.0f32; frame];
        if let Some(h0) = self.initial_hidden {
            prev.copy_from_slice(h0);
        }
        let mut cur_h = vec![0.0f32; frame];
        let mut linear_output = vec![0.0f32; frame];
        let mut scratch = Vec::with_capacity(hidden);

        for step in 0..max_len {
            let base = step * batch * h3;
            let zrh_step = &mut zrh[base..base + batch * h3];
            // Ht-1 * R[zr] + Xt*(W[zr]^T)
            let zr_rows = (batch, h2, hidden);
            compute_gemm(parallel, self.kernel, zr_rows, (1.0, 1.0), &prev, r_zr, zrh_step, h3)?;

            if self.linear_before_reset {
                // Ht-1 * (Rh^T) + Rbh
                if let Some((_, _, _, rbh, _)) = &bias {
                    for row in linear_output.chunks_mut(hidden) {
                        row.copy_from_slice(rbh);
                    }
                }
                let beta = if bias.is_some() { 1.0 } else { 0.0 };
                compute_gemm(
                    parallel,
                    self.kernel,
                    (batch, hidden, hidden),
                    (1.0, beta),
                    &prev,
                    r_h,
                    &mut linear_output,
                    hidden,
                )?;
            }

            // 1st set of activations: rt, and rt (.) Ht-1 or rt (.) (Ht-1 * (Rh^T) + Rbh)
            for row in 0..batch {
                let p_rt = &mut zrh_step[row * h3 + hidden..row * h3 + h2];
                clip_with_bias(self.clip, bias.as_ref().map(|b| &b.1[..]), p_rt);
                let source = if self.linear_before_reset { &linear_output } else { &prev };
                self.f.reset_gate(
                    &source[row * hidden..(row + 1) * hidden],
                    p_rt,
                    &mut cur_h[row * hidden..(row + 1) * hidden],
                );
            }

            if self.linear_before_reset {
                for (row, h) in zrh_step.chunks_mut(h3).zip(cur_h.chunks(hidden)) {
                    for (o, &v) in row[h2..].iter_mut().zip(h) {
                        *o += v;
                    }
                }
            } else {
                // Xt*(Wh^T) + rt (.) Ht-1 * Rh
                compute_gemm(
                    parallel,
                    self.kernel,
                    (batch, hidden, hidden),
                    (1.0, 1.0),
                    &cur_h,
                    r_h,
                    &mut zrh_step[h2..],
                    h3,
                )?;
            }

            // 2nd set of activations
            let output: &mut [f32] = if output_sequence {
                &mut out[step * frame..(step + 1) * frame]
            } else {
                final_hidden_state
            };
            for row in 0..batch {
                let len = sequence_lengths[row].max(0) as usize;
                let o = &mut output[row * hidden..(row + 1) * hidden];
                if step >= min_len && step >= len {
                    if output_sequence || (step == 0 && len == 0) {
                        o.fill(0.0);
                    }
                    continue;
                }
                let (z_r, p_ht) = zrh_step[row * h3..(row + 1) * h3].split_at_mut(h2);
                let p_zt = &mut z_r[..hidden];
                clip_with_bias(self.clip, bias.as_ref().map(|b| &b.0[..]), p_zt);
                self.f.apply(self.kernel, p_zt, &mut scratch)?;
                let bias_h = bias
                    .as_ref()
                    .map(|b| if self.linear_before_reset { &b.2[..] } else { &b.4[..] });
                clip_with_bias(self.clip, bias_h, p_ht);
                self.g.output_gate(p_ht, p_zt, &prev[row * hidden..(row + 1) * hidden], o);
            }
            prev.copy_from_slice(output);
        }

        if let Some(y) = outputs {
            // copy last output to final_hidden_state
            for (i, &len) in sequence_lengths.iter().enumerate() {
                let dst = &mut final_hidden_state[i * hidden..(i + 1) * hidden];
                if len <= 0 {
                    dst.fill(0.0);
                } else {
                    let src = (len as usize - 1) * frame + i * hidden;
                    dst.copy_from_slice(&out[src..src + hidden]);
                }
            }
            write_direction_output(
                &out,
                y,
                sequence_lengths,
                (self.direction, self.num_directions),
                self.sizes,
            );
        }
        Ok(())
    }
}

/// Writes one direction's `[seq_length, batch_size, hidden_size]` output into `y`, which starts at the direction's
/// first block and spaces the steps `num_directions` blocks apart; the reverse direction's steps are reversed back
/// batch by batch as the original's `ReverseSequence` does.
pub(crate) fn write_direction_output(
    out: &[f32],
    y: &mut [f32],
    sequence_lengths: &[i32],
    (direction, num_directions): (Direction, usize),
    sizes: Sizes,
) {
    let frame = sizes.batch * sizes.hidden;
    let step_length =
        calculate_output_step_length(sizes.batch, sizes.hidden, num_directions, direction);
    if direction == Direction::Reverse {
        reverse_sequence(
            out,
            y,
            sequence_lengths,
            sizes.seq,
            (sizes.batch, sizes.hidden),
            num_directions,
        );
        return;
    }
    for (step, src) in out.chunks(frame).enumerate() {
        let start = step * step_length;
        y[start..start + frame].copy_from_slice(src);
    }
}

impl OpKernel for Gru {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        match x.dtype() {
            DataType::F32 => {}
            DataType::F64 => return Err(invalid("GRU operator does not support double yet")),
            other => {
                return Err(invalid(format!("Invalid data type for GRU operator of {other:?}")));
            }
        }
        let w = ctx.required_input(1)?;
        let r = ctx.required_input(2)?;
        let b = ctx.input(3);
        let sequence_lens = ctx.input(4);
        let initial_h = ctx.input(5);

        let nd = self.num_directions;
        let x_dims = signed_dims(x.shape());
        let lens = sequence_lens.map(Tensor::as_slice::<i32>).transpose()?;
        let lens_dims = sequence_lens.map(|s| signed_dims(s.shape()));
        let b_dims = b.map(|b| signed_dims(b.shape()));
        let h_dims = initial_h.map(|h| signed_dims(h.shape()));
        let common = CommonInputs {
            x: &x_dims,
            w: &signed_dims(w.shape()),
            r: &signed_dims(r.shape()),
            b: b_dims.as_deref(),
            sequence_lens: lens_dims.as_deref().zip(lens),
            initial_h: h_dims.as_deref(),
        };
        validate_common_rnn_inputs(&common, 3, nd as i64, self.hidden_size)?;
        let (seq_length, batch_size) = (x_dims[0], x_dims[1]);
        let y_dims = [seq_length, nd as i64, batch_size, self.hidden_size];
        let y_h_dims = [nd as i64, batch_size, self.hidden_size];
        let produce_y = ctx.output(0, shape_of(&y_dims)?)?.is_some();
        let produce_y_h = ctx.output(1, shape_of(&y_h_dims)?)?.is_some();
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
        let (x_data, w_data, r_data) =
            (x.as_slice::<f32>()?, w.as_slice::<f32>()?, r.as_slice::<f32>()?);
        let b_data = b.map(Tensor::as_slice::<f32>).transpose()?;
        let h0 = initial_h.map(Tensor::as_slice::<f32>).transpose()?;
        let mut y = vec![0.0f32; if produce_y { sizes.seq * nd * frame } else { 0 }];
        let mut y_h = vec![0.0f32; nd * frame];
        let (w_size, r_size, b_size) =
            (3 * sizes.hidden * sizes.input, 3 * sizes.hidden * sizes.hidden, 6 * sizes.hidden);
        for d in 0..nd {
            let direction = match self.direction {
                Direction::Bidirectional if d == 0 => Direction::Forward,
                Direction::Bidirectional => Direction::Reverse,
                other => other,
            };
            let gru = UniDirectionalGru {
                sizes,
                linear_before_reset: self.linear_before_reset,
                direction,
                num_directions: nd,
                bias: b_data.map(|b| &b[d * b_size..(d + 1) * b_size]),
                initial_hidden: h0.map(|h| &h[d * frame..(d + 1) * frame]),
                f: GateActivation::new(&self.activations[2 * d])?,
                g: GateActivation::new(&self.activations[2 * d + 1])?,
                clip: self.clip,
                kernel: self.kernel,
            };
            let outputs = if produce_y { Some(&mut y[d * frame..]) } else { None };
            gru.compute(
                ctx.parallel(),
                x_data,
                lens,
                (&w_data[d * w_size..(d + 1) * w_size], &r_data[d * r_size..(d + 1) * r_size]),
                outputs,
                &mut y_h[d * frame..(d + 1) * frame],
            )?;
        }
        if produce_y {
            ctx.required_output(0, shape_of(&y_dims)?)?.as_mut_slice::<f32>()?.copy_from_slice(&y);
        }
        if produce_y_h {
            let y_h_out = ctx.required_output(1, shape_of(&y_h_dims)?)?;
            y_h_out.as_mut_slice::<f32>()?.copy_from_slice(&y_h);
        }
        Ok(())
    }
}

/// The activations of a GRU or LSTM: the attribute's, or `defaults` once per direction, checked against `count` per
/// direction, with their alphas and betas.
pub(crate) fn read_activations(
    info: &KernelInfo<'_>,
    num_directions: usize,
    defaults: &[&str],
) -> Result<Vec<ActivationEntry>, KernelError> {
    let names = attr_strings(info, "activations")?.filter(|n| !n.is_empty()).unwrap_or_else(|| {
        (0..num_directions).flat_map(|_| defaults.iter().map(|s| (*s).to_string())).collect()
    });
    if names.len() != num_directions * defaults.len() {
        return Err(invalid(format!(
            "the number of activations must be {} per direction",
            defaults.len()
        )));
    }
    activation_funcs(
        &names,
        &attr_floats_or_empty(info, "activation_alpha")?,
        &attr_floats_or_empty(info, "activation_beta")?,
    )
}

/// The attributes GRU and LSTM share: direction, hidden size, clip (greater than zero) and layout 0.
pub(crate) fn common_attributes(
    info: &KernelInfo<'_>,
) -> Result<(Direction, i64, f32), KernelError> {
    let direction =
        make_direction(&String::from_utf8_lossy(info.attr_string_or("direction", b"forward")?))?;
    let hidden_size = info.attr_int("hidden_size")?;
    if hidden_size <= 0 {
        return Err(invalid("hidden_size must be greater than 0"));
    }
    let clip = info.attr_float_or("clip", f32::MAX)?;
    if clip <= 0.0 {
        return Err(invalid("clip must be greater than 0"));
    }
    if info.attr_int_or("layout", 0)? != 0 {
        return Err(invalid(
            "Batchwise recurrent operations (layout == 1) are not supported. If you need support create a github \
             issue with justification.",
        ));
    }
    Ok((direction, hidden_size, clip))
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let (direction, hidden_size, clip) = common_attributes(info)?;
    let num_directions = if direction == Direction::Bidirectional { 2 } else { 1 };
    let activations = read_activations(info, num_directions, &["sigmoid", "tanh"])?;
    Ok(Box::new(Gru {
        direction,
        num_directions,
        activations,
        clip,
        linear_before_reset: info.attr_int_or("linear_before_reset", 0)? != 0,
        hidden_size,
        kernel: crate::cpu::float_kernel(info),
    }))
}

/// The ranges the original registers GRU and LSTM for, on `f32` and `f64`.
pub(crate) const RANGES: [(i64, Option<i64>); 3] = [(7, Some(13)), (14, Some(21)), (22, None)];

/// Registers the kernels of GRU.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for range in RANGES {
        registry.register(def("GRU", range, &[DataType::F32, DataType::F64]), create)?;
    }
    Ok(())
}
