// Origin: be54862e89e30a3b12b3fedf4f4482c6867c44a28f627ed90e50dcb41affcedf
//! The checks of the inputs of GroupQueryAttention (026 T262), from the original's
//! `group_query_attention_helper.h`: the shapes of the query, key and value (or the packed QKV), of the past, of the
//! rotary caches, of `seqlens_k` and `total_sequence_length`, and of the optional inputs; they give the run's
//! [`GqaParameters`]. The original reads `total_sequence_length` and `seqlens_k` only when they are on the CPU; here
//! they always are.

use teseladb_infer::exec::KernelError;
use teseladb_infer::tensor::Tensor;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `GroupQueryAttentionParameters`, the fields the CPU kernel reads.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct GqaParameters {
    pub(super) batch_size: usize,
    /// The sequence length of the query.
    pub(super) sequence_length: usize,
    /// The sequence length of the key and value inputs.
    pub(super) kv_sequence_length: usize,
    /// The sequence length of the past buffers.
    pub(super) seqlen_past_kv_cache: usize,
    /// The sequence length of the present buffers.
    pub(super) seqlen_present_kv_cache: usize,
    pub(super) total_sequence_length: usize,
    pub(super) hidden_size: usize,
    pub(super) num_heads: usize,
    pub(super) head_size: usize,
    pub(super) kv_num_heads: usize,
    pub(super) rotary_dim: usize,
    pub(super) is_windowed_kv_cache: bool,
    /// The capacity of the windowed cache, 0 without one.
    pub(super) kv_cache_capacity: usize,
    pub(super) is_packed_qkv: bool,
    pub(super) is_subsequent_prompt: bool,
    pub(super) is_first_prompt: bool,
}

/// The inputs [`check_inputs`] reads.
pub(super) struct GqaInputs<'a> {
    pub(super) query: &'a Tensor<'a>,
    pub(super) key: Option<&'a Tensor<'a>>,
    pub(super) value: Option<&'a Tensor<'a>>,
    pub(super) past_key: Option<&'a Tensor<'a>>,
    pub(super) past_value: Option<&'a Tensor<'a>>,
    pub(super) cos_cache: Option<&'a Tensor<'a>>,
    pub(super) sin_cache: Option<&'a Tensor<'a>>,
    pub(super) seqlens_k: &'a Tensor<'a>,
    pub(super) total_seqlen: &'a Tensor<'a>,
}

/// The attributes [`check_inputs`] reads.
#[derive(Clone, Copy, Debug)]
pub(super) struct GqaAttributes {
    pub(super) num_heads: usize,
    pub(super) kv_num_heads: usize,
    pub(super) kv_cache_bit_width: usize,
    pub(super) sliding_window_cache: bool,
    pub(super) local_window_size: i64,
}

/// The sizes of the query, key and value.
#[derive(Default)]
struct QkvSizes {
    batch_size: usize,
    sequence_length: usize,
    kv_sequence_length: usize,
    q_hidden_size: usize,
    head_size: usize,
}

