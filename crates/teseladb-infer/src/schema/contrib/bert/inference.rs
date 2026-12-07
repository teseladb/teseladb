// Origin: 4cf409862292fb3ed7660e34067199ab5215b30d49b3e8f8ec8678711bc8d8bb
// Origin: ad678ae1ee3b89c43acb6224389a25a383fb264830c7d8ecc918a1451d4e26c7
// Origin: 8871e8ca77bd410b40786513fb37dad3453460e9d55cc8fb074ee307c542c4f3
//! The inference functions of the original's own operators of the family `bert`, from their schemas and from its
//! shared functions for attention, embedding and skip normalization.
//!
//! The original reads a dimension of no fixed size as 0 where it takes its value (`dim_value()`), and reads a shape it
//! has not checked as empty; the translation keeps both readings, so that a model infers what it infers there.

use crate::shape::symbolic::{self, fail};
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The original's `QKOutputType::NO_OUTPUT`: no output of the products of queries and keys.
const QK_NO_OUTPUT: i64 = 0;
/// The original's `kMaxStateWindow`: the largest window of states `LinearAttention` keeps.
const MAX_STATE_WINDOW: i64 = 8;
/// Index of `past_key` of `MultiHeadAttention`.
const MHA_PAST_KEY: usize = 6;
/// Index of `past_key` of `GroupQueryAttention`.
const GQA_PAST_KEY: usize = 3;
/// Index of `past` of `Attention`.
const ATTENTION_PAST: usize = 4;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, _since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match name {
        "Attention" => attention,
        "EmbedLayerNormalization" => embed_layer_normalization,
        "FastGelu" => first_input,
        "GroupQueryAttention" => group_query_attention,
        "LinearAttention" => linear_attention,
        "MRotaryEmbedding" | "RotaryEmbedding" => rotary_embedding,
        "MultiHeadAttention" => multi_head_attention,
        "SkipLayerNormalization" | "SkipSimplifiedLayerNormalization" => skip_layer_normalization,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

/// The size of a dimension as the original's `dim_value()` reads it: 0 when it has none.
fn size(d: &Dim) -> i64 {
    symbolic::value(d).unwrap_or(0)
}

/// The shape of input `i` as the original's `getInputShape` gives it: empty when unknown.
fn shape_or_empty(ctx: &InferenceContext<'_, '_>, i: usize) -> Vec<Dim> {
    ctx.optional_input_shape(i).map(<[Dim]>::to_vec).unwrap_or_default()
}

fn first_input(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()
}

fn rotary_embedding(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    ctx.propagate_shape(0, 0);
    Ok(())
}

fn attention(ctx: Ctx<'_, '_, '_>) -> Res {
    attention_shape(ctx, ATTENTION_PAST)
}

/// The original's `AttentionTypeAndShapeInference`, shared by `Attention` and `QAttention`.
pub(crate) fn attention_shape(ctx: Ctx<'_, '_, '_>, past: usize) -> Res {
    let typed_from = if ctx.has_input_shape(2) { 2 } else { 0 };
    ctx.propagate_elem(typed_from, 0)?;
    if ctx.num_outputs() > 1 {
        ctx.propagate_elem(typed_from, 1)?;
    }
    if !(ctx.has_input_shape(0) && ctx.has_input_shape(2)) {
        return Ok(());
    }
    let input = ctx.input_shape(0)?.to_vec();
    if input.len() != 3 {
        return Err(fail("Inputs 0 shall be 3 dimensions"));
    }
    let bias = ctx.input_shape(2)?.to_vec();
    if bias.len() != 1 {
        return Err(fail("Invalid bias shape"));
    }
    let sizes = ctx.attr_ints("qkv_hidden_sizes").unwrap_or_default();
    let v_hidden_size = match sizes.as_slice() {
        [] => size(&bias[0]) / 3,
        [_, _, v] => *v,
        _ => return Err(fail("qkv_hidden_sizes should have 3 elements")),
    };
    let mut out = input.clone();
    out[2] = symbolic::dim(v_hidden_size);
    ctx.set_shape(0, out);
    if ctx.num_outputs() > 1 && ctx.has_input_shape(past) {
        let past_dims = ctx.input_shape(past)?.to_vec();
        if past_dims.len() != 5 {
            return Err(fail("The past input shall be 5 dimensions"));
        }
        if ctx.attr_int("past_present_share_buffer", 0) != 0 {
            ctx.propagate_elem(past, 1)?;
        } else if let (Some(seq), Some(past_seq)) =
            (symbolic::value(&input[1]), symbolic::value(&past_dims[3]))
        {
            let mut present = past_dims;
            present[3] = symbolic::dim(seq + past_seq);
            ctx.set_shape(1, present);
        }
    }
    Ok(())
}

fn multi_head_attention(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let mut sequence_length = 0;
    if let Some(query) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) {
        if query.len() != 3 && query.len() != 5 {
            return Err(fail("Inputs 0 (query) shall be 3 or 5 dimensions"));
        }
        if query.len() == 5 {
            let hidden = symbolic::mul(&query[2], &query[4]);
            ctx.set_shape(0, vec![query[0].clone(), query[1].clone(), hidden]);
        } else if let Some(value) = ctx.optional_input_shape(2).map(<[Dim]>::to_vec) {
            if value.len() != 3 && value.len() != 4 {
                return Err(fail("Inputs 2 (value) shall be 3 or 4 dimensions"));
            }
            let hidden = if value.len() == 3 {
                sequence_length = size(&value[1]);
                value[2].clone()
            } else {
                symbolic::mul(&value[1], &value[3])
            };
            ctx.set_shape(0, vec![query[0].clone(), query[1].clone(), hidden]);
        } else if ctx.optional_input_shape(1).is_some_and(|k| k.len() == 5) {
            ctx.propagate_shape_and_type_from_first_input()?;
        }
    }
    if ctx.num_outputs() > 2 && ctx.has_input_shape(MHA_PAST_KEY) {
        let past = ctx.input_shape(MHA_PAST_KEY)?.to_vec();
        if past.len() != 4 {
            return Err(fail("The past_key input shall be 4 dimensions"));
        }
        // The past key (input 6) has a shape here: with that of the past length (input 8) the buffers are shared.
        let shared = ctx.attr_int("past_present_share_buffer", 0) != 0 || ctx.has_input_shape(8);
        if shared {
            ctx.propagate_elem(MHA_PAST_KEY, 1)?;
            ctx.propagate_elem(MHA_PAST_KEY + 1, 2)?;
        } else if sequence_length > 0
            && let Some(past_seq) = symbolic::value(&past[2])
        {
            let mut present = past;
            present[2] = symbolic::dim(sequence_length + past_seq);
            ctx.set_shape(1, present.clone());
            ctx.set_shape(2, present);
        }
    }
    Ok(())
}

