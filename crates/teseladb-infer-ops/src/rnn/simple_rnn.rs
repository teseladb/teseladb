// Origin: f8e1e8c865ab56345d876b76d429ff59ea0c838d3ff421ef4e28998962457936
// Origin: 7ba44e198d60b6a0ecbfb8e0a7aa47689051972351368453f237b2d9387b9e65
//! RNN on `f32` (026 T256, FR-117), from the original's `RNN<float>` (`rnn.cc` and `rnn.h` of
//! `core/providers/cpu/rnn`): per direction, `X · W^T + Wb + Rb` for the whole sequence, then step by step
//! `H_t = f(clip(X_t · W^T + H_{t-1} · R^T + Wb + Rb))`, the steps past a batch's length keeping its previous state
//! and the frames past it cleared at the end.
//!
//! The original adds the rows with Eigen; here they are plain loops (D-237). The products run on the gemm of
//! `teseladb-infer-math` where the original calls `math::Gemm` (MLAS), split over the job's threads as the original
//! passes its pool (`rnn.cc:225-272`, T280).

use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::platform::FloatKernel;

use super::activation::{Functor, by_name};
use super::helpers::{
    ActivationEntry, CommonInputs, activation_funcs, attr_floats_or_empty, attr_strings,
    compute_gemm, validate_common_rnn_inputs,
};
use crate::nn::conv::conv_attributes::{invalid, signed_dims};
use crate::nn::conv::convolution::shape_of;

/// The activations the original's RNN accepts.
const ALLOWED_ACTIVATIONS: [&str; 11] = [
    "Relu",
    "Tanh",
    "Sigmoid",
    "Affine",
    "LeakyRelu",
    "ThresholdedRelu",
    "ScaledTanh",
    "HardSigmoid",
    "Elu",
    "Softsign",
    "Softplus",
];

/// The kernel of RNN.
struct Rnn {
    activations: Vec<String>,
    activation_funcs: Vec<ActivationEntry>,
    clip: f32,
    direction: String,
    hidden_size: i64,
    kernel: FloatKernel,
}

/// The original's `Clip`: no clip for a negative bound.
fn clip_value(x: f32, clip: f32) -> f32 {
    if clip < 0.0 {
        return x;
    }
    // std::max(std::min(x, clip), -clip)
    let m = if clip < x { clip } else { x };
    if m < -clip { -clip } else { m }
}

/// The original's `ApplyActivationToBatches`: the activation of each valid row of the frame, the previous state (or
/// zero) for a row past its batch's length.
fn apply_activation_to_batches(
    sequence_lens: Option<&[i32]>,
    h_prev: Option<&[f32]>,
    frame: &mut [f32],
    time_step: i64,
    (hidden_size, entry, clip): (usize, &ActivationEntry, f32),
    activation_func: Functor,
) {
    for (batch, row) in frame.chunks_mut(hidden_size).enumerate() {
        let valid = sequence_lens.is_none_or(|lens| time_step < i64::from(lens[batch]));
        for (feature, y) in row.iter_mut().enumerate() {
            *y = if valid {
                activation_func(clip_value(*y, clip), entry.alpha, entry.beta)
            } else {
                h_prev.map_or(0.0, |h| h[batch * hidden_size + feature])
            };
        }
    }
}

impl OpKernel for Rnn {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let w = ctx.required_input(1)?;
        let r = ctx.required_input(2)?;
        let b = ctx.input(3);
        let sequence_lens = ctx.input(4);
        let initial_h = ctx.input(5);

        let num_directions: i64 = if self.direction == "bidirectional" { 2 } else { 1 };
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
        validate_common_rnn_inputs(&common, 1, num_directions, self.hidden_size)?;
        let (seq_length, batch_size, input_size) = (x_dims[0], x_dims[1], x_dims[2]);
        let hidden_size = self.hidden_size;

        let y_dims = [seq_length, num_directions, batch_size, hidden_size];
        let y_h_dims = [num_directions, batch_size, hidden_size];
        // The outputs the node has are created, of zeros, before the early return below.
        ctx.output(0, shape_of(&y_dims)?)?;
        ctx.output(1, shape_of(&y_h_dims)?)?;

