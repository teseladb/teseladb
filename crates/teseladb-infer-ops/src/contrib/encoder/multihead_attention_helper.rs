// Origin: da3793cac154c97e56dd906eae91a10c79dc99f16b910fadba975d9123a4142c
//! The checks of the inputs of the attention operators, from the original's `multihead_attention_helper.h`. Its
//! `CheckInputs` is that of MultiHeadAttention: the branches of DecoderMaskedMultiHeadAttention, an operator the
//! executor does not register, are left out (its packed `(B, S, 3D)` query, which MultiHeadAttention refuses).

use teseladb_infer::exec::KernelError;
use teseladb_infer::tensor::Tensor;

use super::attention_base::MaskType;

fn invalid(message: String) -> KernelError {
    KernelError::Invalid(message)
}

/// The original's `AttentionQkvFormat`, the layouts of the query, key and value MultiHeadAttention takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QkvFormat {
    /// Query `(B, S, D)`, key `(B, L, D)` and value `(B, L, D_v)`.
    QKVBsnh,
    /// Query `(B, S, D)`, key `(B, N, L, H)` and value `(B, N, L, H_v)`: cross attention.
    QKVBsnhBnshBnsh,
    /// Query `(B, S, D)` and the key and value packed in `(B, L, N, 2, H)`.
    QKvBsnhBsn2h,
    /// Query, key and value packed in `(B, S, N, 3, H)`.
    QkvBsn3h,
    /// Query, key and value packed in `(B, S, 3D)`, of DecoderMaskedMultiHeadAttention.
    QkvBs3nh,
}

/// The inputs of MultiHeadAttention that [`check_inputs`] reads.
pub(super) struct MhaInputs<'a> {
    pub(super) query: &'a Tensor<'a>,
    pub(super) key: Option<&'a Tensor<'a>>,
    pub(super) value: Option<&'a Tensor<'a>>,
    pub(super) bias: Option<&'a Tensor<'a>>,
    pub(super) key_padding_mask: Option<&'a Tensor<'a>>,
    pub(super) attention_bias: Option<&'a Tensor<'a>>,
    pub(super) past_key: Option<&'a Tensor<'a>>,
    pub(super) past_value: Option<&'a Tensor<'a>>,
    pub(super) cache_indirection: Option<&'a Tensor<'a>>,
    pub(super) past_sequence_length: Option<&'a Tensor<'a>>,
}

/// The original's `AttentionParameters` that `CheckInputs` fills for MultiHeadAttention.
#[derive(Clone, Copy, Debug)]
pub(super) struct MhaParameters {
    pub(super) batch_size: usize,
    pub(super) sequence_length: usize,
    pub(super) past_sequence_length: usize,
    pub(super) kv_sequence_length: usize,
    pub(super) total_sequence_length: usize,
    pub(super) max_sequence_length: usize,
    pub(super) hidden_size: usize,
    pub(super) v_hidden_size: usize,
    pub(super) head_size: usize,
    pub(super) v_head_size: usize,
    pub(super) past_present_share_buffer: bool,
    pub(super) mask_type: MaskType,
    pub(super) broadcast_attn_bias_dim_0: bool,
    pub(super) broadcast_attn_bias_dim_1: bool,
    pub(super) qkv_format: QkvFormat,
    pub(super) beam_width: usize,
}

/// The original's `Check_QKV`: a packed query of `(B, S, N, 3, H)`, or of `(B, S, 3D)`.
fn check_qkv(query_dims: &[usize]) -> Result<QkvFormat, KernelError> {
    if query_dims.len() == 3 {
        return Ok(QkvFormat::QkvBs3nh);
    }
    if query_dims[3] != 3 {
        return Err(invalid(
            "Expect 'query' shape (batch_size, sequence_length, num_heads, 3, head_size) for packed qkv"
                .into(),
        ));
    }
    Ok(QkvFormat::QkvBsn3h)
}

/// The original's `Check_Q_KV`: the format and `L` of a key and value packed in `(B, L, N, 2, H)`.
fn check_q_kv(
    query_dims: &[usize],
    key_dims: &[usize],
    num_heads: usize,
    head_size: usize,
) -> Result<(QkvFormat, usize), KernelError> {
    if query_dims.len() != 3 {
        return Err(invalid("Expect rank of query be 3 for packed kv".into()));
    }
    if key_dims.len() != 5 {
        return Err(invalid("Expect rank of key be 5 for packed kv".into()));
    }
    if key_dims[0] != query_dims[0]
        || key_dims[2] != num_heads
        || key_dims[3] != 2
        || key_dims[4] != head_size
    {
        return Err(invalid(
            "Expect 'key' shape (batch_size, kv_sequence_length, num_heads, 2, head_size) for packed kv"
                .into(),
        ));
    }
    Ok((QkvFormat::QKvBsnhBsn2h, key_dims[1]))
}

