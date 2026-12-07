// Origin: d998a713b8c75b1bf1841e015e9c23438417219e3dc038bd6336a6cc5c591f75
// Origin: ea6c35c4020686558ccb28a9a6c43ea9b03a2a60e45f537012145538a153d396
//! The parameters of Attention of the standard domain and their checks (026 T258, FR-117), from the original's
//! `attention_parameters.h` and `ComputeOutputShapeForAttention` (`attention_helper.h`): the heads, lengths and head
//! sizes read from `Q`, `K`, `V`, the past state and the mask, checked against each other, and the shapes of the
//! outputs. A 3D input is `(batch, sequence, heads × head size)`, a 4D one `(batch, heads, sequence, head size)`.

use teseladb_infer::exec::KernelError;

/// The original's `QKMatMulOutputMode`: which stage of the scores the optional fourth output copies, in the order of
/// the pipeline (scale · Q·Kᵀ, softcap, mask and bias, softmax).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QkMatMulOutputMode {
    /// No fourth output (`kNone`, -1).
    None,
    /// The scaled product before the softcap (`kQK`, 0).
    Qk,
    /// After the softcap, before the mask and bias (`kPostSoftCap`, 1).
    PostSoftCap,
    /// After the mask and bias, before the softmax (`kPostMaskBias`, 2).
    PostMaskBias,
    /// After the softmax (`kPostSoftMax`, 3).
    PostSoftMax,
}

impl QkMatMulOutputMode {
    /// The mode of the attribute's integer, `None` for a value outside the original's enumeration.
    pub(super) fn from_attribute(mode: i64) -> Option<QkMatMulOutputMode> {
        match mode {
            -1 => Some(QkMatMulOutputMode::None),
            0 => Some(QkMatMulOutputMode::Qk),
            1 => Some(QkMatMulOutputMode::PostSoftCap),
            2 => Some(QkMatMulOutputMode::PostMaskBias),
            3 => Some(QkMatMulOutputMode::PostSoftMax),
            _ => None,
        }
    }
}

/// The original's `AttentionParameters`: from the attributes, then from the shapes. `nonpad_kv_seqlen` holds the
/// valid key and value length of each batch entry when the node has that input (opset 24).
#[derive(Clone, Debug)]
pub(super) struct AttentionParameters<'a> {
    pub(super) is_causal: bool,
    pub(super) kv_num_heads: usize,
    pub(super) q_num_heads: usize,
    pub(super) scale: f32,
    pub(super) softcap: f32,
    pub(super) qk_matmul_output_mode: QkMatMulOutputMode,
    pub(super) batch_size: usize,
    pub(super) q_sequence_length: usize,
    pub(super) head_size: usize,
    pub(super) kv_sequence_length: usize,
    pub(super) v_head_size: usize,
    pub(super) past_sequence_length: usize,
    pub(super) total_sequence_length: usize,
    /// Whether the inputs and the output are `(batch, sequence, heads × head size)`, the 3D layout.
    pub(super) transpose_output: bool,
    pub(super) nonpad_kv_seqlen: Option<&'a [i64]>,
}

/// The attributes of the node that the shapes are checked with.
#[derive(Clone, Copy, Debug)]
pub(super) struct AttentionAttributes {
    pub(super) is_causal: bool,
    pub(super) softcap: f32,
    pub(super) qk_matmul_output_mode: QkMatMulOutputMode,
    pub(super) kv_num_heads: usize,
    pub(super) q_num_heads: usize,
    /// NaN for the default, `1 / sqrt(head_size)`.
    pub(super) scale: f32,
}

/// The dimensions of the inputs; `None` for an input the node leaves out.
#[derive(Clone, Copy, Debug)]
pub(super) struct AttentionDims<'a> {
    pub(super) q: &'a [usize],
    pub(super) k: &'a [usize],
    pub(super) v: &'a [usize],
    pub(super) attn_mask: Option<&'a [usize]>,
    pub(super) past_key: Option<&'a [usize]>,
    pub(super) past_value: Option<&'a [usize]>,
    /// The dimensions of `nonpad_kv_seqlen` and its values.
    pub(super) nonpad_kv_seqlen: Option<(&'a [usize], &'a [i64])>,
}