/// The original reads `total_sequence_length` with `ParseData<int32_t>`.
fn total_sequence_length(ctx: &InferenceContext<'_, '_>) -> Result<i64, InferenceFailure> {
    let Some(data) = ctx.input_data(6) else { return Ok(0) };
    if data.dtype != DataType::I32 {
        let name = ctx.names.get(6).copied().flatten().unwrap_or("");
        return Err(fail(format!(
            "ParseData type mismatch for tensor: {name}. Expected:int32 Actual:{}",
            data.dtype.name()
        )));
    }
    match data.ints().as_deref() {
        Some(&[value]) => Ok(value),
        _ => Err(fail("total_sequence_length input must contain a single element")),
    }
}

fn group_query_attention(ctx: Ctx<'_, '_, '_>) -> Res {
    let qk_output = (ctx.num_outputs() > 3).then_some(3);
    // A windowed cache keeps the past buffer's own length; otherwise the present grows with the total length.
    let max_buffer = ctx.attr_int("sliding_window_cache", 0) == 1;
    group_query_attention_shape(ctx, GQA_PAST_KEY, max_buffer, qk_output)
}

/// The original's `BaseGroupQueryAttentionTypeAndShapeInference` as `GroupQueryAttention` calls it: with the past
/// and present buffers of one size (`max_buffer`) or of the total length.
fn group_query_attention_shape(
    ctx: Ctx<'_, '_, '_>,
    past_key: usize,
    max_buffer: bool,
    qk_output: Option<usize>,
) -> Res {
    ctx.propagate_elem(0, 0)?;
    if ctx.num_outputs() >= 3 {
        let from = if ctx.input_type(past_key).is_some() { past_key } else { 0 };
        ctx.propagate_elem(from, 1)?;
        ctx.propagate_elem(if from == 0 { 0 } else { past_key + 1 }, 2)?;
    }
    let num_heads = ctx.attr_int("num_heads", 0);
    let kv_num_heads = ctx.attr_int("kv_num_heads", 0);
    let mut kv_sequence_length = -1;
    if let Some(query) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) {
        if query.len() != 3 {
            return Err(fail("Inputs 0 (query) shall be 3 dimensions"));
        }
        // A value that is given but of no known shape is not a packed QKV.
        if ctx.has_input(2) {
            ctx.propagate_shape(0, 0);
            let value = shape_or_empty(ctx, 2);
            if value.len() == 3
                && let Some(v) = symbolic::value(&value[1])
            {
                kv_sequence_length = v;
            }
        } else {
            if num_heads <= 0 || kv_num_heads <= 0 {
                return Err(fail("num_heads and kv_num_heads must be positive."));
            }
            if kv_num_heads > (i64::MAX - num_heads) / 2 {
                return Err(fail("num_heads + 2 * kv_num_heads must not overflow."));
            }
            let grouped_heads = num_heads + 2 * kv_num_heads;
            let hidden = match symbolic::value(&query[2]) {
                Some(hidden_size) if hidden_size % grouped_heads != 0 => {
                    return Err(fail(
                        "Packed query hidden size must be divisible by the grouped head count.",
                    ));
                }
                Some(hidden_size) => symbolic::dim(hidden_size / grouped_heads * num_heads),
                None => Dim::Unknown,
            };
            ctx.set_shape(0, vec![query[0].clone(), query[1].clone(), hidden]);
            if let Some(v) = symbolic::value(&query[1]) {
                kv_sequence_length = v;
            }
        }
    }
    if ctx.num_outputs() < 3 {
        return Ok(());
    }
    let total = total_sequence_length(ctx)?;
    if ctx.has_input_shape(past_key) {
        let past = ctx.input_shape(past_key)?.to_vec();
        if past.len() != 4 {
            return Err(fail("The past_key input shall be 4 dimensions"));
        }
        if max_buffer {
            ctx.propagate_shape(past_key, 1);
            ctx.propagate_shape(past_key + 1, 2);
        } else {
            let past_seq = symbolic::value(&past[2]);
            let length = match past_seq {
                Some(p) if total > 0 => Dim::Value(usize::try_from(total.max(p)).unwrap_or(0)),
                Some(0) if ctx.num_inputs() > 6 => Dim::Unknown,
                _ => past[2].clone(),
            };
            let present = vec![past[0].clone(), past[1].clone(), length, past[3].clone()];
            ctx.set_shape(1, present.clone());
            ctx.set_shape(2, present);
        }
        if let Some(qk) = qk_output {
            qk_output_shape(ctx, qk, total, num_heads)?;
        }
    } else if let Some(query) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec)
        && num_heads > 0
        && kv_num_heads > 0
        // A query of a shape has three dimensions: the check above refuses another rank.
        && let Some(hidden) = symbolic::value(&query[2])
    {
        let head_size = if ctx.has_input(2) {
            hidden / num_heads
        } else {
            hidden / (num_heads + 2 * kv_num_heads)
        };
        if head_size > 0 {
            let length = if total > 0 {
                symbolic::dim(total)
            } else if kv_sequence_length > 0 {
                symbolic::dim(kv_sequence_length)
            } else {
                query[1].clone()
            };
            let present = vec![
                query[0].clone(),
                symbolic::dim(kv_num_heads),
                length,
                symbolic::dim(head_size),
            ];
            ctx.set_shape(1, present.clone());
            ctx.set_shape(2, present);
        }
    }
    Ok(())
}