/// The original's `Check_Q_K_V`: the format, `L` and `D_v` of a separate key and value.
fn check_q_k_v(
    query_dims: &[usize],
    key_dims: &[usize],
    value_dims: &[usize],
    num_heads: usize,
    head_size: usize,
) -> Result<(QkvFormat, usize, usize), KernelError> {
    if query_dims.len() != 3 {
        return Err(invalid("Expect rank of query be 3 for packed kv".into()));
    }
    if key_dims.len() != value_dims.len() || (key_dims.len() != 3 && value_dims.len() != 4) {
        return Err(invalid("Expect rank of key and value be same, and either 3 or 4".into()));
    }
    if key_dims[0] != query_dims[0] || value_dims[0] != query_dims[0] {
        return Err(invalid(
            "Input 'query', 'key' and 'value' shall have same dim 0 (batch_size)".into(),
        ));
    }
    if key_dims.len() == 3 {
        if key_dims[2] != query_dims[2] {
            return Err(invalid(
                "Input 'query' and 'key' shall have same dim 2 (hidden_size)".into(),
            ));
        }
        if key_dims[1] != value_dims[1] {
            return Err(invalid(
                "Input 'key' and 'value' shall have same dim 1 (kv_sequence_length)".into(),
            ));
        }
        return Ok((QkvFormat::QKVBsnh, key_dims[1], value_dims[2]));
    }
    if value_dims != key_dims || key_dims[1] != num_heads || key_dims[3] != head_size {
        return Err(invalid(
            "Input 'key' and 'value' shall have same shape (batch_size, num_heads, kv_sequence_length, head_size)"
                .into(),
        ));
    }
    Ok((QkvFormat::QKVBsnhBnshBnsh, key_dims[2], value_dims[1] * value_dims[3]))
}

/// The original's `CheckPast`: `P` and `M` of the past keys and values of `(B, N, P or M, H)`.
fn check_past(
    past_key: &Tensor<'_>,
    past_value: &Tensor<'_>,
    past_seq_len: Option<&Tensor<'_>>,
    (batch_size, num_heads, head_size): (usize, usize, usize),
    past_present_share_buffer: bool,
) -> Result<(usize, usize), KernelError> {
    let k = past_key.shape().dims();
    let v = past_value.shape().dims();
    if k.len() != 4 {
        return Err(invalid(format!(
            "Input 'past_key' is expected to have 4 dimensions, got {}",
            k.len()
        )));
    }
    if v.len() != 4 {
        return Err(invalid(format!(
            "Input 'past_value' is expected to have 4 dimensions, got {}",
            v.len()
        )));
    }
    for (name, dims) in [("past_key", k), ("past_value", v)] {
        if dims[0] != batch_size {
            return Err(invalid(format!(
                "Input '{name}' dimension 0 should be batch_size, got {}",
                dims[0]
            )));
        }
    }
    for (name, dims) in [("past_key", k), ("past_value", v)] {
        if dims[1] != num_heads {
            return Err(invalid(format!(
                "Input '{name}' dimension 1 should be same as number of heads, got {}",
                dims[1]
            )));
        }
    }
    if k[2] != v[2] {
        return Err(invalid(format!(
            "Input 'past_key' and 'past_value' shall have same dim 2 (past_sequence_length or \
             max_sequence_length). {} vs {}",
            k[2], v[2]
        )));
    }
    for (name, dims) in [("past_key", k), ("past_value", v)] {
        if dims[3] != head_size {
            return Err(invalid(format!(
                "Input '{name}' dimension 3 should be same as head_size, got {}",
                dims[3]
            )));
        }
    }
    if !past_present_share_buffer {
        return Ok((k[2], 0));
    }
    let max_sequence_length = k[2];
    let one_element =
        past_seq_len.filter(|t| t.shape().rank() <= 1 && matches!(t.shape().size(), Ok(1)));
    let Some(past_seq_len) = one_element else {
        return Err(invalid(
            "past_sequence_length tensor must be of one element when past_present_share_buffer is set"
                .into(),
        ));
    };
    let past_sequence_length = past_seq_len.as_slice::<i32>()?[0];
    match usize::try_from(past_sequence_length) {
        Ok(p) if p < max_sequence_length => Ok((p, max_sequence_length)),
        _ => Err(invalid(format!(
            "past_sequence_length must be non-negative and less than max_sequence_length \
             ({max_sequence_length}), got {past_sequence_length}"
        ))),
    }
}

