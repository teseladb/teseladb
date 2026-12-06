// Origin: 11fa6ca9501154d7f54336910e089a234973f6895b5c8846698cf2251185aa0d
// Origin: da8f5d5d0f93ae07f9faf7bcca9b24b7c65757dff931a6bc7d81a246acd278fa
// Origin: 113f775ca13a9a5c2563ed58203d0e180a3b0ef889ddf117dedab540fe78fd00
// Origin: 66808b6aa7ce4a89fa97e97be4ceb7387eb7bc28c7c1f2ec700aa89f28f397f8
//! RotaryEmbedding of the standard domain (026 T258, FR-117), opset 23, from the original's kernel on the CPU
//! (`rotary_embedding.cc` and `.h`), its checks (`rotary_embedding_helper.h`) and its checked arithmetic
//! (`rotary_embedding_int32_utils.h`): each head of each token of `input` (batch, sequence, hidden, or batch, heads,
//! sequence, head when it has four dimensions) has its first `rotary_embedding_dim` elements (the whole head by
//! default) turned by the angles of a row of `cos_cache` and `sin_cache`, and the rest copied. With `position_ids` the
//! row is the token's position, which must be inside the caches; without it the caches have a row per token. The row
//! is turned by the rotary function of `teseladb-infer-math`, as the original's goes to its math library.
//!
//! The kernel is that of float; the original's 16-bit one stays out with its type. The dimensions are checked to fit
//! in the 32-bit integers of the original and their products in its offsets, with its messages.

use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::func;
use teseladb_infer_math::platform::FloatKernel;

/// The opset of the kernel.
const OPSET: i64 = 23;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `NarrowNonNegativeToInt32`: `value` when it is in `[0, i32::MAX]`.
fn narrow(value: usize, name: &str) -> Result<usize, KernelError> {
    if i32::try_from(value).is_err() {
        return Err(invalid(format!("RotaryEmbedding: {name}={value} is out of range for int32")));
    }
    Ok(value)
}

/// The original's `CheckedMulToInt32`.
fn mul_int32(lhs: usize, rhs: usize, name: &str) -> Result<usize, KernelError> {
    let product = lhs as u128 * rhs as u128;
    if product > i32::MAX as u128 {
        return Err(invalid(format!("RotaryEmbedding: {name}={product} overflows int32")));
    }
    Ok(product as usize)
}

/// The original's `CheckedMulToPtrdiff` and `CheckedPtrdiffMulToPtrdiff`.
fn mul_offset(lhs: usize, rhs: usize, name: &str) -> Result<usize, KernelError> {
    lhs.checked_mul(rhs)
        .filter(|&p| isize::try_from(p).is_ok())
        .ok_or_else(|| invalid(format!("RotaryEmbedding: {name} overflows ptrdiff_t")))
}

/// The original's `CheckedAddToPtrdiff`.
fn add_offset(lhs: usize, rhs: usize, name: &str) -> Result<usize, KernelError> {
    lhs.checked_add(rhs)
        .filter(|&p| isize::try_from(p).is_ok())
        .ok_or_else(|| invalid(format!("RotaryEmbedding: {name} overflows ptrdiff_t")))
}

/// How the positions are given, as the original's `position_ids_format`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PositionIdsFormat {
    /// No positions (0): the token at index `s` of batch entry `b` reads row `b * sequence_length + s` of the caches.
    None,
    /// One position per token, batch by sequence (1).
    PerToken,
}

/// The original's `RotaryParameters`, less the hidden size and the layout, which the run does not read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RotaryParameters {
    pub(crate) batch_size: usize,
    pub(crate) sequence_length: usize,
    pub(crate) head_size: usize,
    pub(crate) rotary_embedding_dim: usize,
    pub(crate) num_heads: usize,
    pub(crate) max_sequence_length: usize,
    pub(crate) head_stride: usize,
    pub(crate) seq_stride: usize,
    pub(crate) batch_stride: usize,
    pub(crate) position_ids_format: PositionIdsFormat,
}