        // Outputs are zero when the longest sequence is empty: as created.
        if lens.is_some_and(|l| !l.is_empty() && l.iter().max() == Some(&0)) {
            return Ok(());
        }

        let (seq, batch, input, hidden) =
            (seq_length as usize, batch_size as usize, input_size as usize, hidden_size as usize);
        let nd = num_directions as usize;
        let frame = batch * hidden;
        let mut y_buffer = vec![0.0f32; seq * nd * frame];
        let mut y_h_buffer = vec![0.0f32; nd * frame];
        let mut x_matmul_w = vec![0.0f32; seq * frame];
        let x_data = x.as_slice::<f32>()?;
        let w_data = w.as_slice::<f32>()?;
        let r_data = r.as_slice::<f32>()?;
        let b_data = b.map(Tensor::as_slice::<f32>).transpose()?;
        let h0 = initial_h.map(Tensor::as_slice::<f32>).transpose()?;

        for direction in 0..nd {
            let activation_func = by_name(&self.activations[direction], "Tanh");
            let entry = &self.activation_funcs[direction];
            let is_reverse = self.direction == "reverse" || direction == 1;

            // Wb + Rb on every row, or zeros
            match b_data {
                Some(bias) => {
                    let wb = &bias[direction * 2 * hidden..direction * 2 * hidden + hidden];
                    let rb = &bias[direction * 2 * hidden + hidden..(direction + 1) * 2 * hidden];
                    for row in x_matmul_w.chunks_mut(hidden) {
                        for ((v, &a), &c) in row.iter_mut().zip(wb).zip(rb) {
                            *v = a + c;
                        }
                    }
                }
                None => x_matmul_w.fill(0.0),
            }
            // X * W[direction]^t + B
            let w_dir = &w_data[direction * hidden * input..(direction + 1) * hidden * input];
            compute_gemm(
                ctx.parallel(),
                self.kernel,
                (seq * batch, hidden, input),
                (1.0, 1.0),
                x_data,
                w_dir,
                &mut x_matmul_w,
                hidden,
            )?;

            let r_dir = &r_data[direction * hidden * hidden..(direction + 1) * hidden * hidden];
            for t in 0..seq {
                let time_step = if is_reverse { seq - t - 1 } else { t };
                let offset = (time_step * nd + direction) * frame;
                // H_t_1, copied out of the output buffer it shares
                let h_prev: Option<Vec<f32>> = if t == 0 {
                    h0.map(|h| h[direction * frame..(direction + 1) * frame].to_vec())
                } else {
                    let prev = if is_reverse { offset + nd * frame } else { offset - nd * frame };
                    Some(y_buffer[prev..prev + frame].to_vec())
                };
                let current = &mut y_buffer[offset..offset + frame];
                match &h_prev {
                    // H_t_1 * R[direction]^t
                    Some(h) => compute_gemm(
                        ctx.parallel(),
                        self.kernel,
                        (batch, hidden, hidden),
                        (1.0, 0.0),
                        h,
                        r_dir,
                        current,
                        hidden,
                    )?,
                    None => current.fill(0.0),
                }
                // X[time_step] * W^t + H_t_1 * R^t
                for (v, &a) in
                    current.iter_mut().zip(&x_matmul_w[time_step * frame..(time_step + 1) * frame])
                {
                    *v += a;
                }
                apply_activation_to_batches(
                    lens,
                    h_prev.as_deref(),
                    current,
                    time_step as i64,
                    (hidden, entry, self.clip),
                    activation_func,
                );
            }
            assign_y_h(
                &y_buffer,
                &mut y_h_buffer,
                lens,
                (nd, direction, is_reverse),
                (batch, seq, hidden),
            );
        }

        // Now the full sequence is completed. Set missing frames to zero.
        if let Some(lens) = lens {
            for direction in 0..nd {
                for (batch_index, &len) in lens.iter().enumerate() {
                    for step in (len as usize)..seq {
                        let offset = (step * nd + direction) * frame + batch_index * hidden;
                        y_buffer[offset..offset + hidden].fill(0.0);
                    }
                }
            }
        }