/// The original's `GetMaskType`: the kind of `key_padding_mask`, `None` for a shape it does not know.
fn get_mask_type(
    dims: &[usize],
    batch_size: usize,
    sequence_length: usize,
    total_sequence_length: usize,
) -> Option<MaskType> {
    match dims {
        [n] if *n == batch_size => Some(MaskType::KeySeqLen1d),
        [n] if *n == 3 * batch_size + 2 => Some(MaskType::KeySeqLenStart1d),
        [b, t] if *b == batch_size && *t == total_sequence_length => Some(MaskType::KeyPadding2d),
        [b, s, t] if *b == batch_size && *s == sequence_length && *t == total_sequence_length => {
            Some(MaskType::Attention3d)
        }
        _ => None,
    }
}

/// The original's `CheckCacheIndirection`: the beam width of `cache_indirection` of `(B / W, W, M)`.
fn check_cache_indirection(
    dims: &[usize],
    batch_beam_size: usize,
    max_sequence_length: usize,
) -> Result<usize, KernelError> {
    if dims.len() != 3 {
        return Err(invalid(format!(
            "Input 'cache_indirection' is expected to have 3 dimensions, got {}",
            dims.len()
        )));
    }
    let num_beams = dims[1];
    if num_beams == 0 || i32::try_from(num_beams).is_err() {
        return Err(invalid(format!(
            "Input 'cache_indirection' dimension 1 should be num_beams, got {num_beams}"
        )));
    }
    // Require num_beams to evenly divide batch_beam_size, and dim 0 to be exactly batch_beam_size / num_beams.
    if !batch_beam_size.is_multiple_of(num_beams) || dims[0] != batch_beam_size / num_beams {
        return Err(invalid(format!(
            "Input 'cache_indirection' dimension 0 ({}) times dimension 1 (num_beams={num_beams}) must equal \
             batch_beam_size ({batch_beam_size})",
            dims[0]
        )));
    }
    if max_sequence_length > 0 && dims[2] != max_sequence_length {
        return Err(invalid(format!(
            "Input 'cache_indirection' dimension 2 should be same as (or less than) max_sequence_length, got {}",
            dims[2]
        )));
    }
    Ok(num_beams)
}

