// Origin: 6c759a15c14dd158ebb34eb2d9eaed5d22396efcf4bb52c94f59bd6cbef4a664
// Origin: b4bfcd3b7b3215f23e1d0276dae2057a681886a02aa2ff419fea089fc7d0c36d
// Origin: 124a6c22b1fff30d062ce1bee438e20cfcd0c40e10789a2e4b50c168f38a8cb0
//! MRotaryEmbedding (026 T262, FR-117), from the original's kernel on the CPU
//! (`contrib_ops/cpu/bert/mrotary_embedding` and its checks in `mrotary_embedding_helper`): RotaryEmbedding with three
//! streams of positions (T, H and W, `position_ids` of shape 3, batch, sequence). Each column of the half rotary
//! dimension takes its cosine and sine, times `scale`, from the row of the stream that owns it: in contiguous
//! sections of `mrope_section` sizes (layout 0), or T everywhere with H and W every third column (layout 1). A
//! position outside the caches fails the node.
//!
//! The kernel is that of float; the original's 16-bit one stays out with its type.

use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::func;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::CONTRIB_VERSION;
use super::rotary_embedding::int_attr;
use crate::llm::rotary_embedding_int32_utils::{mul_int32, mul_offset, narrow};

/// The number of position streams: T, H and W.
const STREAMS: usize = 3;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// How the three streams share the columns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MRopeLayout {
    /// Contiguous sections: T, then H, then W.
    Sectioned,
    /// T everywhere, then H and W every third column.
    Interleaved,
}

/// The original's `MRotaryParameters`.
#[derive(Clone, Copy, Debug)]
struct MRotaryParameters {
    batch_size: usize,
    sequence_length: usize,
    head_size: usize,
    rotary_embedding_dim: usize,
    num_heads: usize,
    max_sequence_length: usize,
    head_stride: usize,
    seq_stride: usize,
    batch_stride: usize,
    mrope_section: [usize; STREAMS],
    mrope_layout: MRopeLayout,
}

/// The original's `ComputeDimAssignments`: the stream of each column of the half rotary dimension.
fn dim_assignments(section: &[usize; STREAMS], layout: MRopeLayout, half: usize) -> Vec<usize> {
    let mut assignment = vec![0; half];
    match layout {
        MRopeLayout::Sectioned => {
            // The checks of the inputs make the sections add up to `half`: they fill it exactly.
            let mut pos = 0;
            for (stream, &size) in section.iter().enumerate() {
                assignment[pos..pos + size].fill(stream);
                pos += size;
            }
        }
        MRopeLayout::Interleaved => {
            for (stream, &size) in section.iter().enumerate().skip(1) {
                let length = size.saturating_mul(3);
                for i in (stream..length.min(half)).step_by(3) {
                    assignment[i] = stream;
                }
            }
        }
    }
    assignment
}