/// The shapes of the outputs: `Y`, `present_key`, `present_value` and the scores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AttentionShapes {
    pub(super) y: Vec<usize>,
    pub(super) present_key: Vec<usize>,
    pub(super) present_value: Vec<usize>,
    pub(super) output_qk: Vec<usize>,
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `ORT_ENFORCE`: `message` unless `holds`.
fn enforce(holds: bool, message: impl FnOnce() -> String) -> Result<(), KernelError> {
    if holds { Ok(()) } else { Err(invalid(message())) }
}

/// The original's `narrow<int>`: a dimension that fits in an `int`.
fn narrow(value: usize) -> Result<usize, KernelError> {
    if i32::try_from(value).is_ok() { Ok(value) } else { Err(invalid("narrowing_error")) }
}

/// The original's `ASSERT_TENSOR_DIMS` inside `ComputeOutputShapeForAttention`, whose failed status the kernel turns
/// into its own message.
fn assert_dims(dims: Option<&[usize]>, expected: [usize; 4]) -> Result<(), KernelError> {
    match dims {
        Some(d) if d != expected => {
            Err(invalid("Output shapes for Attention could not be computed."))
        }
        _ => Ok(()),
    }
}

/// The original's `AttentionParameters::checkParameters`. Its checks of a positive batch size and total length hold
/// here already: [`compute_output_shape`] refuses an empty batch before the shapes are read, and the total length is
/// the past one plus the key length, checked positive first.
fn check_parameters(p: &AttentionParameters<'_>) -> Result<(), KernelError> {
    enforce(p.q_sequence_length > 0, || "Q sequence length must be greater than 0".into())?;
    enforce(p.kv_sequence_length > 0, || "KV sequence length must be greater than 0".into())?;
    enforce(p.head_size > 0, || "Head size must be greater than 0".into())?;
    enforce(p.v_head_size > 0, || "V head size must be greater than 0".into())?;
    enforce(p.kv_num_heads > 0, || "KV number of heads must be greater than 0".into())?;
    enforce(p.q_num_heads > 0, || "Q number of heads must be greater than 0".into())
}

/// The heads, lengths and head sizes of 4D inputs, the original's `q_dims == 4` branch.
fn from_4d(
    d: &AttentionDims<'_>,
    a: &AttentionAttributes,
    p: &mut AttentionParameters<'_>,
) -> Result<Vec<usize>, KernelError> {
    let (q, k, v) = (d.q, d.k, d.v);
    p.kv_num_heads = if a.kv_num_heads > 0 { a.kv_num_heads } else { narrow(k[1])? };
    p.q_num_heads = if a.q_num_heads > 0 { a.q_num_heads } else { narrow(q[1])? };
    enforce(p.kv_num_heads == narrow(k[1])?, || "kv_num_heads different from K.shape[1]".into())?;
    enforce(p.kv_num_heads == narrow(v[1])?, || "kv_num_heads different from V.shape[1]".into())?;
    enforce(p.q_num_heads == narrow(q[1])?, || "q_num_heads different from Q.shape[1]".into())?;
    enforce(q[3] == k[3], || "inconsistent head_size".into())?;
    enforce(k[2] == v[2], || "inconsistent kv_sequence_length".into())?;
    enforce(d.attn_mask.is_none_or(|m| m[m.len() - 2] == q[2]), || {
        "inconsistent q_sequence_length (between attn_mask and Q)".into()
    })?;
    p.transpose_output = false;
    p.q_sequence_length = narrow(q[2])?;
    p.head_size = narrow(q[3])?;
    p.kv_sequence_length = narrow(k[2])?;
    p.v_head_size = narrow(v[3])?;
    p.past_sequence_length = match d.past_key {
        Some(past) => narrow(past[2])?,
        None => 0,
    };
    Ok(vec![p.batch_size, p.q_num_heads, p.q_sequence_length, p.v_head_size])
}