/// The original's `CheckInputs` for MultiHeadAttention.
///
/// # Errors
///
/// [`KernelError::Invalid`] with the original's message for an input of a shape the operator does not take.
pub(super) fn check_inputs(
    inputs: &MhaInputs<'_>,
    num_heads: usize,
    past_present_share_buffer: bool,
) -> Result<MhaParameters, KernelError> {
    let query_dims = inputs.query.shape().dims();
    let query_rank = query_dims.len();
    if query_rank != 3 && query_rank != 5 {
        return Err(invalid(format!(
            "Input 'query' is expected to have 3 or 5 dimensions, got {query_rank}"
        )));
    }
    let batch_size = query_dims[0];
    let sequence_length = query_dims[1];
    let hidden_size = if query_rank == 3 { query_dims[2] } else { num_heads * query_dims[4] };
    let head_size = hidden_size / num_heads;
    let mut kv_sequence_length = sequence_length;
    let mut v_hidden_size = hidden_size;
    let qkv_format = match (inputs.key, inputs.value) {
        (Some(key), None) => {
            let (format, l) = check_q_kv(query_dims, key.shape().dims(), num_heads, head_size)?;
            kv_sequence_length = l;
            format
        }
        (Some(key), Some(value)) => {
            let (format, l, dv) = check_q_k_v(
                query_dims,
                key.shape().dims(),
                value.shape().dims(),
                num_heads,
                head_size,
            )?;
            kv_sequence_length = l;
            v_hidden_size = dv;
            format
        }
        (None, None) => check_qkv(query_dims)?,
        (None, Some(_)) => {
            return Err(invalid("Input 'value' shall absent when 'key' is absent".into()));
        }
    };

    let (past_sequence_length, max_sequence_length) = match (inputs.past_key, inputs.past_value) {
        (Some(k), Some(v)) => check_past(
            k,
            v,
            inputs.past_sequence_length,
            (batch_size, num_heads, head_size),
            past_present_share_buffer,
        )?,
        (None, None) => (0, 0),
        _ => {
            return Err(invalid(
                "Input 'past_key' and 'past_value' shall be both present or both absent".into(),
            ));
        }
    };

    if qkv_format == QkvFormat::QkvBs3nh {
        return Err(invalid(
            "Packed qkv of 3D BS3NH format is not support by MultiHeadAttention".into(),
        ));
    }
    if qkv_format == QkvFormat::QKvBsnhBsn2h && inputs.bias.is_some() {
        return Err(invalid("Input 'bias' shall be empty when packed kv is used".into()));
    }
    if let Some(bias) = inputs.bias {
        let bias_dims = bias.shape().dims();
        if bias_dims.len() != 1 {
            return Err(invalid(format!(
                "Input 'bias' is expected to have 1 dimension, got {}",
                bias_dims.len()
            )));
        }
        if bias_dims[0] != 2 * hidden_size + v_hidden_size {
            // The original reports the rank of the bias here, not its length.
            return Err(invalid(format!(
                "Input 'bias' length is expected to be 2 * hidden_size + hidden_size_v, got {}",
                bias_dims.len()
            )));
        }
    }

    if past_present_share_buffer && kv_sequence_length > max_sequence_length - past_sequence_length
    {
        return Err(invalid(format!(
            "past_sequence_length ({past_sequence_length}) plus kv_sequence_length ({kv_sequence_length}) must \
             not exceed max_sequence_length ({max_sequence_length})."
        )));
    }

    let total_sequence_length = past_sequence_length + kv_sequence_length;
    let mask_type = match inputs.key_padding_mask {
        None => MaskType::None,
        Some(mask) => {
            get_mask_type(mask.shape().dims(), batch_size, sequence_length, total_sequence_length)
                .ok_or_else(|| invalid("Input 'key_padding_mask' shape is not expected.".into()))?
        }
    };
    let attention_bias_dims = inputs.attention_bias.map_or(&[][..], |t| t.shape().dims());
    if inputs.attention_bias.is_some() {
        check_attention_bias(
            attention_bias_dims,
            batch_size,
            num_heads,
            sequence_length,
            total_sequence_length,
        )?;
    }
    let beam_width = match inputs.cache_indirection {
        Some(cache) => {
            check_cache_indirection(cache.shape().dims(), batch_size, max_sequence_length)?
        }
        None => 0,
    };
    Ok(MhaParameters {
        batch_size,
        sequence_length,
        past_sequence_length,
        kv_sequence_length,
        total_sequence_length,
        max_sequence_length: if past_present_share_buffer {
            max_sequence_length
        } else {
            total_sequence_length
        },
        hidden_size,
        v_hidden_size,
        head_size: hidden_size / num_heads,
        v_head_size: v_hidden_size / num_heads,
        past_present_share_buffer,
        mask_type,
        broadcast_attn_bias_dim_0: attention_bias_dims.first() == Some(&1),
        broadcast_attn_bias_dim_1: attention_bias_dims.get(1) == Some(&1),
        qkv_format,
        beam_width,
    })
}

/// The original's `CheckAttentionBias`: `attention_bias` of shape `(B or 1, N or 1, S, T)`.
pub(super) fn check_attention_bias(
    dims: &[usize],
    batch_size: usize,
    num_heads: usize,
    sequence_length: usize,
    total_sequence_length: usize,
) -> Result<(), KernelError> {
    if dims.len() != 4 {
        return Err(invalid(format!(
            "Input 'attention_bias' is expected to have 4 dimensions, got {}",
            dims.len()
        )));
    }
    if dims[0] != batch_size && dims[0] != 1 {
        return Err(invalid(format!(
            "Input 'attention_bias' dimension 0 should be batch_size or 1, got {}",
            dims[0]
        )));
    }
    if dims[1] != num_heads && dims[1] != 1 {
        return Err(invalid(format!(
            "Input 'attention_bias' dimension 1 should be same as number of heads or 1, got {}",
            dims[1]
        )));
    }
    if dims[2] != sequence_length {
        return Err(invalid(format!(
            "Input 'attention_bias' dimension 2 should be same as sequence_length, got {}",
            dims[2]
        )));
    }
    if dims[3] != total_sequence_length {
        return Err(invalid(format!(
            "Input 'attention_bias' dimension 3 should be same as total_sequence_length, got {}",
            dims[3]
        )));
    }
    Ok(())
}
