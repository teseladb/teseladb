// Origin: 0e7fc10efad6cc0f00ef2eb3ef7047a42047178a51614b74780b042acd6e0de1
//! QEmbedLayerNormalization (026 T266, FR-117), from the original's kernel on the CPU (`qembed_layer_norm.cc`): the
//! EmbedLayerNormalization of `encoder::embed_layer_norm` (its checks, its normalization and its mask index) over
//! embeddings, gamma and beta of 8 bits, each dequantized with its scale and zero point (`(v - zero point) · scale`)
//! as the token reads it. The zero point of the word embedding says whether all of them are `u8` or `i8`. The
//! original registers the kernel for float alone.

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, Tensor, TensorShape};

use super::common::{first, invalid, is_scalar_or_1_element_vector};
use crate::contrib::encoder::embed_layer_norm::{
    DEFAULT_EPSILON, check_inputs, mask_index, normalize, row,
};
use crate::quantization::common::bytes;

const IN_INPUT_IDS: usize = 0;
const IN_SEGMENT_IDS: usize = 1;
const IN_WORD: usize = 2;
const IN_POSITION: usize = 3;
const IN_SEGMENT: usize = 4;
const IN_GAMMA: usize = 5;
const IN_BETA: usize = 6;
const IN_MASK: usize = 7;
/// The first scale; the zero points follow the five scales.
const IN_FIRST_SCALE: usize = 8;
const SCALES: usize = 5;
/// The output of the mask index.
const MASK_INDEX: usize = 1;

/// The kernel: its epsilon.
struct QEmbedLayerNorm {
    epsilon: f32,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let epsilon = info.attr_float_or("epsilon", DEFAULT_EPSILON)?;
    if epsilon < 0.0 {
        return Err(invalid(format!("epsilon {epsilon} is negative")));
    }
    Ok(Box::new(QEmbedLayerNorm { epsilon }))
}

/// The names of the quantized inputs, in the order of their scales and zero points.
const NAMES: [&str; SCALES] =
    ["Word embedding", "Position embedding", "Segment embedding", "Gamma", "Beta"];

/// The original's `CheckQuantizedInputs`: whether the inputs are `i8`, from the word embedding's zero point.
fn check_quantized_inputs(ctx: &KernelContext<'_>) -> Result<bool, KernelError> {
    let has_segment = ctx.input(IN_SEGMENT_IDS).is_some();
    // The original's check of 1.31.1: the four segment inputs come all together or not at all.
    let segment_inputs = [IN_SEGMENT, IN_FIRST_SCALE + 2, IN_FIRST_SCALE + SCALES + 2];
    if segment_inputs.iter().any(|&i| ctx.input(i).is_some() != has_segment) {
        return Err(invalid(
            "segment_ids, segment_embedding, segment_embedding_scale, and segment_embedding_zero_point must either \
             all be provided or all be omitted",
        ));
    }
    let signed = ctx.required_input(IN_FIRST_SCALE + SCALES)?.dtype() == DataType::I8;
    let word_scale = ctx.required_input(IN_FIRST_SCALE)?;
    if !is_scalar_or_1_element_vector(word_scale) {
        return Err(invalid("Word embedding scale must be a scalar or 1D tensor of size 1"));
    }
    // The original's test of every other parameter: not a scalar, and of the type that `signed` names.
    let wrong =
        |t: &Tensor<'_>| !is_scalar_or_1_element_vector(t) && (t.dtype() == DataType::I8) == signed;
    for (kind, first_index) in [("scale", IN_FIRST_SCALE), ("zero point", IN_FIRST_SCALE + SCALES)]
    {
        for (i, name) in NAMES.iter().enumerate() {
            let index = first_index + i;
            if index == IN_FIRST_SCALE || (i == 2 && !has_segment) {
                continue;
            }
            if wrong(ctx.required_input(index)?) {
                return Err(invalid(format!(
                    "{name} {kind} must be a scalar or 1D tensor of size 1"
                )));
            }
        }
    }
    Ok(signed)
}

/// An input of 8 bits with its scale and zero point.
struct Quantized<'a> {
    data: std::borrow::Cow<'a, [u8]>,
    scale: f32,
    zero_point: i32,
    signed: bool,
    /// The rows of an embedding, its first dimension.
    rows: usize,
}