/// The shape checks of the caches when there are no positions: three dimensions, the batch and the sequence of the
/// input, and the width of half the rotated part. Gives the maximum sequence length.
fn check_caches_per_token(
    cos: &[usize],
    sin: &[usize],
    (batch_size, sequence_length, head_size, rotary_embedding_dim): (usize, usize, usize, usize),
) -> Result<usize, KernelError> {
    if cos.len() != 3 {
        return Err(invalid(format!(
            "Input 'cos_cache' is expected to have 3 dimensions, got {}",
            cos.len()
        )));
    }
    if sin.len() != 3 {
        return Err(invalid(format!(
            "Input 'sin_cache' is expected to have 3 dimensions, got {}",
            sin.len()
        )));
    }
    if cos != sin {
        return Err(invalid(
            "Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape",
        ));
    }
    if cos[0] != batch_size || cos[1] != sequence_length {
        return Err(invalid(format!(
            "Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape as input 'x', got {} and {}",
            cos[0], cos[1]
        )));
    }
    let max_sequence_length = narrow(cos[1], "max_sequence_length")?;
    if rotary_embedding_dim > 0 && rotary_embedding_dim > head_size {
        return Err(invalid("rotary_embedding_dim must be less than or equal to head_size"));
    }
    let width = if rotary_embedding_dim > 0 { rotary_embedding_dim } else { head_size } / 2;
    if cos[2] != width {
        return Err(invalid(format!(
            "Input 'cos_cache' dimension 2 should be same as head_size / 2 or rotary_embedding_dim / 2, got {}",
            cos[2]
        )));
    }
    Ok(max_sequence_length)
}

/// The shape checks of the caches and the positions when there are positions: two dimensions for the caches, the
/// batch and the sequence of the input for the positions, and the width of half the rotated part. Gives the maximum
/// sequence length.
fn check_caches_with_positions(
    cos: &[usize],
    sin: &[usize],
    positions: &[usize],
    (batch_size, sequence_length, head_size, rotary_embedding_dim): (usize, usize, usize, usize),
) -> Result<usize, KernelError> {
    if cos.len() != 2 {
        return Err(invalid(format!(
            "Input 'cos_cache' is expected to have 2 dimensions, got {}",
            cos.len()
        )));
    }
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
    if positions.len() != 2 {
        return Err(invalid(format!(
            "Input 'position_ids' is expected to have 2 dimensions, got {}",
            positions.len()
        )));
    }
    let max_sequence_length = narrow(cos[0], "max_sequence_length")?;
    if rotary_embedding_dim > 0 && rotary_embedding_dim > head_size {
        return Err(invalid("rotary_embedding_dim must be less than or equal to head_size"));
    }
    let position_ids_batch = narrow(positions[0], "position_ids_dim0")?;
    let position_ids_sequence = narrow(positions[1], "position_ids_dim1")?;
    if batch_size != position_ids_batch {
        return Err(invalid(format!(
            "Input 'position_ids' dimension 0 should be of size batch_size, got {}",
            positions[0]
        )));
    }
    if sequence_length != position_ids_sequence {
        return Err(invalid(format!(
            "Input 'position_ids' dimension 1 should be of size sequence_length, got {}",
            positions[1]
        )));
    }
    let width = if rotary_embedding_dim > 0 { rotary_embedding_dim } else { head_size } / 2;
    if cos[1] != width {
        return Err(invalid(format!(
            "Input 'cos_cache' dimension 1 should be same as head_size / 2 or rotary_embedding_dim / 2, got {}",
            cos[1]
        )));
    }
    Ok(max_sequence_length)
}

