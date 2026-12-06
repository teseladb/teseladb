// Origin: 0d2d498683b40f11c0c232056419c0c294ff8117a13915a3ac31236cede4c52a
// Origin: a2e8da6ffd00cdf58e906ebf85dfb469982474e11a161e033e8f4ea7d22b644a
//! The helpers the three recurrent kernels share (026 T256, FR-117), from the original's `rnn_helpers.h` and
//! `rnn_helpers.cc` of `core/providers/cpu/rnn`: the direction, the buffer sizes, the check of the common inputs,
//! the activations named by the attributes with their alpha and beta, the reversal of a sequence and the product of
//! a block of rows by the transposed weights.
//!
//! The product runs on the gemm of `teseladb-infer-math` where the original calls `math::GemmEx` (MLAS). The
//! original's quantized product (`GemmWeights<uint8_t>`) serves only the contrib operators and is not here; the
//! allocation helpers become vectors of the job's thread.

use teseladb_infer::exec::{KernelError, KernelInfo, Parallel};
use teseladb_infer::model::AttrValue;
use teseladb_infer_math::gemm::{Element as GemmElement, Gemm, Transpose, gemm_batch};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::{QGemm, QuantB, QuantKernel, QuantOperand, ZeroPointB};

use crate::quantization::qmath::{get_quantization_parameter, par_quantize_linear_std};

use crate::nn::conv::conv_attributes::{dims_string, invalid, overflow};

/// The original's `Direction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Forward,
    Reverse,
    Bidirectional,
}

/// The original's `MakeDirection`.
///
/// # Errors
///
/// [`KernelError::Invalid`] for any other name.
pub(crate) fn make_direction(direction: &str) -> Result<Direction, KernelError> {
    match direction {
        "forward" => Ok(Direction::Forward),
        "reverse" => Ok(Direction::Reverse),
        "bidirectional" => Ok(Direction::Bidirectional),
        _ => Err(invalid(format!(
            "Invalid 'direction' argument of '{direction}'. Must be one of 'forward', 'reverse', or \
             'bidirectional'."
        ))),
    }
}

/// The original's `CalculateBufferElementCount`: the product of the dimensions, checked as its `SafeInt` checks it.
///
/// # Errors
///
/// [`KernelError::Invalid`] when the product overflows (or a dimension is negative).
pub(crate) fn calculate_buffer_element_count(dimensions: &[i32]) -> Result<usize, KernelError> {
    dimensions.iter().try_fold(1usize, |count, &dimension| {
        usize::try_from(dimension).ok().and_then(|d| count.checked_mul(d)).ok_or_else(overflow)
    })
}

/// The original's `CalculateOutputStepLength`: the elements between two steps of the output of one direction.
pub(crate) fn calculate_output_step_length(
    batch_size: usize,
    hidden_size: usize,
    num_directions: usize,
    direction: Direction,
) -> usize {
    let length = batch_size * hidden_size;
    if direction == Direction::Forward && num_directions == 2 { length * 2 } else { length }
}

/// The inputs `ValidateCommonRnnInputs` checks: shapes, and the lengths of `sequence_lens`.
pub(crate) struct CommonInputs<'a> {
    pub(crate) x: &'a [i64],
    pub(crate) w: &'a [i64],
    pub(crate) r: &'a [i64],
    pub(crate) b: Option<&'a [i64]>,
    pub(crate) sequence_lens: Option<(&'a [i64], &'a [i32])>,
    pub(crate) initial_h: Option<&'a [i64]>,
}

/// The original's `ValidateCommonRnnInputs` (standard layout): `multiplier` is the number of gates.
///
/// # Errors
///
/// [`KernelError::Invalid`] with the original's reason.
pub(crate) fn validate_common_rnn_inputs(
    inputs: &CommonInputs<'_>,
    multiplier: i64,
    num_directions: i64,
    hidden_size: i64,
) -> Result<(), KernelError> {
    validate_rnn_inputs_of_layout(inputs, multiplier, (num_directions, hidden_size), false)
}