/// The optional output of the products of queries and keys of `GroupQueryAttention`.
fn qk_output_shape(ctx: Ctx<'_, '_, '_>, qk: usize, total: i64, num_heads: i64) -> Res {
    let supplied = ctx.has_output(qk);
    let qk_output = ctx.attr_int("qk_output", QK_NO_OUTPUT);
    if qk_output == QK_NO_OUTPUT && supplied {
        return Err(fail(
            "Output QK buffer was provided but qk_output attribute was not configured",
        ));
    }
    if qk_output != QK_NO_OUTPUT && !supplied {
        return Err(fail(
            "Output QK buffer was not provided but qk_output attribute was configured",
        ));
    }
    if supplied && ctx.has_input_shape(0) && total > 0 && num_heads > 0 {
        ctx.propagate_elem(0, qk)?;
        let query = ctx.input_shape(0)?.to_vec();
        if symbolic::value(&query[0]).is_some() && symbolic::value(&query[1]).is_some() {
            ctx.set_shape(
                qk,
                vec![
                    query[0].clone(),
                    symbolic::dim(num_heads),
                    query[1].clone(),
                    symbolic::dim(total),
                ],
            );
        }
    }
    Ok(())
}

fn linear_attention(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    ctx.propagate_elem(0, 1)?;
    let window = ctx.attr_int("state_window", 0);
    if !(0..=MAX_STATE_WINDOW).contains(&window) {
        return Err(fail(format!(
            "LinearAttention: state_window must be in [0, {MAX_STATE_WINDOW}], got {window}"
        )));
    }
    let q_heads = ctx.attr_int("q_num_heads", 0);
    let kv_heads = ctx.attr_int("kv_num_heads", 0);
    let known = ctx.has_input_shape(0) && ctx.has_input_shape(2) && q_heads > 0 && kv_heads > 0;
    if !known {
        if ctx.has_input_shape(3) {
            ctx.propagate_shape(3, 1);
        }
        return Ok(());
    }
    let query = ctx.input_shape(0)?.to_vec();
    let value = ctx.input_shape(2)?.to_vec();
    if query.len() < 3 {
        return Err(fail("LinearAttention: query must have rank >= 3"));
    }
    if value.len() < 3 {
        return Err(fail("LinearAttention: value must have rank >= 3"));
    }
    let d_v = symbolic::value(&value[2]).map(|v| v / kv_heads);
    let hidden = d_v.map_or(Dim::Unknown, |d| symbolic::dim(q_heads.max(kv_heads) * d));
    ctx.set_shape(0, vec![query[0].clone(), query[1].clone(), hidden]);
    let mut state = Vec::with_capacity(5);
    if window > 0 {
        state.push(symbolic::dim(window));
    }
    state.push(query[0].clone());
    state.push(symbolic::dim(kv_heads));
    state.push(symbolic::value(&query[2]).map_or(Dim::Unknown, |d| symbolic::dim(d / q_heads)));
    state.push(d_v.map_or(Dim::Unknown, symbolic::dim));
    ctx.set_shape(1, state);
    Ok(())
}