        if let Some(y) = ctx.output(0, shape_of(&y_dims)?)? {
            y.as_mut_slice::<f32>()?.copy_from_slice(&y_buffer);
        }
        if let Some(y_h) = ctx.output(1, shape_of(&y_h_dims)?)? {
            y_h.as_mut_slice::<f32>()?.copy_from_slice(&y_h_buffer);
        }
        Ok(())
    }
}

/// The original's `Assign_Y_h`: the last valid frame of each batch, zero for an empty sequence.
fn assign_y_h(
    y_buffer: &[f32],
    y_h: &mut [f32],
    lens: Option<&[i32]>,
    (num_directions, direction, is_reverse): (usize, usize, bool),
    (batch_size, seq_length, hidden_size): (usize, usize, usize),
) {
    let frame = batch_size * hidden_size;
    if seq_length == 0 {
        y_h[direction * frame..(direction + 1) * frame].fill(0.0);
        return;
    }
    for batch in 0..batch_size {
        let dst = direction * frame + batch * hidden_size;
        let len = lens.map(|l| l[batch]);
        if len == Some(0) {
            y_h[dst..dst + hidden_size].fill(0.0);
            continue;
        }
        let last_time_step = match (is_reverse, len) {
            (true, _) => 0,
            (false, Some(len)) => len as usize - 1,
            (false, None) => seq_length - 1,
        };
        let src = last_time_step * num_directions * frame + direction * frame + batch * hidden_size;
        y_h[dst..dst + hidden_size].copy_from_slice(&y_buffer[src..src + hidden_size]);
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let clip = info.attr_float_or("clip", -1.0)?;
    let layout = info.attr_int_or("layout", 0)?;
    let direction =
        String::from_utf8_lossy(info.attr_string_or("direction", b"forward")?).into_owned();
    if !["forward", "reverse", "bidirectional"].contains(&direction.as_str()) {
        return Err(invalid(format!("RNN op: invalid direction '{direction}'")));
    }
    let num_directions = if direction == "bidirectional" { 2 } else { 1 };
    let activation_alpha = attr_floats_or_empty(info, "activation_alpha")?;
    let activation_beta = attr_floats_or_empty(info, "activation_beta")?;
    // The schema's default activations are {"Tanh", "Tanh"}.
    let mut activations = attr_strings(info, "activations")?
        .unwrap_or_else(|| vec!["Tanh".to_string(), "Tanh".to_string()]);
    let hidden_size = info.attr_int("hidden_size")?;
    // The original's constructor enforces a positive `hidden_size`.
    if hidden_size <= 0 {
        return Err(invalid("RNN op: hidden_size must be greater than 0"));
    }
    if activations.len() == 2 && num_directions == 1 {
        // ONNX RNN default activations are {"Tanh", "Tanh"}; in this case, take the first.
        activations.truncate(1);
    }
    if activations.len() != num_directions {
        return Err(invalid("RNN op: the number of activations must be the number of directions"));
    }
    if let Some(bad) = activations.iter().find(|a| !ALLOWED_ACTIVATIONS.contains(&a.as_str())) {
        return Err(invalid(format!("RNN op: Invalid activation attribute - {bad}")));
    }
    let activation_funcs = activation_funcs(&activations, &activation_alpha, &activation_beta)?;
    if layout != 0 {
        return Err(invalid(
            "Batchwise recurrent operations (layout == 1) are not supported. If you need support create a github \
             issue with justification.",
        ));
    }
    Ok(Box::new(Rnn {
        activations,
        activation_funcs,
        clip,
        direction,
        hidden_size,
        kernel: crate::cpu::float_kernel(info),
    }))
}

/// The ranges the original registers RNN for, on `f32`.
const RANGES: [(i64, Option<i64>); 3] = [(7, Some(13)), (14, Some(21)), (22, None)];

/// The definition of a recurrent kernel for `types` over `range`, with `T1` the lengths' `i32`.
pub(crate) fn def(op: &'static str, range: (i64, Option<i64>), types: &[DataType]) -> KernelDef {
    let builder = KernelDef::builder(op);
    let builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    builder.type_constraint("T", types).type_constraint("T1", &[DataType::I32]).build()
}

/// Registers the kernels of RNN.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for range in RANGES {
        registry.register(def("RNN", range, &[DataType::F32]), create)?;
    }
    Ok(())
}