/// The original's `ValidateCommonRnnInputs` of either layout: with `weights_transposed` (the quantized operators'),
/// `W` is `{directions, input_size, gates}` and `R` `{directions, hidden_size, gates}`, the last two dimensions of the
/// standard layout swapped.
///
/// # Errors
///
/// [`KernelError::Invalid`] with the original's reason.
pub(crate) fn validate_rnn_inputs_of_layout(
    inputs: &CommonInputs<'_>,
    multiplier: i64,
    (num_directions, hidden_size): (i64, i64),
    weights_transposed: bool,
) -> Result<(), KernelError> {
    let x = inputs.x;
    if x.len() != 3 {
        return Err(invalid(format!(
            "Input X must have 3 dimensions only. Actual:{}",
            dims_string(x)
        )));
    }
    let (seq_length, batch_size, input_size) = (x[0], x[1], x[2]);
    let gate_dim = hidden_size * multiplier;
    // The gate dimension and the input or hidden one, in the order of the layout.
    let order = |inner: i64| if weights_transposed { (inner, gate_dim) } else { (gate_dim, inner) };
    let w = inputs.w;
    let (w1, w2) = order(input_size);
    if w.len() != 3 || w[0] != num_directions || w[1] != w1 || w[2] != w2 {
        return Err(invalid(format!(
            "Input W must have shape {{{num_directions},{w1},{w2}}}. Actual:{}",
            dims_string(w)
        )));
    }
    let r = inputs.r;
    let (r1, r2) = order(hidden_size);
    if r.len() != 3 || r[0] != num_directions || r[1] != r1 || r[2] != r2 {
        return Err(invalid(format!(
            "Input R must have shape {{{num_directions},{r1},{r2}}}. Actual:{}",
            dims_string(r)
        )));
    }
    if let Some(b) = inputs.b
        && (b.len() != 2 || b[0] != num_directions || b[1] != 2 * multiplier * hidden_size)
    {
        return Err(invalid(format!(
            "Input B must have shape {{{num_directions},{}*{hidden_size}}}. Actual:{}",
            2 * multiplier,
            dims_string(b)
        )));
    }
    if let Some((shape, lengths)) = inputs.sequence_lens {
        validate_sequence_lens(shape, lengths, seq_length, batch_size)?;
    }
    if let Some(h) = inputs.initial_h
        && (h.len() != 3 || h[0] != num_directions || h[1] != batch_size || h[2] != hidden_size)
    {
        return Err(invalid(format!(
            "Input initial_h must have shape {{{num_directions},{batch_size},{hidden_size}}}. Actual:{}",
            dims_string(h)
        )));
    }
    Ok(())
}

/// The check of `sequence_lens` of `ValidateCommonRnnInputs`: one length per batch, each from 0 to `seq_length`.
fn validate_sequence_lens(
    shape: &[i64],
    lengths: &[i32],
    seq_length: i64,
    batch_size: i64,
) -> Result<(), KernelError> {
    if shape.len() != 1 || shape[0] != batch_size {
        return Err(invalid(format!(
            "Input sequence_lens must have shape {{{batch_size}}}. Actual:{}",
            dims_string(shape)
        )));
    }
    if lengths.iter().any(|&len| len < 0 || i64::from(len) > seq_length) {
        return Err(invalid(format!(
            "Invalid value/s in sequence_lens. All values must be >= 0 and <= seq_length. \
             seq_length={seq_length}"
        )));
    }
    Ok(())
}

/// One activation of the attributes, the original's `ActivationFuncs::Entry`: the name in lower case with its alpha
/// and beta.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActivationEntry {
    pub(crate) name: String,
    pub(crate) alpha: f32,
    pub(crate) beta: f32,
}

/// The original's `NameToArgUsageMap`: whether the activation takes an alpha and a beta.
fn arg_usage(name: &str) -> Option<(bool, bool)> {
    Some(match name {
        "affine" | "scaledtanh" | "hardsigmoid" => (true, true),
        "leakyrelu" | "thresholdedrelu" | "elu" => (true, false),
        "relu" | "tanh" | "sigmoid" | "softsign" | "softplus" => (false, false),
        _ => return None,
    })
}