/// The heads, lengths and head sizes of 3D inputs, the original's `q_dims == 3` branch.
fn from_3d(
    d: &AttentionDims<'_>,
    a: &AttentionAttributes,
    p: &mut AttentionParameters<'_>,
) -> Result<Vec<usize>, KernelError> {
    let (q, k, v) = (d.q, d.k, d.v);
    p.kv_num_heads = a.kv_num_heads;
    p.q_num_heads = a.q_num_heads;
    // The original divides by the attributes, which a 3D input must give.
    enforce(p.q_num_heads > 0 && p.kv_num_heads > 0, || {
        "q_num_heads and kv_num_heads must be given for 3D inputs".into()
    })?;
    enforce(q[2] % p.q_num_heads == 0, || {
        "inconsistent q_hidden_size, it should be a multiple of q_num_heads".into()
    })?;
    enforce(v[2] % p.kv_num_heads == 0, || {
        "inconsistent v_hidden_size, it should be a multiple of kv_num_heads".into()
    })?;
    p.transpose_output = true;
    p.q_sequence_length = narrow(q[1])?;
    enforce(d.attn_mask.is_none_or(|m| m[m.len() - 2] == q[1]), || {
        "inconsistent q_sequence_length (between attn_mask and Q)".into()
    })?;
    p.head_size = narrow(q[2])? / p.q_num_heads;
    p.kv_sequence_length = narrow(k[1])?;
    p.v_head_size = narrow(v[2])? / p.kv_num_heads;
    enforce(Some(k[2]) == p.kv_num_heads.checked_mul(p.head_size), || {
        format!(
            "inconsistent head_size (between Q and K): K.shape[2]={} expected kv_num_heads * head_size = {} * {}",
            k[2], p.kv_num_heads, p.head_size
        )
    })?;
    enforce(k[1] == v[1], || {
        format!(
            "inconsistent kv_sequence_length (between K and V): K.shape[1]={} V.shape[1]={}",
            k[1], v[1]
        )
    })?;
    p.past_sequence_length = match d.past_key {
        Some(past) => narrow(past[2])?,
        None => 0,
    };
    Ok(vec![p.batch_size, p.q_sequence_length, p.q_num_heads * p.v_head_size])
}

/// The checks of `nonpad_kv_seqlen` (opset 24): one value per batch entry, each in `[0, total_sequence_length]`, and
/// no past state with it.
fn check_nonpad<'a>(
    d: &AttentionDims<'a>,
    p: &AttentionParameters<'a>,
) -> Result<Option<&'a [i64]>, KernelError> {
    let Some((dims, values)) = d.nonpad_kv_seqlen else { return Ok(None) };
    enforce(dims.len() == 1, || "nonpad_kv_seqlen must be a 1D tensor".into())?;
    enforce(dims[0] == p.batch_size, || {
        format!(
            "nonpad_kv_seqlen must have shape [batch_size], got {} vs batch_size={}",
            dims[0], p.batch_size
        )
    })?;
    enforce(d.past_key.is_none() && d.past_value.is_none(), || {
        "nonpad_kv_seqlen should not be used together with past_key and past_value inputs".into()
    })?;
    let total = p.total_sequence_length as i64;
    for (i, &value) in values.iter().enumerate().take(p.batch_size) {
        enforce((0..=total).contains(&value), || {
            format!("nonpad_kv_seqlen[{i}] = {value} is out of range [0, {total}]")
        })?;
    }
    Ok(Some(values))
}

/// The checks of the mask against the heads, the batch and the total length.
fn check_mask(mask: Option<&[usize]>, p: &AttentionParameters<'_>) -> Result<(), KernelError> {
    let Some(m) = mask else { return Ok(()) };
    let rank = m.len();
    enforce(m[rank - 1] == p.total_sequence_length, || {
        "inconsistent total_sequence_length (between attn_mask and past_key and past_value)".into()
    })?;
    enforce(rank < 3 || m[rank - 3] == 1 || m[rank - 3] == p.q_num_heads, || {
        "attn_mask must be broadcastable to (batch_size, q_num_heads, q_sequence_length, \
         total_sequence_length) but is not compatible with q_num_heads"
            .into()
    })?;
    enforce(rank < 4 || m[0] == 1 || m[0] == p.batch_size, || {
        "attn_mask must be broadcastable to (batch_size, q_num_heads, q_sequence_length, \
         total_sequence_length) but is not compatible with batch_size"
            .into()
    })
}