/// The original's `Check_Q_K_V`.
fn check_q_k_v(
    query: &Tensor<'_>,
    key: &Tensor<'_>,
    value: Option<&Tensor<'_>>,
    num_heads: usize,
    kv_num_heads: usize,
) -> Result<QkvSizes, KernelError> {
    let query_dims = query.shape().dims();
    if query_dims.len() != 3 {
        return Err(invalid(format!(
            "Input 'query' is expected to have 3 dimensions, got {}",
            query_dims.len()
        )));
    }
    let q_hidden_size = query_dims[2];
    let head_size = q_hidden_size / num_heads;
    if !head_size.is_multiple_of(8) {
        return Err(invalid(format!(
            "head_size must be a multiple of 8. Got head_size % 8 == {}",
            head_size % 8
        )));
    }
    let Some(value) = value else {
        return Err(invalid(
            "Input 'key' and 'value' shall be both present, or both absent in the case of packed qkv.",
        ));
    };
    let key_dims = key.shape().dims();
    if key_dims.len() != 3 {
        return Err(invalid(format!(
            "Input 'key' is expected to have 3 dimensions, got {}",
            key_dims.len()
        )));
    } else if query_dims[0] != key_dims[0] {
        return Err(invalid("Input 'query' and 'key' shall have same dim 0 (batch size)"));
    }
    let kv_hidden_size = key_dims[2];
    if kv_hidden_size % kv_num_heads != 0 {
        return Err(invalid(format!(
            "kv_hidden_size must be a multiple of kv_num_heads. Got kv_hidden_size % kv_num_heads == {}",
            kv_hidden_size % kv_num_heads
        )));
    } else if kv_hidden_size / kv_num_heads != head_size {
        return Err(invalid(format!(
            "kv_hidden_size / kv_num_heads must be equal to head_size. Got kv_hidden_size / kv_num_heads == {}",
            kv_hidden_size / kv_num_heads
        )));
    }
    let value_dims = value.shape().dims();
    if value_dims.len() != 3 {
        return Err(invalid(format!(
            "Input 'value' is expected to have 3 dimensions, got {}",
            value_dims.len()
        )));
    } else if query_dims[0] != value_dims[0] {
        return Err(invalid("Input 'query' and 'value' shall have same dim 0 (batch size)"));
    } else if key_dims[1] != value_dims[1] {
        return Err(invalid("Input 'key' and 'value' shall have same dim 1 (sequence length)"));
    } else if value_dims[2] != kv_hidden_size {
        return Err(invalid("Input 'value' is expected to have same hidden size as key."));
    }
    Ok(QkvSizes {
        batch_size: query_dims[0],
        sequence_length: query_dims[1],
        kv_sequence_length: key_dims[1],
        q_hidden_size,
        head_size,
    })
}

/// The original's `Check_QKV`, of a packed query, key and value.
fn check_qkv(
    packed_qkv: &Tensor<'_>,
    value: Option<&Tensor<'_>>,
    num_heads: usize,
    kv_num_heads: usize,
) -> Result<QkvSizes, KernelError> {
    let packed_dims = packed_qkv.shape().dims();
    if packed_dims.len() != 3 {
        return Err(invalid(format!(
            "Input 'query' is expected to have 3 dimensions, got {}",
            packed_dims.len()
        )));
    }
    let head_size = packed_dims[2] / (num_heads + 2 * kv_num_heads);
    if !head_size.is_multiple_of(8) {
        return Err(invalid(format!(
            "head_size must be a multiple of 8. Got head_size % 8 == {}",
            head_size % 8
        )));
    }
    if value.is_some() {
        return Err(invalid(
            "Input 'key' and 'value' shall be both present, or both absent in the case of packed qkv.",
        ));
    }
    Ok(QkvSizes {
        batch_size: packed_dims[0],
        sequence_length: packed_dims[1],
        kv_sequence_length: packed_dims[1],
        q_hidden_size: head_size * num_heads,
        head_size,
    })
}