/// The batch, sequence, hidden size, head size and heads of the input, and whether it is 4D.
fn input_layout(
    dims: &[usize],
    num_heads: usize,
) -> Result<(usize, usize, usize, usize, usize, bool), KernelError> {
    if dims.len() != 3 && dims.len() != 4 {
        return Err(invalid(format!(
            "Input 'x' is expected to have 3 or 4 dimensions, got {}",
            dims.len()
        )));
    }
    let batch_size = narrow(dims[0], "batch_size")?;
    if dims.len() == 4 {
        let sequence_length = narrow(dims[2], "sequence_length")?;
        let num_heads = narrow(dims[1], "num_heads")?;
        let head_size = narrow(dims[3], "head_size")?;
        let hidden_size = mul_int32(num_heads, head_size, "hidden_size")?;
        return Ok((batch_size, sequence_length, hidden_size, head_size, num_heads, true));
    }
    let sequence_length = narrow(dims[1], "sequence_length")?;
    let hidden_size = narrow(dims[2], "hidden_size")?;
    if num_heads == 0 {
        return Err(invalid("RotaryEmbedding: num_heads must be greater than 0 for rank-3 input"));
    }
    if !hidden_size.is_multiple_of(num_heads) {
        return Err(invalid(format!(
            "RotaryEmbedding: hidden_size={hidden_size} must be divisible by num_heads={num_heads} for rank-3 input"
        )));
    }
    let head_size = hidden_size / num_heads;
    if batch_size > 0 && sequence_length > 0 && hidden_size > 0 && head_size == 0 {
        return Err(invalid(
            "RotaryEmbedding: head_size must be greater than 0 for non-empty rank-3 input",
        ));
    }
    Ok((batch_size, sequence_length, hidden_size, head_size, num_heads, false))
}