/// The original's `ComputeOutputShapeForAttention`: the parameters and the shapes of the outputs, or the first check
/// that fails, with its message.
pub(super) fn compute_output_shape<'a>(
    d: &AttentionDims<'a>,
    a: &AttentionAttributes,
) -> Result<(AttentionParameters<'a>, AttentionShapes), KernelError> {
    let rank = d.q.len();
    enforce(rank == 3 || rank == 4, || "Q must be a 3D or 4D tensor".into())?;
    enforce(rank == d.k.len(), || "Q and K must have the same rank.".into())?;
    enforce(rank == d.v.len(), || "Q and V must have the same rank.".into())?;
    enforce(d.past_key.is_none() == d.past_value.is_none(), || {
        "past_key and past_value must be both null or both not null".into()
    })?;
    let batch = d.q[0];
    enforce(batch == d.k[0], || "inconsistent batch_size (between Q and K)".into())?;
    enforce(batch == d.v[0], || "inconsistent batch_size (between Q and V)".into())?;
    enforce(d.past_key.is_none_or(|pk| pk.first() == Some(&batch)), || {
        "inconsistent batch_size (between Q and past_key)".into()
    })?;
    enforce(d.past_value.is_none_or(|pv| pv.first() == Some(&batch)), || {
        "inconsistent batch_size (between Q and past_value)".into()
    })?;
    if let (Some(pk), Some(pv)) = (d.past_key, d.past_value) {
        enforce(pk.len() == 4 && pv.len() == 4 && pv[2] == pk[2], || {
            "inconsistent past_sequence_length (between past_key and past_value)".into()
        })?;
    }
    let mut p = AttentionParameters {
        is_causal: a.is_causal,
        kv_num_heads: 0,
        q_num_heads: 0,
        scale: a.scale,
        softcap: a.softcap,
        qk_matmul_output_mode: a.qk_matmul_output_mode,
        batch_size: narrow(batch)?,
        q_sequence_length: 0,
        head_size: 0,
        kv_sequence_length: 0,
        v_head_size: 0,
        past_sequence_length: 0,
        total_sequence_length: 0,
        transpose_output: false,
        nonpad_kv_seqlen: None,
    };
    enforce(p.batch_size > 0, || "Batch size must be greater than 0".into())?;
    enforce(d.attn_mask.is_none_or(|m| (2..=4).contains(&m.len())), || {
        "attn_mask must be 2D or 3D or 4D tensor".into()
    })?;
    let y = if rank == 4 { from_4d(d, a, &mut p)? } else { from_3d(d, a, &mut p)? };
    p.total_sequence_length = p.past_sequence_length + p.kv_sequence_length;
    p.nonpad_kv_seqlen = check_nonpad(d, &p)?;
    enforce(p.q_num_heads.is_multiple_of(p.kv_num_heads), || {
        "q_num_heads must be a multiple of kv_num_heads. This is required for grouped/multi-query and \
         multi-headed attention."
            .into()
    })?;
    check_mask(d.attn_mask, &p)?;
    let (b, kv, past) = (p.batch_size, p.kv_num_heads, p.past_sequence_length);
    assert_dims(d.past_key, [b, kv, past, p.head_size])?;
    assert_dims(d.past_value, [b, kv, past, p.v_head_size])?;
    if p.scale.is_nan() {
        p.scale = (1.0 / (p.head_size as f64).sqrt()) as f32;
    }
    check_parameters(&p)?;
    let total = p.total_sequence_length;
    let shapes = AttentionShapes {
        y,
        present_key: vec![b, kv, total, p.head_size],
        present_value: vec![b, kv, total, p.v_head_size],
        output_qk: vec![b, p.q_num_heads, p.q_sequence_length, total],
    };
    Ok((p, shapes))
}