/// The original's `NameToArgDefaultsMap`.
fn arg_defaults(name: &str) -> (f32, f32) {
    match name {
        "leakyrelu" => (0.01, 0.0),
        "hardsigmoid" => (0.2, 0.5),
        "elu" => (1.0, 0.0),
        _ => (0.0, 0.0),
    }
}

/// The original's `ActivationFuncs` constructor: each activation takes, in order, the alphas and betas it needs from
/// the attributes, or its defaults once they run out.
///
/// # Errors
///
/// [`KernelError::Invalid`] for an activation the original does not know.
pub(crate) fn activation_funcs(
    funcs: &[String],
    alphas: &[f32],
    betas: &[f32],
) -> Result<Vec<ActivationEntry>, KernelError> {
    let mut alphas = alphas.iter();
    let mut betas = betas.iter();
    funcs
        .iter()
        .map(|func| {
            let name = func.to_ascii_lowercase();
            let Some((needs_alpha, needs_beta)) = arg_usage(&name) else {
                return Err(invalid(format!(
                    "Expecting activation to be one of Affine, Relu, LeakyRelu, ThresholdedRelu, Tanh, \
                     ScaledTanh, Sigmoid, HardSigmoid, Elu, Softsign, Softplus. Got {func}"
                )));
            };
            let (default_alpha, default_beta) = arg_defaults(&name);
            let alpha = if needs_alpha { alphas.next().copied().unwrap_or(default_alpha) } else { 0.0 };
            let beta = if needs_beta { betas.next().copied().unwrap_or(default_beta) } else { 0.0 };
            Ok(ActivationEntry { name, alpha, beta })
        })
        .collect()
}

/// The strings of attribute `name`, `None` when the node does not have it.
///
/// # Errors
///
/// [`KernelError::Invalid`] for an attribute of another type or a string that is not UTF-8.
pub(crate) fn attr_strings(
    info: &KernelInfo<'_>,
    name: &str,
) -> Result<Option<Vec<String>>, KernelError> {
    match info.attribute(name) {
        None => Ok(None),
        Some(AttrValue::Strings(values)) => values
            .iter()
            .map(|v| {
                String::from_utf8(v.clone())
                    .map_err(|_| invalid(format!("attribute '{name}' is not UTF-8")))
            })
            .collect::<Result<Vec<String>, KernelError>>()
            .map(Some),
        Some(_) => Err(invalid(format!("attribute '{name}' is not a list of strings"))),
    }
}

/// The floats of attribute `name`, empty when the node does not have it (`GetAttrsOrDefault`).
///
/// # Errors
///
/// [`KernelError::Invalid`] for an attribute of another type.
pub(crate) fn attr_floats_or_empty(
    info: &KernelInfo<'_>,
    name: &str,
) -> Result<Vec<f32>, KernelError> {
    match info.attribute(name) {
        None => Ok(Vec::new()),
        Some(AttrValue::Floats(values)) => Ok(values.clone()),
        Some(_) => Err(invalid(format!("attribute '{name}' is not a list of floats"))),
    }
}

/// The original's `ReverseSequence`: each batch's first `sequence_lengths[i]` steps of `inputs` (laid out as
/// `[max_sequence_length, batch_size, input_size]`) written in reverse order, the steps after them in order, into
/// `inputs_reverse`, whose steps are `num_directions` blocks apart.
pub(crate) fn reverse_sequence<T: Copy>(
    inputs: &[T],
    inputs_reverse: &mut [T],
    sequence_lengths: &[i32],
    max_sequence_length: usize,
    (batch_size, input_size): (usize, usize),
    num_directions: usize,
) {
    for (i, &seq_len) in sequence_lengths.iter().enumerate().take(batch_size) {
        let seq_len = seq_len as usize;
        for j in 0..max_sequence_length {
            let src = j * batch_size * input_size + i * input_size;
            let target_step = if j < seq_len { seq_len - j - 1 } else { j };
            let dest = num_directions * target_step * batch_size * input_size + i * input_size;
            inputs_reverse[dest..dest + input_size].copy_from_slice(&inputs[src..src + input_size]);
        }
    }
}