/// The original's `CheckPast`: the past sequence length.
fn check_past(
    past_key: &Tensor<'_>,
    past_value: &Tensor<'_>,
    batch_size: usize,
    kv_num_heads: usize,
    head_size: usize,
    kv_cache_bit_width: usize,
) -> Result<usize, KernelError> {
    let past_key_dims = past_key.shape().dims();
    let past_value_dims = past_value.shape().dims();
    if past_key_dims.len() != 4 {
        return Err(invalid(format!(
            "Input 'past_key' is expected to have 4 dimensions, got {}",
            past_key_dims.len()
        )));
    }
    if past_value_dims.len() != 4 {
        return Err(invalid(format!(
            "Input 'past_value' is expected to have 4 dimensions, got {}",
            past_value_dims.len()
        )));
    }
    if past_key_dims[0] != batch_size {
        return Err(invalid(format!(
            "Input 'past_key' dimension 0 should be batch_size, got {}",
            past_key_dims[0]
        )));
    }
    if past_value_dims[0] != batch_size {
        return Err(invalid(format!(
            "Input 'past_value' dimension 0 should be batch_size, got {}",
            past_value_dims[0]
        )));
    }
    if past_key_dims[2] != past_value_dims[2] {
        return Err(invalid(format!(
            "BNSH Input 'past_key' and 'past_value' should have same dimension 2 (max sequencelength or past \
             sequence length), got {}",
            past_key_dims[1]
        )));
    }
    if past_key_dims[1] != kv_num_heads {
        return Err(invalid("Input 'past_key' shall have kv_num_heads"));
    }
    if past_value_dims[1] != kv_num_heads {
        return Err(invalid("Input 'past_value' shall have kv_num_heads"));
    }
    // Packed head dimension: the bits of a head over the bits of an element of the cache.
    let packed_head_size = if kv_cache_bit_width == 0 {
        head_size
    } else {
        head_size * kv_cache_bit_width / (past_key.dtype().size() * 8)
    };
    if past_key_dims[3] != packed_head_size {
        return Err(invalid(format!(
            "Input 'past_key' dimension 3 should match the packed KV head dimension, got {} expected {}",
            past_key_dims[3], packed_head_size
        )));
    }
    if past_value_dims[3] != packed_head_size {
        return Err(invalid(format!(
            "Input 'past_value' dimension 3 should match the packed KV head dimension, got {} expected {}",
            past_value_dims[3], packed_head_size
        )));
    }
    Ok(past_key_dims[2])
}

/// The original's `CheckRotaryCaches`: the rotary dimension.
fn check_rotary_caches(
    cos_cache: &Tensor<'_>,
    sin_cache: &Tensor<'_>,
    head_size: usize,
    total_sequence_length: usize,
) -> Result<usize, KernelError> {
    let cos_dims = cos_cache.shape().dims();
    let sin_dims = sin_cache.shape().dims();
    if cos_dims != sin_dims {
        return Err(invalid(format!(
            "cos_cache and sin_cache must have the same shape. Got cos_cache shape {cos_dims:?} and sin_cache \
             shape {sin_dims:?}."
        )));
    }
    if cos_dims.len() != 2 {
        return Err(invalid("cos_cache and sin_cache must have 2 dimensions."));
    }
    if !head_size.is_multiple_of(16) {
        return Err(invalid(format!(
            "head_size shall be a multiple of 16. Got head_size % 16 == {}",
            head_size % 16
        )));
    }
    if cos_dims[0] < total_sequence_length {
        return Err(invalid("cos_cache dimension 0 shall not be less than total_sequence_length."));
    }
    if cos_dims[1] > (head_size / 16) * 8 || cos_dims[1] % 8 != 0 {
        return Err(invalid("cos_cache dimension 1 must be <= head_size / 2 and a multiple of 8."));
    }
    Ok(cos_dims[1] * 2)
}

/// The original's check that `seqlens_k` has `batch_size` elements, each of its dimensions 1 or `batch_size`.
fn check_seqlens_k_shape(seqlens_k: &Tensor<'_>, batch_size: usize) -> Result<(), KernelError> {
    let dims = seqlens_k.shape().dims();
    if dims.is_empty() {
        return Err(invalid("seqlens_k must be at least 1D, got scalar."));
    }
    let size: usize = dims.iter().product();
    if size != batch_size {
        return Err(invalid(format!(
            "seqlens_k must have batch_size ({batch_size}) elements, got {size}."
        )));
    }
    for (i, &d) in dims.iter().enumerate() {
        if d != 1 && d != batch_size {
            return Err(invalid(format!(
                "seqlens_k has unexpected shape. Each dimension must be 1 or batch_size ({batch_size}), got \
                 dim[{i}] = {d}."
            )));
        }
    }
    Ok(())
}

