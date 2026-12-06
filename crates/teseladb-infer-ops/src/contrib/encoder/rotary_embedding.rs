// Origin: e0c44c5cd042e9a8e8c93b7443b66d8de5ffb5c36fa562f1f63c19723aa0ecd1
// Origin: 13216492ca6b8ad56e2734a73cf2543e837119511b2a189c5c26efa0685e1e3f
// Origin: 67fb32a03440725c3a8a882d32468dfa7f70e6539da10af4245678f9a72098ca
//! RotaryEmbedding of the original's own domain (026 T262, FR-117), from its kernel on the CPU
//! (`contrib_ops/cpu/bert/rotary_embedding`, its checks in `rotary_embedding_helper` and the checked arithmetic of
//! `core/providers/cpu/llm/rotary_embedding_int32_utils`, shared in `llm::rotary_embedding_int32_utils`): each head of each token of `input` (batch, sequence,
//! hidden, or batch, heads, sequence, head when it has four dimensions) has its first `rotary_embedding_dim` elements
//! (the whole head by default) turned by the angles of the rows of `cos_cache` and `sin_cache` of its position, and
//! the rest copied. The position is `position_ids[0]` plus the token's index in the sequence when `position_ids` has
//! one element, and the token's own entry otherwise; a position outside the caches fails the node. The row is turned
//! by the rotary function of `teseladb-infer-math`, as the original's goes to its math library.
//!
//! The kernel is that of float; the original's 16-bit one stays out with its type. The dimensions are checked to fit
//! in the 32-bit integers of the original and their products in its offsets, with its messages.

use teseladb_infer::exec::parallel::{TensorOpCost, blocks, degree_of_parallelism};
use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::func;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::CONTRIB_VERSION;
use crate::llm::rotary_embedding_int32_utils::{add_offset, mul_int32, mul_offset, narrow};
use crate::spans::{run_spans, unit_spans};

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// How the positions are given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PositionIds {
    /// One offset: the token at index `s` of a sequence is at position `offset + s`.
    Offset,
    /// One position per token, batch by sequence.
    PerToken,
}

/// The original's `RotaryParameters`.
#[derive(Clone, Copy, Debug)]
pub(super) struct RotaryParameters {
    pub(super) batch_size: usize,
    pub(super) sequence_length: usize,
    pub(super) head_size: usize,
    pub(super) rotary_embedding_dim: usize,
    pub(super) num_heads: usize,
    pub(super) max_sequence_length: usize,
    pub(super) head_stride: usize,
    pub(super) seq_stride: usize,
    pub(super) batch_stride: usize,
    pub(super) position_ids_format: PositionIds,
}

/// Whether a tensor is a scalar or a vector of one element, as the original's `IsScalarOr1ElementVector`.
fn scalar_or_one(t: &Tensor<'_>) -> bool {
    let dims = t.shape().dims();
    dims.is_empty() || (dims.len() == 1 && dims[0] == 1)
}