/// The original's `ComputeGemm` with unpacked weights: `C = alpha · A · B^T + beta · C`, with `A` of `m × k`,
/// `B` the weights of `n × k` and `C` of `m × n` with leading dimension `ldc`, split over the threads of `parallel` as
/// the original's `GemmEx` passes its pool to `MlasGemm` (`rnn_helpers.cc:216-250`).
///
/// # Errors
///
/// [`KernelError::Invalid`] when a slice is shorter than its matrix (the original's `ORT_ENFORCE`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_gemm<T: GemmElement + Send + Sync>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    (m, n, k): (usize, usize, usize),
    (alpha, beta): (T, T),
    a: &[T],
    weights: &[T],
    c: &mut [T],
    ldc: usize,
) -> Result<(), KernelError> {
    let product = Gemm {
        trans_a: Transpose::No,
        trans_b: Transpose::Yes,
        m,
        n,
        k,
        alpha,
        a,
        lda: k,
        b: weights,
        ldb: k,
        beta,
    };
    gemm_batch(parallel, kernel, &[product], vec![c], ldc).map_err(|e| invalid(e.to_string()))
}

/// Quantized weights of `k × n` (the original's `GemmWeights<uint8_t>` with its `QuantizationParameter`): as stored or
/// packed for `kernel`, with one scale or one per column and the zero point of the whole matrix.
#[derive(Clone, Copy)]
pub(crate) struct QuantWeights<'a> {
    pub(crate) b: QuantB<'a>,
    pub(crate) kernel: QuantKernel,
    pub(crate) scales: &'a [f32],
    pub(crate) zero_point: u8,
}

/// The original's `ComputeGemm` with quantized weights: `A` quantized to `u8` over its range with zero, the product
/// `(A - za) · (B - zb)` scaled by A's scale times B's, written into `C` (`beta` 0) or added to it (`beta` 1).
///
/// # Errors
///
/// [`KernelError::Invalid`] for another `beta` or a slice shorter than its matrix.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_quant_gemm(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    (m, n, k): (usize, usize, usize),
    beta: f32,
    a: &[f32],
    weights: &QuantWeights<'_>,
    c: &mut [f32],
    ldc: usize,
) -> Result<(), KernelError> {
    if beta != 0.0 && beta != 1.0 {
        return Err(invalid(
            "Quantized GEMM only support alpha equal to 1.0f and beta equal to 0.0f or 1.0f",
        ));
    }
    let accumulate = beta == 1.0;
    let a = a.get(..m * k).ok_or_else(|| invalid("the matrix A of the product is too short"))?;
    let (a_scale, a_zero_point) = get_quantization_parameter::<u8>(parallel, kernel, a);
    let mut quantized_a = vec![0u8; a.len()];
    par_quantize_linear_std(parallel, kernel, a, &mut quantized_a, a_scale, a_zero_point)
        .map_err(|e| invalid(format!("{e:?}")))?;
    let scales: Vec<f32> = weights.scales.iter().map(|&s| a_scale * s).collect();
    let mut sums = vec![0i32; m * n];
    QGemm {
        m,
        n,
        k,
        a: QuantOperand { data: &quantized_a, ld: k, signed: false },
        zero_point_a: a_zero_point,
        b: weights.b,
        zero_point_b: ZeroPointB::Tensor(weights.zero_point),
    }
    .run(weights.kernel, &mut sums, n)
    .map_err(|e| invalid(e.to_string()))?;
    if c.len() < m.saturating_sub(1) * ldc + n || (scales.len() > 1 && scales.len() < n) {
        return Err(invalid("the matrix C of the product is too short"));
    }
    for (r, row) in sums.chunks_exact(n.max(1)).enumerate().take(m) {
        let out = &mut c[r * ldc..r * ldc + n];
        for (col, (o, &sum)) in out.iter_mut().zip(row).enumerate() {
            let scale = if scales.len() == 1 { scales[0] } else { scales[col] };
            let value = scale * sum as f32;
            *o = if accumulate { *o + value } else { value };
        }
    }
    Ok(())
}