/// The original's `total_sequence_length` check: a positive value of one element.
fn total_sequence_length(total_seqlen: &Tensor<'_>) -> Result<usize, KernelError> {
    let dims = total_seqlen.shape().dims();
    if !(dims.is_empty() || (dims.len() == 1 && dims[0] == 1)) {
        return Err(invalid("total_sequence_length tensor must be of one element."));
    }
    let value = total_seqlen.as_slice::<i32>().map_err(|e| invalid(e.to_string()))?[0];
    if value <= 0 {
        return Err(invalid(format!("total_sequence_length must be positive, got {value}.")));
    }
    Ok(value as usize)
}

/// The original's check of a non-windowed cache: the total length is the past plus the new keys (a dynamic
/// cache) or fits in the past buffer (a static cache), and never falls below the new keys.
fn check_cache_layout(
    total_sequence_length: usize,
    past_sequence_length: usize,
    kv_sequence_length: usize,
) -> Result<(), KernelError> {
    if total_sequence_length < kv_sequence_length {
        return Err(invalid(format!(
            "total_sequence_length must be at least kv_sequence_length for a non-sliding cache. Got \
             {total_sequence_length} and {kv_sequence_length}."
        )));
    }
    if total_sequence_length > past_sequence_length
        && total_sequence_length - kv_sequence_length != past_sequence_length
    {
        return Err(invalid(format!(
            "total_sequence_length must equal past_sequence_length + kv_sequence_length for a dynamic cache, or \
             be no greater than past_sequence_length for a static cache. Got \
             total_sequence_length={total_sequence_length}, past_sequence_length={past_sequence_length}, \
             kv_sequence_length={kv_sequence_length}."
        )));
    }
    Ok(())
}

/// The original's windowed-cache checks: the capacity of the cache.
fn check_windowed_cache(
    attributes: &GqaAttributes,
    has_past: bool,
    sizes: &QkvSizes,
    past_sequence_length: usize,
) -> Result<usize, KernelError> {
    if attributes.local_window_size <= 0 {
        return Err(invalid("sliding_window_cache=1 requires local_window_size > 0."));
    }
    if !has_past {
        return Err(invalid(
            "sliding_window_cache=1 requires past_key and past_value to be present.",
        ));
    }
    if sizes.kv_sequence_length == 0 {
        return Err(invalid(
            "sliding_window_cache=1 is not supported when kv_sequence_length == 0 (shared KV).",
        ));
    }
    let head_size = sizes.head_size;
    if attributes.kv_cache_bit_width == 8 && !head_size.is_multiple_of(16) {
        return Err(invalid(format!(
            "sliding_window_cache: head_size ({head_size}) must be a multiple of 16 for an 8-bit KV cache."
        )));
    }
    if attributes.kv_cache_bit_width == 4 && !head_size.is_multiple_of(32) {
        return Err(invalid(format!(
            "sliding_window_cache: head_size ({head_size}) must be a multiple of 32 for a 4-bit KV cache."
        )));
    }
    if (past_sequence_length as i64) < attributes.local_window_size {
        return Err(invalid(format!(
            "sliding_window_cache: KV cache capacity ({past_sequence_length}) must be at least local_window_size \
             ({}).",
            attributes.local_window_size
        )));
    }
    Ok(past_sequence_length)
}