/// The original's `rotary_embedding_helper::CheckInputs`.
pub(super) fn check_inputs(
    input: &Tensor<'_>,
    position_ids: &Tensor<'_>,
    cos_cache: &Tensor<'_>,
    sin_cache: &Tensor<'_>,
    num_heads: usize,
    rotary_embedding_dim: usize,
) -> Result<RotaryParameters, KernelError> {
    let mut num_heads = num_heads;
    let dims = input.shape().dims();
    if dims.len() != 3 && dims.len() != 4 {
        return Err(invalid(format!(
            "Input 'x' is expected to have 3 or 4 dimensions, got {}",
            dims.len()
        )));
    }
    let pos_dims = position_ids.shape().dims();
    if !scalar_or_one(position_ids) && pos_dims.len() != 2 {
        return Err(invalid(format!(
            "Input 'position_ids' is expected to have 0, 1, or 2 dimensions, got {}",
            pos_dims.len()
        )));
    }
    let cos = cos_cache.shape().dims();
    if cos.len() != 2 {
        return Err(invalid(format!(
            "Input 'cos_cache' is expected to have 2 dimensions, got {}",
            cos.len()
        )));
    }
    let sin = sin_cache.shape().dims();
    if sin.len() != 2 {
        return Err(invalid(format!(
            "Input 'sin_cache' is expected to have 2 dimensions, got {}",
            sin.len()
        )));
    }
    if cos != sin {
        return Err(invalid(
            "Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape",
        ));
    }
    if rotary_embedding_dim > 0 && num_heads == 0 {
        return Err(invalid("num_heads must be provided if rotary_embedding_dim is specified"));
    }
    let batch_size = narrow(dims[0], "batch_size")?;
    let mut sequence_length = narrow(dims[1], "sequence_length")?;
    let mut hidden_size = narrow(dims[2], "hidden_size")?;
    let mut head_size = 0;
    let transposed = dims.len() == 4;
    if transposed {
        sequence_length = narrow(dims[2], "sequence_length")?;
        num_heads = narrow(dims[1], "num_heads")?;
        head_size = narrow(dims[3], "head_size")?;
        hidden_size = mul_int32(num_heads, head_size, "hidden_size")?;
    } else if num_heads > 0 {
        if !hidden_size.is_multiple_of(num_heads) {
            return Err(invalid(format!(
                "RotaryEmbedding: hidden_size={hidden_size} must be divisible by num_heads={num_heads} for \
                 rank-3 input"
            )));
        }
        head_size = hidden_size / num_heads;
        if batch_size > 0 && sequence_length > 0 && hidden_size > 0 && head_size == 0 {
            return Err(invalid(
                "RotaryEmbedding: head_size must be greater than 0 for non-empty rank-3 input",
            ));
        }
    }
    let max_sequence_length = narrow(cos[0], "max_sequence_length")?;
    if rotary_embedding_dim == 0 {
        let cache_width = narrow(cos[1], "cache_width")?;
        let effective = mul_int32(cache_width, 2, "effective_rotary_dim")?;
        let inferred = head_size == 0;
        if inferred {
            head_size = effective;
        }
        if inferred && hidden_size > 0 && effective > hidden_size {
            return Err(invalid(format!(
                "RotaryEmbedding: cos_cache dimension ({cache_width} * 2 = {effective}) exceeds input hidden_size \
                 ({hidden_size}) when rotary_embedding_dim is 0"
            )));
        }
    } else if !transposed && num_heads == 0 {
        return Err(invalid("RotaryEmbedding: num_heads must be greater than 0 for rank-3 input"));
    }
    if rotary_embedding_dim > 0 && rotary_embedding_dim > head_size {
        return Err(invalid("rotary_embedding_dim must be less than or equal to head_size"));
    }
    let position_ids_format = if scalar_or_one(position_ids) {
        PositionIds::Offset
    } else {
        let pos_batch = narrow(pos_dims[0], "position_ids_dim0")?;
        let pos_sequence = narrow(pos_dims[1], "position_ids_dim1")?;
        if batch_size != pos_batch {
            return Err(invalid(format!(
                "Input 'position_ids' dimension 0 should be of size batch_size, got {}",
                pos_dims[0]
            )));
        }
        if sequence_length != pos_sequence {
            return Err(invalid(format!(
                "Input 'position_ids' dimension 1 should be of size sequence_length, got {}",
                pos_dims[1]
            )));
        }
        PositionIds::PerToken
    };
    if head_size / 2 != cos[1] && (rotary_embedding_dim == 0 || rotary_embedding_dim / 2 != cos[1])
    {
        return Err(invalid(format!(
            "Input 'cos_cache' dimension 1 should be same as head_size / 2 or rotary_embedding_dim / 2, got {}",
            cos[1]
        )));
    }
    if num_heads == 0 {
        if head_size == 0 {
            if batch_size != 0 && sequence_length != 0 && hidden_size != 0 {
                return Err(invalid(
                    "RotaryEmbedding: head_size must be greater than 0 when inferring num_heads",
                ));
            }
        } else {
            if !hidden_size.is_multiple_of(head_size) {
                return Err(invalid(format!(
                    "RotaryEmbedding: hidden_size={hidden_size} must be divisible by inferred \
                     head_size={head_size} when inferring num_heads"
                )));
            }
            num_heads = hidden_size / head_size;
        }
    }
    let (head_stride, seq_stride, batch_stride) = if transposed {
        let seq_stride = head_size;
        let head_stride = mul_int32(sequence_length, seq_stride, "head_stride")?;
        (head_stride, seq_stride, mul_int32(num_heads, head_stride, "batch_stride")?)
    } else {
        let head_stride = head_size;
        let seq_stride = mul_int32(num_heads, head_stride, "seq_stride")?;
        (head_stride, seq_stride, mul_int32(sequence_length, seq_stride, "batch_stride")?)
    };
    Ok(RotaryParameters {
        batch_size,
        sequence_length,
        head_size,
        rotary_embedding_dim: if rotary_embedding_dim > 0 {
            rotary_embedding_dim
        } else {
            head_size
        },
        num_heads,
        max_sequence_length,
        head_stride,
        seq_stride,
        batch_stride,
        position_ids_format,
    })
}