/// The original's `mrotary_embedding_helper::CheckInputs`.
fn check_inputs(
    input: &Tensor<'_>,
    position_ids: &Tensor<'_>,
    cos_cache: &Tensor<'_>,
    sin_cache: &Tensor<'_>,
    num_heads: usize,
    rotary_embedding_dim: usize,
    mrope_section: &[i64],
    mrope_layout: i64,
) -> Result<MRotaryParameters, KernelError> {
    let mut num_heads = num_heads;
    let dims = input.shape().dims();
    if dims.len() != 3 && dims.len() != 4 {
        return Err(invalid(format!(
            "MRotaryEmbedding: Input 'x' is expected to have 3 or 4 dimensions, got {}",
            dims.len()
        )));
    }
    let pos = position_ids.shape().dims();
    if pos.len() != 3 || pos[0] != STREAMS {
        let first = pos.first().map(|d| format!(" with dim[0]={d}")).unwrap_or_default();
        return Err(invalid(format!(
            "MRotaryEmbedding: 'position_ids' is expected to have shape (3, batch_size, sequence_length), got {} \
             dimensions{first}",
            pos.len()
        )));
    }
    let (cos, sin) = (cos_cache.shape().dims(), sin_cache.shape().dims());
    for (name, d) in [("cos_cache", cos), ("sin_cache", sin)] {
        if d.len() != 2 {
            return Err(invalid(format!(
                "MRotaryEmbedding: Input '{name}' is expected to have 2 dimensions, got {}",
                d.len()
            )));
        }
    }
    if cos != sin {
        return Err(invalid(
            "MRotaryEmbedding: Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape",
        ));
    }
    // The original refuses here a `rotary_embedding_dim` without `num_heads`; the kernel's construction already has.
    let batch_size = narrow(dims[0], "batch_size")?;
    let mut sequence_length = narrow(dims[1], "sequence_length")?;
    let hidden_size = narrow(dims[2], "hidden_size")?;
    let transposed = dims.len() == 4;
    let head_size = if transposed {
        sequence_length = narrow(dims[2], "sequence_length")?;
        num_heads = narrow(dims[1], "num_heads")?;
        let head_size = narrow(dims[3], "head_size")?;
        mul_int32(num_heads, head_size, "hidden_size")?;
        head_size
    } else {
        if num_heads == 0 {
            return Err(invalid(
                "MRotaryEmbedding: num_heads must be greater than 0 for rank-3 input",
            ));
        }
        if !hidden_size.is_multiple_of(num_heads) {
            return Err(invalid(format!(
                "MRotaryEmbedding: hidden_size={hidden_size} must be divisible by num_heads={num_heads} for \
                 rank-3 input"
            )));
        }
        hidden_size / num_heads
    };
    let max_sequence_length = narrow(cos[0], "max_sequence_length")?;
    let effective = if rotary_embedding_dim > 0 { rotary_embedding_dim } else { head_size };
    if effective > head_size {
        return Err(invalid(
            "MRotaryEmbedding: rotary_embedding_dim must be less than or equal to head_size",
        ));
    }
    if !input.is_empty() && (effective == 0 || !effective.is_multiple_of(2)) {
        return Err(invalid(format!(
            "MRotaryEmbedding: effective rotary_embedding_dim must be positive and even for non-empty inputs, \
             got {effective}"
        )));
    }
    if effective / 2 != cos[1] {
        return Err(invalid(format!(
            "MRotaryEmbedding: Input 'cos_cache' dimension 1 should be same as head_size / 2 or \
             rotary_embedding_dim / 2, got {}",
            cos[1]
        )));
    }
    let pos_batch = narrow(pos[1], "position_ids_dim1")?;
    let pos_sequence = narrow(pos[2], "position_ids_dim2")?;
    if batch_size != pos_batch {
        return Err(invalid(format!(
            "MRotaryEmbedding: Input 'position_ids' dimension 1 should be batch_size, got {pos_batch}"
        )));
    }
    if sequence_length != pos_sequence {
        return Err(invalid(format!(
            "MRotaryEmbedding: Input 'position_ids' dimension 2 should be sequence_length, got {pos_sequence}"
        )));
    }
    if mrope_section.len() != STREAMS {
        return Err(invalid(format!(
            "MRotaryEmbedding: 'mrope_section' attribute must have exactly 3 elements, got {}",
            mrope_section.len()
        )));
    }
    let mut section = [0usize; STREAMS];
    let mut sum: i64 = 0;
    for (s, &value) in section.iter_mut().zip(mrope_section) {
        *s = usize::try_from(value).ok().filter(|&v| i32::try_from(v).is_ok()).ok_or_else(|| {
            invalid("MRotaryEmbedding: 'mrope_section' values must be non-negative and fit in int32")
        })?;
        sum += value;
    }
    let half = effective / 2;
    if sum != half as i64 {
        return Err(invalid(format!(
            "MRotaryEmbedding: sum of 'mrope_section' ({sum}) must equal rotary_embedding_dim / 2 ({half})"
        )));
    }
    let mrope_layout = match mrope_layout {
        0 => MRopeLayout::Sectioned,
        1 => MRopeLayout::Interleaved,
        other => {
            return Err(invalid(format!(
                "MRotaryEmbedding: 'mrope_layout' must be 0 (Sectioned) or 1 (Interleaved), got {other}"
            )));
        }
    };
    let (head_stride, seq_stride, batch_stride) = if transposed {
        let head_stride = mul_int32(sequence_length, head_size, "head_stride")?;
        (head_stride, head_size, mul_int32(num_heads, head_stride, "batch_stride")?)
    } else {
        let seq_stride = mul_int32(num_heads, head_size, "seq_stride")?;
        (head_size, seq_stride, mul_int32(sequence_length, seq_stride, "batch_stride")?)
    };
    Ok(MRotaryParameters {
        batch_size,
        sequence_length,
        head_size,
        rotary_embedding_dim: effective,
        num_heads,
        max_sequence_length,
        head_stride,
        seq_stride,
        batch_stride,
        mrope_section: section,
        mrope_layout,
    })
}

/// The tensors and attributes of one run.
struct Run<'a> {
    input: &'a [f32],
    position_ids: &'a [i64],
    cos_cache: &'a [f32],
    sin_cache: &'a [f32],
    interleaved: bool,
    scale: f32,
}