/// The original's `CheckInputs` of the CPU kernel.
pub(super) fn check_inputs(
    inputs: &GqaInputs<'_>,
    attributes: &GqaAttributes,
) -> Result<GqaParameters, KernelError> {
    let (num_heads, kv_num_heads) = (attributes.num_heads, attributes.kv_num_heads);
    if num_heads % kv_num_heads != 0 {
        return Err(invalid(format!(
            "num_heads must be a multiple of kv_num_heads. Got num_heads % kv_num_heads == {}",
            num_heads % kv_num_heads
        )));
    }
    let bit_width = attributes.kv_cache_bit_width;
    if bit_width != 0 && bit_width != 4 && bit_width != 8 {
        return Err(invalid(format!(
            "kv_cache_bit_width must be 0, 4 or 8. Got kv_cache_bit_width == {bit_width}"
        )));
    }
    let is_packed_qkv = inputs.key.is_none();
    let sizes = match inputs.key {
        Some(key) => check_q_k_v(inputs.query, key, inputs.value, num_heads, kv_num_heads)?,
        None => check_qkv(inputs.query, inputs.value, num_heads, kv_num_heads)?,
    };
    let (batch_size, sequence_length) = (sizes.batch_size, sizes.sequence_length);

    let past_sequence_length = match (inputs.past_key, inputs.past_value) {
        (Some(past_key), Some(past_value)) => {
            let past = check_past(
                past_key,
                past_value,
                batch_size,
                kv_num_heads,
                sizes.head_size,
                bit_width,
            )?;
            // With a past, the key may be empty (shared KV: the past holds every key).
            if sizes.kv_sequence_length != sequence_length && sizes.kv_sequence_length != 0 {
                return Err(invalid(format!(
                    "query and key must have the same sequence length when past_key is provided, or key sequence \
                     length must be 0 for shared KV (no new KV to append). Got sequence_length={sequence_length}, \
                     kv_sequence_length={}",
                    sizes.kv_sequence_length
                )));
            }
            past
        }
        (None, None) => {
            if sizes.kv_sequence_length != sequence_length {
                return Err(invalid(format!(
                    "query and key must have the same sequence length when past_key is not provided. Got \
                     sequence_length={sequence_length}, kv_sequence_length={}",
                    sizes.kv_sequence_length
                )));
            }
            0
        }
        _ => {
            return Err(invalid(
                "Input 'past_key' and 'past_value' shall be both present or both absent.",
            ));
        }
    };

    check_seqlens_k_shape(inputs.seqlens_k, batch_size)?;
    let total_sequence_length = total_sequence_length(inputs.total_seqlen)?;
    if !attributes.sliding_window_cache {
        check_cache_layout(total_sequence_length, past_sequence_length, sizes.kv_sequence_length)?;
    }
    let mut present_sequence_length = total_sequence_length.max(past_sequence_length);

    let mut kv_cache_capacity = 0;
    if attributes.sliding_window_cache {
        let has_past = inputs.past_key.is_some() && inputs.past_value.is_some();
        kv_cache_capacity =
            check_windowed_cache(attributes, has_past, &sizes, past_sequence_length)?;
        present_sequence_length = past_sequence_length;
    }

    let mut rotary_dim = 0;
    match (inputs.cos_cache, inputs.sin_cache) {
        (Some(cos_cache), Some(sin_cache)) => {
            rotary_dim =
                check_rotary_caches(cos_cache, sin_cache, sizes.head_size, total_sequence_length)?;
            // The positions derived from seqlens_k index the caches, which have the same shape.
            let max_seq = cos_cache.shape().dims()[0];
            let seqlens = inputs.seqlens_k.as_slice::<i32>().map_err(|e| invalid(e.to_string()))?;
            for (b, &k) in seqlens.iter().enumerate().take(batch_size) {
                if k < 0 || k as usize >= max_seq {
                    return Err(invalid(format!(
                        "seqlens_k[{b}] = {k} is out of range for rotary cache dimension 0 ({max_seq})"
                    )));
                }
            }
        }
        (None, None) => {}
        _ => {
            return Err(invalid(
                "Input 'cos_cache' and 'sin_cache' shall be both present or both absent.",
            ));
        }
    }

    let mut is_subsequent_prompt = false;
    if sequence_length > 1 && sequence_length != total_sequence_length {
        if batch_size != 1 {
            return Err(invalid(
                "batch_size must be 1 when sequence_length > 1 and past context is given.",
            ));
        }
        is_subsequent_prompt = true;
    }
    let is_first_prompt = sequence_length == total_sequence_length;
    if !is_subsequent_prompt && !is_first_prompt && sequence_length != 1 {
        return Err(invalid("sequence_length shall be 1 when it is not prompt."));
    }

    Ok(GqaParameters {
        batch_size,
        sequence_length,
        kv_sequence_length: sizes.kv_sequence_length,
        seqlen_past_kv_cache: past_sequence_length,
        seqlen_present_kv_cache: present_sequence_length,
        total_sequence_length,
        hidden_size: sizes.q_hidden_size,
        num_heads,
        head_size: sizes.head_size,
        kv_num_heads,
        rotary_dim,
        is_windowed_kv_cache: attributes.sliding_window_cache,
        kv_cache_capacity,
        is_packed_qkv,
        is_subsequent_prompt,
        is_first_prompt,
    })
}