impl Quantized<'_> {
    /// The value at `i`, dequantized.
    fn value(&self, i: usize) -> f32 {
        let byte = self.data[i];
        let v = if self.signed { i32::from(byte as i8) } else { i32::from(byte) };
        (v - self.zero_point) as f32 * self.scale
    }
}

/// The input at `index` with the scale and zero point of position `slot` (0 for the word embedding).
fn quantized<'a>(
    ctx: &KernelContext<'a>,
    index: usize,
    slot: usize,
    signed: bool,
) -> Result<Quantized<'a>, KernelError> {
    let zero_point = bytes(ctx.required_input(IN_FIRST_SCALE + SCALES + slot)?)?[0];
    let input = ctx.required_input(index)?;
    Ok(Quantized {
        data: bytes(input)?,
        rows: input.shape().dims().first().copied().unwrap_or(0),
        scale: first::<f32>(ctx.required_input(IN_FIRST_SCALE + slot)?)?,
        zero_point: if signed { i32::from(zero_point as i8) } else { i32::from(zero_point) },
        signed,
    })
}

impl OpKernel for QEmbedLayerNorm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        check_inputs(ctx, true)?;
        let signed = check_quantized_inputs(ctx)?;
        let ids = ctx.required_input(IN_INPUT_IDS)?;
        let (batch_size, sequence_length) = (ids.shape().dims()[0], ids.shape().dims()[1]);
        let input_ids = ids.as_slice::<i32>()?;
        let segment_ids = ctx.input(IN_SEGMENT_IDS).map(Tensor::as_slice::<i32>).transpose()?;
        let hidden_size = ctx.required_input(IN_WORD)?.shape().dims()[1];
        let word = quantized(ctx, IN_WORD, 0, signed)?;
        let position = quantized(ctx, IN_POSITION, 1, signed)?;
        let segment =
            segment_ids.is_some().then(|| quantized(ctx, IN_SEGMENT, 2, signed)).transpose()?;
        let gamma = quantized(ctx, IN_GAMMA, 3, signed)?;
        let beta = quantized(ctx, IN_BETA, 4, signed)?;
        let gamma: Vec<f32> = (0..hidden_size).map(|i| gamma.value(i)).collect();
        let beta: Vec<f32> = (0..hidden_size).map(|i| beta.value(i)).collect();
        let mask = ctx.input(IN_MASK).map(Tensor::as_slice::<i32>).transpose()?;
        let output_shape = TensorShape::new(&[batch_size, sequence_length, hidden_size])
            .map_err(|e| invalid(e.to_string()))?;
        let output = ctx.required_output(0, output_shape)?.as_mut_slice::<f32>()?;
        let out_of_range = || invalid("input index out of range");
        for index in 0..batch_size * sequence_length {
            let word_row = row(input_ids[index], word.rows).ok_or_else(out_of_range)?;
            let position_row = i32::try_from(index % sequence_length)
                .ok()
                .and_then(|p| row(p, position.rows))
                .ok_or_else(out_of_range)?;
            let segment_row = match (segment_ids, &segment) {
                (Some(ids), Some(table)) => {
                    Some(row(ids[index], table.rows).ok_or_else(out_of_range)?)
                }
                _ => None,
            };
            let y = &mut output[index * hidden_size..(index + 1) * hidden_size];
            let mut total = 0.0f32;
            for (i, v) in y.iter_mut().enumerate() {
                let mut subtotal = word.value(word_row * hidden_size + i)
                    + position.value(position_row * hidden_size + i);
                if let (Some(s), Some(table)) = (segment_row, &segment) {
                    subtotal += table.value(s * hidden_size + i);
                }
                *v = subtotal;
                total += subtotal;
            }
            if hidden_size > 0 {
                normalize(y, total, self.epsilon, &gamma, &beta);
            }
        }
        let mask_shape = TensorShape::new(&[batch_size]).map_err(|e| invalid(e.to_string()))?;
        if let Some(out) = ctx.output(MASK_INDEX, mask_shape)? {
            out.as_mut_slice::<i32>()?.copy_from_slice(&mask_index(
                mask,
                batch_size,
                sequence_length,
            ));
        }
        Ok(())
    }
}