/// The original's `EmbedLayerNormalizationShapeInference`, shared by `EmbedLayerNormalization` and
/// `QEmbedLayerNormalization`.
pub(crate) fn embed_layer_normalization(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(2, 0)?;
    let mask_index_type = ctx.attr_int("mask_index_type", 1);
    if mask_index_type > 0 {
        ctx.propagate_elem(0, 1)?;
    }
    let Some(ids) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) else { return Ok(()) };
    if ids.len() != 2 {
        return Err(fail("input_ids shall be 2 dimensions"));
    }
    let has_segment = ctx.has_input_shape(1);
    if has_segment && shape_or_empty(ctx, 1).len() != 2 {
        return Err(fail("segment_ids input shall be 2 dimensions"));
    }
    let word = shape_or_empty(ctx, 2);
    let hidden = match word.as_slice() {
        [_, d] if size(d) > 0 => size(d),
        _ => {
            return Err(fail(
                "word_embedding should have 2 dimensions and dimension size is known.",
            ));
        }
    };
    let matches = |shape: &[Dim], rank: usize| {
        shape.len() == rank && symbolic::value(&shape[rank - 1]) == Some(hidden)
    };
    if !matches(&shape_or_empty(ctx, 3), 2) {
        return Err(fail(
            "position_embedding should have 2 dimensions, dimension size known, and same hidden size as \
             word_embedding.",
        ));
    }
    if has_segment && !matches(&shape_or_empty(ctx, 4), 2) {
        return Err(fail(
            "segment_embedding should have 2 dimensions, dimension size known, and same hidden size as \
             word_embedding.",
        ));
    }
    let gamma = shape_or_empty(ctx, 5);
    if !matches(&gamma, 1) {
        return Err(fail(
            "gamma should have 1 dimension, dimension size known, and same hidden size as word_embedding.",
        ));
    }
    if !matches(&shape_or_empty(ctx, 6), 1) {
        return Err(fail(
            "beta should have 1 dimension, dimension size known, and same hidden size as word_embedding.",
        ));
    }
    let out = vec![ids[0].clone(), ids[1].clone(), symbolic::dim(hidden)];
    ctx.set_shape(0, out.clone());
    if mask_index_type > 0 {
        ctx.set_shape(1, vec![ids[0].clone()]);
    }
    if ctx.num_outputs() > 2 {
        ctx.set_shape(2, out);
        ctx.propagate_elem(0, 2)?;
    }
    Ok(())
}

fn skip_layer_normalization(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()?;
    let outputs = ctx.num_outputs();
    for o in 1..outputs.min(3) {
        ctx.set_elem(o, DataType::F32)?;
    }
    if outputs > 3 {
        ctx.propagate_elem(0, 3)?;
    }
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let input = ctx.input_shape(0)?.to_vec();
    let Some(axis) = input.len().checked_sub(1) else {
        return Err(fail("SkipLayerNormalization: input must have rank >= 1"));
    };
    let mut stats = input;
    stats[axis] = Dim::Value(1);
    for o in 1..outputs.min(3) {
        ctx.set_shape(o, stats.clone());
    }
    if outputs > 3 {
        ctx.propagate_shape(0, 3);
    }
    Ok(())
}