/// The original's `CheckCustomAttentionInputs`.
pub(super) fn check_custom_attention_inputs(
    position_ids: Option<&Tensor<'_>>,
    attention_bias: Option<&Tensor<'_>>,
    head_sink: Option<&Tensor<'_>>,
    parameters: &GqaParameters,
) -> Result<(), KernelError> {
    if let Some(position_ids) = position_ids {
        let dims = position_ids.shape().dims();
        if dims.len() != 2 {
            return Err(invalid("position_ids must be a 2D tensor"));
        }
        if dims[0] != parameters.batch_size {
            return Err(invalid(format!(
                "position_ids dimension 0 must be equal to the batch size, got {}",
                dims[0]
            )));
        }
        if dims[1] < parameters.sequence_length {
            return Err(invalid(format!(
                "position_ids dimension 1 must be at least sequence length, got {}",
                dims[1]
            )));
        }
    }
    if let Some(attention_bias) = attention_bias {
        if parameters.is_windowed_kv_cache {
            return Err(invalid(
                "attention_bias with sliding_window_cache is not implemented in GroupQueryAttention.",
            ));
        }
        let dims = attention_bias.shape().dims();
        if dims.len() != 4 {
            return Err(invalid(format!(
                "attention_bias must be a 4D tensor, got {} dimensions",
                dims.len()
            )));
        }
        if dims[0] != parameters.batch_size && dims[0] != 1 {
            return Err(invalid(format!(
                "attention_bias dimension 0 must be equal to the batch size or 1, got {}",
                dims[0]
            )));
        }
        if dims[1] != parameters.num_heads && dims[1] != 1 {
            return Err(invalid(format!(
                "attention_bias dimension 1 must be equal to the num heads or 1, got {}",
                dims[1]
            )));
        }
        if dims[2] != parameters.sequence_length {
            return Err(invalid(format!(
                "attention_bias dimension 2 must be equal to the sequence length, got {}",
                dims[2]
            )));
        }
        if dims[3] != parameters.total_sequence_length {
            return Err(invalid(format!(
                "attention_bias dimension 3 must be equal to total_sequence_length, got {}",
                dims[3]
            )));
        }
    }
    if let Some(head_sink) = head_sink {
        let dims = head_sink.shape().dims();
        if dims.len() != 1 {
            return Err(invalid("head_sink must be a 1D tensor"));
        }
        if dims[0] != parameters.num_heads {
            return Err(invalid(format!(
                "head_sink dimension 0 must be equal to the num heads, got {}",
                dims[0]
            )));
        }
    }
    Ok(())
}

/// The original's `QKOutputType`: no output, the scores before the softmax, or after it.
pub(super) const QK_OUTPUT_TYPES: [i64; 3] = [0, 1, 2];

/// The original's `CheckOutputs`.
pub(super) fn check_outputs(has_output_qk: bool, qk_output: i64) -> Result<(), KernelError> {
    if !QK_OUTPUT_TYPES.contains(&qk_output) {
        return Err(invalid(format!("qk_output attribute received unsupported value {qk_output}")));
    }
    if qk_output != QK_OUTPUT_TYPES[0] && !has_output_qk {
        return Err(invalid(
            "qk_output attribute was configured but output buffer was not provided",
        ));
    }
    Ok(())
}