/// The original's `RunMRotaryEmbedding` of float.
fn run(
    kernel: FloatKernel,
    p: &MRotaryParameters,
    r: &Run<'_>,
    output: &mut [f32],
) -> Result<(), KernelError> {
    let stream_stride = p.batch_size * p.sequence_length;
    let max = p.max_sequence_length as i64;
    for stream in 0..STREAMS {
        let ids = &r.position_ids[stream * stream_stride..(stream + 1) * stream_stride];
        if let Some((i, &pos)) = ids.iter().enumerate().find(|&(_, &pos)| pos < 0 || pos >= max) {
            return Err(invalid(format!(
                "MRotaryEmbedding: position_ids value {pos} at stream {stream}, index {i} is out of range [0, {max})"
            )));
        }
    }
    let (rot, half) = (p.rotary_embedding_dim, p.rotary_embedding_dim / 2);
    let assignment = dim_assignments(&p.mrope_section, p.mrope_layout, half);
    let loop_len = mul_offset(stream_stride, p.num_heads, "total_elements")?;
    let mut cos = vec![0.0f32; half];
    let mut sin = vec![0.0f32; half];
    let out_of_range = || invalid("MRotaryEmbedding: an offset is outside its tensor");
    for ptr in 0..loop_len {
        let token = ptr / p.num_heads;
        let (b, s, n) = (token / p.sequence_length, token % p.sequence_length, ptr % p.num_heads);
        let offset = b * p.batch_stride + s * p.seq_stride + n * p.head_stride;
        let bs = b * p.sequence_length + s;
        for (col, &stream) in assignment.iter().enumerate() {
            // Checked above to be in [0, max_sequence_length).
            let cache = r.position_ids[stream * stream_stride + bs] as usize * half + col;
            cos[col] = r.cos_cache.get(cache).ok_or_else(out_of_range)? * r.scale;
            sin[col] = r.sin_cache.get(cache).ok_or_else(out_of_range)? * r.scale;
        }
        let x = r.input.get(offset..offset + p.head_size).ok_or_else(out_of_range)?;
        let y = output.get_mut(offset..offset + p.head_size).ok_or_else(out_of_range)?;
        func::rotary_one_row(kernel, &x[..rot], &sin, &cos, r.interleaved, &mut y[..rot])
            .map_err(|e| invalid(e.to_string()))?;
        y[rot..].copy_from_slice(&x[rot..]);
    }
    Ok(())
}

/// The kernel: the operator's attributes.
struct MRotaryEmbedding {
    scale: f32,
    rotary_embedding_dim: usize,
    num_heads: usize,
    interleaved: bool,
    is_packed_batching: bool,
    mrope_layout: i64,
    mrope_section: Vec<i64>,
    kernel: FloatKernel,
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let rotary_embedding_dim = int_attr(info, "rotary_embedding_dim")?;
    let num_heads = int_attr(info, "num_heads")?;
    let mrope_section = info
        .attr_ints("mrope_section")
        .map_err(|_| invalid("MRotaryEmbedding: 'mrope_section' attribute is required"))?
        .to_vec();
    if rotary_embedding_dim > 0 && num_heads == 0 {
        return Err(invalid("num_heads must be provided if rotary_embedding_dim is specified"));
    }
    Ok(Box::new(MRotaryEmbedding {
        scale: info.attr_float_or("scale", 1.0)?,
        rotary_embedding_dim,
        num_heads,
        interleaved: info.attr_int_or("interleaved", 0)? == 1,
        is_packed_batching: info.attr_int_or("is_packed_batching", 0)? == 1,
        mrope_layout: info.attr_int_or("mrope_layout", 0)?,
        mrope_section,
        kernel: crate::cpu::float_kernel(info),
    }))
}

impl OpKernel for MRotaryEmbedding {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let position_ids = ctx.required_input(1)?;
        let cos_cache = ctx.required_input(2)?;
        let sin_cache = ctx.required_input(3)?;
        let p = check_inputs(
            input,
            position_ids,
            cos_cache,
            sin_cache,
            self.num_heads,
            self.rotary_embedding_dim,
            &self.mrope_section,
            self.mrope_layout,
        )?;
        if !self.is_packed_batching && p.sequence_length > p.max_sequence_length {
            return Err(invalid(
                "Updating cos_cache and sin_cache in MRotaryEmbedding is not currently supported",
            ));
        }
        let r = Run {
            input: input.as_slice::<f32>()?,
            position_ids: position_ids.as_slice::<i64>()?,
            cos_cache: cos_cache.as_slice::<f32>()?,
            sin_cache: sin_cache.as_slice::<f32>()?,
            interleaved: self.interleaved,
            scale: self.scale,
        };
        let y = ctx.required_output(0, *input.shape())?.as_mut_slice::<f32>()?;
        run(self.kernel, &p, &r, y)
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// Registers the kernel of MRotaryEmbedding.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let def = KernelDef::builder("MRotaryEmbedding")
        .domain(ONNX_DOMAIN_CONTRIB)
        .since_version(CONTRIB_VERSION)
        .type_constraint("T", &[DataType::F32])
        .type_constraint("M", &[DataType::I64])
        .build();
    registry.register(def, create)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "mrotary_embedding_check_tests.rs"]
mod check_tests;