/// The checks of the positions of the original's `RunRotaryEmbedding`.
fn check_positions(p: &RotaryParameters, position_ids: &[i64]) -> Result<(), KernelError> {
    let max = p.max_sequence_length as i64;
    match p.position_ids_format {
        PositionIds::Offset => {
            let base = position_ids.first().copied().unwrap_or(0);
            if base < 0 || base > max - p.sequence_length as i64 {
                return Err(invalid(format!(
                    "position_ids base value {base} with sequence_length {} exceeds cos/sin cache range [0, {max})",
                    p.sequence_length
                )));
            }
        }
        PositionIds::PerToken => {
            let count = mul_offset(p.batch_size, p.sequence_length, "position_ids element count")?;
            for (i, &pos) in position_ids.iter().enumerate().take(count) {
                if pos < 0 || pos >= max {
                    return Err(invalid(format!(
                        "position_ids value {pos} at index {i} is out of range [0, {max})"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// The original's `RunRotaryEmbedding` of float: `output` from `input` with the parameters `p`, the heads of every
/// token split with `TryParallelFor` at `2 · H · 4 + 32 · rotary_dim` cycles each (`rotary_embedding.cc:137-142`),
/// each block writing its heads in place.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_rotary_embedding(
    (kernel, parallel): (FloatKernel, &dyn Parallel),
    p: &RotaryParameters,
    input: &[f32],
    position_ids: &[i64],
    cos_cache: &[f32],
    sin_cache: &[f32],
    output: &mut [f32],
    interleaved: bool,
) -> Result<(), KernelError> {
    check_positions(p, position_ids)?;
    let tokens = mul_offset(p.batch_size, p.sequence_length, "total_elements")?;
    let loop_len = mul_offset(tokens, p.num_heads, "total_elements")?;
    let max_batch = mul_offset(p.batch_size.saturating_sub(1), p.batch_stride, "max_batch_offset")?;
    let max_seq = mul_offset(p.sequence_length.saturating_sub(1), p.seq_stride, "max_seq_offset")?;
    let max_head = mul_offset(p.num_heads.saturating_sub(1), p.head_stride, "max_head_offset")?;
    add_offset(add_offset(max_batch, max_seq, "max_block_offset")?, max_head, "max_block_offset")?;
    let (rot, half) = (p.rotary_embedding_dim, p.rotary_embedding_dim / 2);
    let out_of_range = || invalid("RotaryEmbedding: an offset is outside its tensor");
    let offset_of = |ptr: usize| {
        let (b, s, n) = (
            ptr / p.num_heads / p.sequence_length,
            ptr / p.num_heads % p.sequence_length,
            ptr % p.num_heads,
        );
        b * p.batch_stride + s * p.seq_stride + n * p.head_stride
    };
    if (0..loop_len).any(|ptr| offset_of(ptr) + p.head_size > output.len()) {
        return Err(out_of_range());
    }
    let row = |ptr: usize, y: &mut [f32]| -> Result<(), KernelError> {
        let (b, s) = (ptr / p.num_heads / p.sequence_length, ptr / p.num_heads % p.sequence_length);
        let offset = offset_of(ptr);
        let position = match p.position_ids_format {
            PositionIds::Offset => position_ids[0] as usize + s,
            PositionIds::PerToken => position_ids[b * p.sequence_length + s] as usize,
        };
        let cache = position * half;
        let x = input.get(offset..offset + p.head_size).ok_or_else(out_of_range)?;
        let cos = cos_cache.get(cache..cache + half).ok_or_else(out_of_range)?;
        let sin = sin_cache.get(cache..cache + half).ok_or_else(out_of_range)?;
        func::rotary_one_row(kernel, &x[..rot], sin, cos, interleaved, &mut y[..rot])
            .map_err(|e| invalid(e.to_string()))?;
        y[rot..].copy_from_slice(&x[rot..]);
        Ok(())
    };
    let cost = TensorOpCost::cycles((p.head_size * FLOAT_BYTES * 2 + rot * ROTARY_CYCLES) as f64);
    let ranges = blocks(loop_len, &cost, degree_of_parallelism(parallel));
    let spans = unit_spans(&ranges, p.head_size, offset_of);
    run_spans(parallel, output, spans, ranges.len(), &row)
}

/// The bytes of a float.
const FLOAT_BYTES: usize = 4;
/// The original's cycles of one element of the rotation.
const ROTARY_CYCLES: usize = 32;

/// The kernel: the operator's attributes.
struct RotaryEmbedding {
    rotary_embedding_dim: usize,
    num_heads: usize,
    interleaved: bool,
    is_packed_batching: bool,
    kernel: FloatKernel,
}

/// An attribute that the original keeps in an `int`, in `[0, i32::MAX]`.
pub(super) fn int_attr(info: &KernelInfo<'_>, name: &str) -> Result<usize, KernelError> {
    let value = info.attr_int_or(name, 0)?;
    usize::try_from(value).ok().filter(|&v| i32::try_from(v).is_ok()).ok_or_else(|| {
        invalid(format!("{name} must be in range [0, {}]. Actual value: {value}", i32::MAX))
    })
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let rotary_embedding_dim = int_attr(info, "rotary_embedding_dim")?;
    let num_heads = int_attr(info, "num_heads")?;
    if rotary_embedding_dim > 0 && num_heads == 0 {
        return Err(invalid("num_heads must be provided if rotary_embedding_dim is specified"));
    }
    Ok(Box::new(RotaryEmbedding {
        rotary_embedding_dim,
        num_heads,
        interleaved: info.attr_int_or("interleaved", 0)? == 1,
        is_packed_batching: info.attr_int_or("is_packed_batching", 0)? == 1,
        kernel: crate::cpu::float_kernel(info),
    }))
}

impl OpKernel for RotaryEmbedding {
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
        )?;
        if !self.is_packed_batching && p.sequence_length > p.max_sequence_length {
            return Err(KernelError::Invalid(
                "Updating cos_cache and sin_cache in RotaryEmbedding is not currently supported"
                    .into(),
            ));
        }
        let (x, ids) = (input.as_slice::<f32>()?, position_ids.as_slice::<i64>()?);
        let (cos, sin) = (cos_cache.as_slice::<f32>()?, sin_cache.as_slice::<f32>()?);
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, *input.shape())?.as_mut_slice::<f32>()?;
        run_rotary_embedding((self.kernel, parallel), &p, x, ids, cos, sin, y, self.interleaved)
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// Registers the kernel of RotaryEmbedding of the original's own domain.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let def = KernelDef::builder("RotaryEmbedding")
        .domain(ONNX_DOMAIN_CONTRIB)
        .since_version(CONTRIB_VERSION)
        .type_constraint("T", &[DataType::F32])
        .type_constraint("M", &[DataType::I64])
        .build();
    registry.register(def, create)
}