/// The original's `rotary_embedding_helper::CheckInputs`.
pub(crate) fn check_inputs(
    input: &[usize],
    position_ids: Option<&[usize]>,
    cos_cache: &[usize],
    sin_cache: &[usize],
    num_heads: usize,
    rotary_embedding_dim: usize,
) -> Result<RotaryParameters, KernelError> {
    let (batch_size, sequence_length, hidden_size, head_size, mut num_heads, transposed) =
        input_layout(input, num_heads)?;
    let sizes = (batch_size, sequence_length, head_size, rotary_embedding_dim);
    let (max_sequence_length, position_ids_format) = match position_ids {
        None => (check_caches_per_token(cos_cache, sin_cache, sizes)?, PositionIdsFormat::None),
        Some(positions) => (
            check_caches_with_positions(cos_cache, sin_cache, positions, sizes)?,
            PositionIdsFormat::PerToken,
        ),
    };
    if sequence_length > max_sequence_length {
        return Err(invalid(
            "Updating cos_cache and sin_cache in RotaryEmbedding is not currently supported",
        ));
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
                    "RotaryEmbedding: hidden_size={hidden_size} must be divisible by inferred head_size={head_size} \
                     when inferring num_heads"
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

/// The checks of the positions and of the offsets of the original's `RunRotaryEmbedding`; gives the number of rows
/// to turn.
fn check_offsets(p: &RotaryParameters, position_ids: &[i64]) -> Result<usize, KernelError> {
    if p.position_ids_format != PositionIdsFormat::None {
        let count = mul_offset(p.batch_size, p.sequence_length, "position_ids element count")?;
        let max = p.max_sequence_length as i64;
        for (i, &pos) in position_ids.iter().enumerate().take(count) {
            if pos < 0 || pos >= max {
                return Err(invalid(format!(
                    "position_ids value {pos} at index {i} is out of range [0, {max})"
                )));
            }
        }
    }
    let tokens = mul_offset(p.batch_size, p.sequence_length, "total_elements")?;
    let loop_len = mul_offset(tokens, p.num_heads, "total_elements")?;
    let max_batch = mul_offset(p.batch_size.saturating_sub(1), p.batch_stride, "max_batch_offset")?;
    let max_seq = mul_offset(p.sequence_length.saturating_sub(1), p.seq_stride, "max_seq_offset")?;
    let max_head = mul_offset(p.num_heads.saturating_sub(1), p.head_stride, "max_head_offset")?;
    add_offset(add_offset(max_batch, max_seq, "max_block_offset")?, max_head, "max_block_offset")?;
    let max_b_s_index = match p.position_ids_format {
        PositionIdsFormat::None => {
            mul_offset(p.batch_size, p.sequence_length, "total_b_s_count")?.saturating_sub(1)
        }
        PositionIdsFormat::PerToken => p.max_sequence_length.saturating_sub(1),
    };
    mul_offset(max_b_s_index, p.rotary_embedding_dim / 2, "max_cache_offset")?;
    Ok(loop_len)
}

/// The original's `RunRotaryEmbedding` of float: `output` from `input` with the parameters `p`.
pub(crate) fn run_rotary_embedding(
    kernel: FloatKernel,
    p: &RotaryParameters,
    input: &[f32],
    position_ids: &[i64],
    cos_cache: &[f32],
    sin_cache: &[f32],
    output: &mut [f32],
    interleaved: bool,
) -> Result<(), KernelError> {
    let loop_len = check_offsets(p, position_ids)?;
    let (rot, half) = (p.rotary_embedding_dim, p.rotary_embedding_dim / 2);
    let out_of_range = || invalid("RotaryEmbedding: an offset is outside its tensor");
    for ptr in 0..loop_len {
        let (b, s, n) = (
            ptr / p.num_heads / p.sequence_length,
            ptr / p.num_heads % p.sequence_length,
            ptr % p.num_heads,
        );
        let offset = b * p.batch_stride + s * p.seq_stride + n * p.head_stride;
        let token = b * p.sequence_length + s;
        let row = match p.position_ids_format {
            PositionIdsFormat::None => token,
            // In [0, max_sequence_length): checked above.
            PositionIdsFormat::PerToken => position_ids[token] as usize,
        };
        let cache = row * half;
        let x = input.get(offset..offset + p.head_size).ok_or_else(out_of_range)?;
        let y = output.get_mut(offset..offset + p.head_size).ok_or_else(out_of_range)?;
        let cos = cos_cache.get(cache..cache + half).ok_or_else(out_of_range)?;
        let sin = sin_cache.get(cache..cache + half).ok_or_else(out_of_range)?;
        func::rotary_one_row(kernel, &x[..rot], sin, cos, interleaved, &mut y[..rot])
            .map_err(|e| invalid(e.to_string()))?;
        y[rot..].copy_from_slice(&x[rot..]);
    }
    Ok(())
}

/// The kernel: the operator's attributes.
struct RotaryEmbedding {
    num_heads: usize,
    rotary_embedding_dim: usize,
    interleaved: bool,
    kernel: FloatKernel,
}

/// An attribute that the original keeps in an `int`, in `[0, i32::MAX]`.
fn int_attr(info: &KernelInfo<'_>, name: &str) -> Result<usize, KernelError> {
    let value = info.attr_int_or(name, 0)?;
    usize::try_from(value).ok().filter(|&v| i32::try_from(v).is_ok()).ok_or_else(|| {
        invalid(format!("{name} must be in range [0, {}]. Actual value: {value}", i32::MAX))
    })
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(RotaryEmbedding {
        num_heads: int_attr(info, "num_heads")?,
        rotary_embedding_dim: int_attr(info, "rotary_embedding_dim")?,
        interleaved: info.attr_int_or("interleaved", 0)? == 1,
        kernel: FloatKernel::detect(),
    }))
}

fn dims_of<'a>(t: &'a Tensor<'a>) -> &'a [usize] {
    t.shape().dims()
}

impl OpKernel for RotaryEmbedding {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let cos_cache = ctx.required_input(1)?;
        let sin_cache = ctx.required_input(2)?;
        let position_ids = ctx.input(3);
        if self.rotary_embedding_dim > 0 && self.num_heads == 0 && input.shape().rank() != 4 {
            return Err(invalid(
                "Attribute 'num_heads' must be provided when 'rotary_embedding_dim' is specified and input is not \
                 rank-4 (batch, num_heads, sequence, head).",
            ));
        }
        let p = check_inputs(
            dims_of(input),
            position_ids.map(dims_of),
            dims_of(cos_cache),
            dims_of(sin_cache),
            self.num_heads,
            self.rotary_embedding_dim,
        )?;
        let ids = match position_ids {
            Some(t) => t.as_slice::<i64>()?,
            None => &[],
        };
        let (x, cos, sin) =
            (input.as_slice::<f32>()?, cos_cache.as_slice::<f32>()?, sin_cache.as_slice::<f32>()?);
        let y = ctx.required_output(0, *input.shape())?.as_mut_slice::<f32>()?;
        run_rotary_embedding(self.kernel, &p, x, ids, cos, sin, y, self.interleaved)
    }
}

/// Registers the kernel of RotaryEmbedding of the standard domain.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let def = KernelDef::builder("RotaryEmbedding")
        .since_version(OPSET)
        .type_constraint("T", &[DataType::F32])
        .type_constraint("M", &[DataType::I64])
        .build();
    registry.register(def, create)
}
