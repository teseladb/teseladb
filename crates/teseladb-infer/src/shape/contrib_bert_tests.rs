//! The inference of the attention, embedding and skip normalization operators of the original's family `bert` (026
//! T374): each refusal with its exact message, and the shapes it leaves unknown when an input has none.

use teseladb_names::ONNX_DOMAIN_CONTRIB as MS;

use super::tests::{OneNode, fixed};
use crate::tensor::{DataType, Dim};

const F32: DataType = DataType::F32;
const I32: DataType = DataType::I32;
const I64: DataType = DataType::I64;

type Out = Option<(DataType, Option<Vec<Dim>>)>;

fn some(dims: &[usize]) -> Out {
    Some((F32, fixed(dims)))
}

fn typed(dtype: DataType) -> Out {
    Some((dtype, None))
}

fn dims(d: &[Option<usize>]) -> Option<Vec<Dim>> {
    Some(d.iter().map(|v| v.map_or(Dim::Unknown, Dim::Value)).collect())
}

#[track_caller]
fn refused(node: &OneNode, message: &str) {
    assert_eq!(node.infer().expect_err("refused").message, message);
}

#[track_caller]
fn infers(node: &OneNode) -> Vec<Out> {
    node.infer().expect("infers")
}

/// An `Attention` of `input`, weights `[4, 12]`, `bias` and `past`, with an output and a present.
fn attention(input: Option<Vec<Dim>>, bias: Option<&[usize]>, past: Option<Vec<Dim>>) -> OneNode {
    let node = OneNode::new(MS, "Attention").input_dims("input", F32, input).input(
        "weights",
        F32,
        &[4, 12],
    );
    let node = match bias {
        Some(b) => node.input("bias", F32, b),
        None => node.input_dims("bias", F32, None),
    };
    let node = match past {
        Some(p) => node.missing().input_dims("past", F32, Some(p)),
        None => node,
    };
    node.int("num_heads", 2).outputs(&["y", "present"])
}

#[test]
fn attention_checks_its_ranks_and_shapes_the_present_it_can() {
    // No bias shape: the types alone.
    assert_eq!(infers(&attention(fixed(&[2, 3, 4]), None, None)), vec![typed(F32), typed(F32)]);
    refused(&attention(fixed(&[2, 4]), Some(&[12]), None), "Inputs 0 shall be 3 dimensions");
    refused(&attention(fixed(&[2, 3, 4]), Some(&[3, 4]), None), "Invalid bias shape");
    // No past: the present has a type and no shape.
    assert_eq!(infers(&attention(fixed(&[2, 3, 4]), Some(&[12]), None))[1], typed(F32));
    let past4 = fixed(&[2, 2, 2, 1]);
    refused(
        &attention(fixed(&[2, 3, 4]), Some(&[12]), past4),
        "The past input shall be 5 dimensions",
    );
    let past = fixed(&[2, 2, 2, 1, 2]);
    let shared =
        attention(fixed(&[2, 3, 4]), Some(&[12]), past.clone()).int("past_present_share_buffer", 1);
    assert_eq!(infers(&shared)[1], typed(F32));
    // A sequence of no known length leaves the present unshaped.
    let unknown = dims(&[Some(2), None, Some(4)]);
    assert_eq!(infers(&attention(unknown, Some(&[12]), past))[1], typed(F32));
}

/// A `MultiHeadAttention` of `query`, `key` and `value`, five inputs left out or given, and `past` key and value.
fn mha(query: Option<Vec<Dim>>, key: Option<&[usize]>, value: Option<&[usize]>) -> OneNode {
    let node = OneNode::new(MS, "MultiHeadAttention").input_dims("query", F32, query);
    let node = match key {
        Some(k) => node.input("key", F32, k),
        None => node.missing(),
    };
    let node = match value {
        Some(v) => node.input("value", F32, v),
        None => node.missing(),
    };
    node.int("num_heads", 2)
}

fn with_past(node: OneNode, past: Option<Vec<Dim>>) -> OneNode {
    node.missing()
        .missing()
        .missing()
        .input_dims("past_key", F32, past.clone())
        .input_dims("past_value", F32, past)
        .outputs(&["y", "present_key", "present_value"])
}

#[test]
fn multi_head_attention_shapes_from_the_query_key_and_value() {
    // A query of no shape: the type alone.
    assert_eq!(infers(&mha(None, None, None)), vec![typed(F32)]);
    refused(
        &mha(fixed(&[2, 3, 4]), Some(&[2, 3, 4]), Some(&[2, 3])),
        "Inputs 2 (value) shall be 3 or 4 dimensions",
    );
    // A packed key and value of five dimensions: the shape of the query.
    let packed_kv = mha(fixed(&[2, 3, 4]), Some(&[2, 5, 2, 2, 2]), None);
    assert_eq!(infers(&packed_kv), vec![some(&[2, 3, 4])]);
    // A key of three dimensions alone: no shape.
    assert_eq!(infers(&mha(fixed(&[2, 3, 4]), Some(&[2, 3, 4]), None)), vec![typed(F32)]);
}

#[test]
fn multi_head_attention_grows_the_present_when_it_knows_the_lengths() {
    let q = || fixed(&[2, 1, 4]);
    // A past of no shape: the present keeps no shape.
    let none = infers(&with_past(mha(q(), Some(&[2, 1, 4]), Some(&[2, 1, 4])), None));
    assert_eq!(none[1], typed(F32));
    refused(
        &with_past(mha(q(), Some(&[2, 1, 4]), Some(&[2, 1, 4])), fixed(&[2, 3, 2])),
        "The past_key input shall be 4 dimensions",
    );
    let shared = with_past(mha(q(), Some(&[2, 1, 4]), Some(&[2, 1, 4])), fixed(&[2, 2, 3, 2]))
        .int("past_present_share_buffer", 1);
    assert_eq!(infers(&shared)[1], typed(F32));
    let grown =
        infers(&with_past(mha(q(), Some(&[2, 1, 4]), Some(&[2, 1, 4])), fixed(&[2, 2, 3, 2])));
    assert_eq!(grown[1], some(&[2, 2, 4, 2]));
    // Values of four dimensions give no sequence length, nor does a past of no known length.
    let four = infers(&with_past(
        mha(q(), Some(&[2, 2, 1, 2]), Some(&[2, 2, 1, 2])),
        fixed(&[2, 2, 3, 2]),
    ));
    assert_eq!(four[1], typed(F32));
    let past = dims(&[Some(2), Some(2), None, Some(2)]);
    let unknown = infers(&with_past(mha(q(), Some(&[2, 1, 4]), Some(&[2, 1, 4])), past));
    assert_eq!(unknown[1], typed(F32));
}

/// A `GroupQueryAttention` of 4 query heads and 2 key and value heads: `query`, a key and value of `kv`, `past`, and
/// `total` (a weight of `i32`, or a graph input).
fn gqa(
    query: Option<Vec<Dim>>,
    kv: Option<Vec<Dim>>,
    past: Option<Vec<Dim>>,
    total: Option<i32>,
) -> OneNode {
    let node = OneNode::new(MS, "GroupQueryAttention").input_dims("query", F32, query);
    let node = match kv {
        Some(kv) => {
            node.input_dims("key", F32, Some(kv.clone())).input_dims("value", F32, Some(kv))
        }
        None => node.missing().missing(),
    };
    let node = match past {
        Some(p) => {
            node.input_dims("past_key", F32, Some(p.clone())).input_dims("past_value", F32, Some(p))
        }
        None => node.missing().missing(),
    };
    let node = node.input("seqlens_k", I32, &[1]);
    let node = match total {
        Some(t) => node.weight("total_sequence_length", I32, &[], t.to_le_bytes().to_vec()),
        None => node.input("total_sequence_length", I32, &[]),
    };
    node.int("num_heads", 4).int("kv_num_heads", 2).outputs(&["y", "present_key", "present_value"])
}

#[test]
fn group_query_attention_refuses_bad_ranks_and_totals() {
    let q = || fixed(&[1, 3, 8]);
    let kv = || fixed(&[1, 3, 4]);
    refused(&gqa(fixed(&[3, 8]), kv(), None, Some(8)), "Inputs 0 (query) shall be 3 dimensions");
    refused(
        &gqa(q(), kv(), fixed(&[1, 2, 5]), Some(8)),
        "The past_key input shall be 4 dimensions",
    );
    let i64_total = OneNode::new(MS, "GroupQueryAttention")
        .input("query", F32, &[1, 3, 8])
        .input("key", F32, &[1, 3, 4])
        .input("value", F32, &[1, 3, 4])
        .missing()
        .missing()
        .input("seqlens_k", I32, &[1])
        .weight("total", I64, &[], 8i64.to_le_bytes().to_vec())
        .int("num_heads", 4)
        .int("kv_num_heads", 2)
        .outputs(&["y", "present_key", "present_value"]);
    refused(&i64_total, "ParseData type mismatch for tensor: total. Expected:int32 Actual:int64");
    let two = OneNode::new(MS, "GroupQueryAttention")
        .input("query", F32, &[1, 3, 8])
        .missing()
        .missing()
        .missing()
        .missing()
        .input("seqlens_k", I32, &[1])
        .weight("total", I32, &[2], [8i32.to_le_bytes(), 8i32.to_le_bytes()].concat())
        .int("num_heads", 4)
        .int("kv_num_heads", 2)
        .outputs(&["y", "present_key", "present_value"]);
    refused(&two, "total_sequence_length input must contain a single element");
}

#[test]
fn group_query_attention_shapes_the_present_from_what_it_knows() {
    let q = || fixed(&[1, 3, 8]);
    let kv = || fixed(&[1, 3, 4]);
    // A query of no shape: types alone.
    assert_eq!(infers(&gqa(None, kv(), None, Some(8)))[0], typed(F32));
    // A windowed cache keeps the past's shape.
    let past = || fixed(&[1, 2, 5, 2]);
    let window = gqa(q(), kv(), past(), Some(8)).int("sliding_window_cache", 1);
    assert_eq!(infers(&window)[1], some(&[1, 2, 5, 2]));
    // A total of no data: the past keeps its length, or none when it is empty and the total is given.
    assert_eq!(infers(&gqa(q(), kv(), past(), None))[1], some(&[1, 2, 5, 2]));
    let empty = infers(&gqa(q(), kv(), fixed(&[1, 2, 0, 2]), None));
    assert_eq!(empty[1], Some((F32, dims(&[Some(1), Some(2), None, Some(2)]))));
    // No past: the present takes the total, else the length of the values, else that of the query.
    assert_eq!(infers(&gqa(q(), kv(), None, Some(8)))[1], some(&[1, 2, 8, 2]));
    assert_eq!(infers(&gqa(q(), kv(), None, None))[1], some(&[1, 2, 3, 2]));
    let unknown_kv = dims(&[Some(1), None, Some(4)]);
    assert_eq!(
        infers(&gqa(q(), unknown_kv, None, None))[1],
        Some((F32, dims(&[Some(1), Some(2), Some(3), Some(2)])))
    );
    // A query of no known hidden size, or one smaller than the heads: no present shape.
    let symbolic = dims(&[Some(1), Some(3), None]);
    assert_eq!(infers(&gqa(symbolic, kv(), None, None))[1], typed(F32));
    assert_eq!(infers(&gqa(fixed(&[1, 3, 2]), kv(), None, None))[1], typed(F32));
    // No heads: no present shape.
    let no_heads = OneNode::new(MS, "GroupQueryAttention")
        .input("query", F32, &[1, 3, 8])
        .input("key", F32, &[1, 3, 4])
        .input("value", F32, &[1, 3, 4])
        .missing()
        .missing()
        .input("seqlens_k", I32, &[1])
        .input("total_sequence_length", I32, &[])
        .outputs(&["y", "present_key", "present_value"]);
    assert_eq!(infers(&no_heads)[1], typed(F32));
    // A packed query of no known length.
    let packed = OneNode::new(MS, "GroupQueryAttention")
        .input_dims("query", F32, dims(&[Some(1), None, Some(16)]))
        .missing()
        .missing()
        .missing()
        .missing()
        .input("seqlens_k", I32, &[1])
        .input("total_sequence_length", I32, &[])
        .int("num_heads", 4)
        .int("kv_num_heads", 2)
        .outputs(&["y", "present_key", "present_value"]);
    let out = infers(&packed);
    assert_eq!(out[0], Some((F32, dims(&[Some(1), None, Some(8)]))));
    assert_eq!(out[1], Some((F32, dims(&[Some(1), Some(2), None, Some(2)]))));
}

#[test]
fn group_query_attention_checks_its_output_of_products() {
    let q = || fixed(&[1, 3, 8]);
    let kv = || fixed(&[1, 3, 4]);
    let past = || fixed(&[1, 2, 5, 2]);
    let with_qk = |node: OneNode, name: &'static str| {
        node.outputs(&["y", "present_key", "present_value", name])
    };
    // An output of products left out: no attribute is needed.
    assert_eq!(infers(&with_qk(gqa(q(), kv(), past(), Some(8)), ""))[0], some(&[1, 3, 8]));
    refused(
        &with_qk(gqa(q(), kv(), past(), Some(8)), "").int("qk_output", 1),
        "Output QK buffer was not provided but qk_output attribute was configured",
    );
    // No total, or a query of no known length: the output of products has a type and no shape.
    let no_total = infers(&with_qk(gqa(q(), kv(), past(), None), "qk").int("qk_output", 1));
    assert_eq!(no_total[3], typed(F32));
    let unknown = dims(&[Some(1), None, Some(8)]);
    let out = infers(&with_qk(gqa(unknown, kv(), past(), Some(8)), "qk").int("qk_output", 1));
    assert_eq!(out[3], typed(F32));
}

/// No key and value heads: no present shape; a query of no known batch: an output of products with a type alone; a
/// past of no length and no total data: a present of no known length.
#[test]
fn group_query_attention_without_key_heads_or_known_batch_shapes_less() {
    let q = || fixed(&[1, 3, 8]);
    let kv = || fixed(&[1, 3, 4]);
    let no_kv_heads = OneNode::new(MS, "GroupQueryAttention")
        .input("query", F32, &[1, 3, 8])
        .input("key", F32, &[1, 3, 4])
        .input("value", F32, &[1, 3, 4])
        .missing()
        .missing()
        .input("seqlens_k", I32, &[1])
        .weight("total_sequence_length", I32, &[], 8i32.to_le_bytes().to_vec())
        .int("num_heads", 4)
        .outputs(&["y", "present_key", "present_value"]);
    assert_eq!(infers(&no_kv_heads)[1], typed(F32));
    let past = || fixed(&[1, 2, 5, 2]);
    let batch = dims(&[None, Some(3), Some(8)]);
    let out = infers(
        &gqa(batch, kv(), past(), Some(8))
            .outputs(&["y", "present_key", "present_value", "qk"])
            .int("qk_output", 1),
    );
    assert_eq!(out[3], typed(F32));
    let empty_past = infers(&gqa(q(), kv(), fixed(&[1, 2, 0, 2]), Some(0)));
    assert_eq!(empty_past[1], Some((F32, dims(&[Some(1), Some(2), None, Some(2)]))));
}

/// A `LinearAttention` of `query`, a key, `value` and `state`, of 2 heads each unless `heads` says otherwise.
fn linear(query: Option<Vec<Dim>>, value: Option<Vec<Dim>>, state: bool, heads: i64) -> OneNode {
    let node = OneNode::new(MS, "LinearAttention")
        .input_dims("query", F32, query)
        .input("key", F32, &[2, 3, 8])
        .input_dims("value", F32, value);
    let node = if state { node.input("past_state", F32, &[2, 2, 4, 6]) } else { node };
    node.int("q_num_heads", heads).int("kv_num_heads", 2).outputs(&["y", "present_state"])
}

#[test]
fn linear_attention_shapes_the_state_it_can() {
    let q = || fixed(&[2, 3, 8]);
    let v = || fixed(&[2, 3, 12]);
    // Unknown shapes or heads: the state takes the shape of the past state, when there is one.
    assert_eq!(infers(&linear(None, v(), true, 2))[1], some(&[2, 2, 4, 6]));
    assert_eq!(infers(&linear(q(), None, false, 2))[1], typed(F32));
    assert_eq!(infers(&linear(q(), v(), true, 0))[1], some(&[2, 2, 4, 6]));
    refused(&linear(fixed(&[2, 8]), v(), false, 2), "LinearAttention: query must have rank >= 3");
    refused(&linear(q(), fixed(&[2, 12]), false, 2), "LinearAttention: value must have rank >= 3");
    let unknown =
        infers(&linear(dims(&[Some(2), Some(3), None]), dims(&[Some(2), Some(3), None]), false, 2));
    assert_eq!(unknown[0], Some((F32, dims(&[Some(2), Some(3), None]))));
    assert_eq!(unknown[1], Some((F32, dims(&[Some(2), Some(2), None, None]))));
}

/// An `EmbedLayerNormalization` of `ids`, segments of `segment` ids and table, hidden size 8.
fn embed(
    ids: Option<Vec<Dim>>,
    segment: Option<(&[usize], &[usize])>,
    word: Option<Vec<Dim>>,
) -> OneNode {
    let node = OneNode::new(MS, "EmbedLayerNormalization").input_dims("input_ids", I32, ids);
    let node = match segment {
        Some((s, _)) => node.input("segment_ids", I32, s),
        None => node.missing(),
    };
    let node =
        node.input_dims("word_embedding", F32, word).input("position_embedding", F32, &[50, 8]);
    let node = match segment {
        Some((_, table)) => node.input("segment_embedding", F32, table),
        None => node.missing(),
    };
    node.input("gamma", F32, &[8]).input("beta", F32, &[8]).outputs(&["y", "mask_index"])
}

#[test]
fn embed_layer_normalization_checks_ids_segments_and_word_table() {
    let ids = || fixed(&[2, 5]);
    let word = || fixed(&[100, 8]);
    assert_eq!(infers(&embed(None, None, word())), vec![typed(F32), typed(I32)]);
    refused(&embed(fixed(&[10]), None, word()), "input_ids shall be 2 dimensions");
    refused(
        &embed(ids(), Some((&[10], &[2, 8])), word()),
        "segment_ids input shall be 2 dimensions",
    );
    refused(
        &embed(ids(), None, dims(&[Some(100), None])),
        "word_embedding should have 2 dimensions and dimension size is known.",
    );
    refused(
        &embed(ids(), Some((&[2, 5], &[2, 6])), word()),
        "segment_embedding should have 2 dimensions, dimension size known, and same hidden size as \
         word_embedding.",
    );
    // No segments, no mask, and the sum of the embeddings as a third output.
    let out =
        infers(&embed(ids(), None, word()).int("mask_index_type", 0).outputs(&["y", "", "sum"]));
    assert_eq!(out, vec![some(&[2, 5, 8]), None, some(&[2, 5, 8])]);
}

#[test]
fn skip_layer_normalization_needs_a_rank() {
    let node = |input: Option<Vec<Dim>>| {
        OneNode::new(MS, "SkipLayerNormalization")
            .input_dims("input", F32, input)
            .input("skip", F32, &[4])
            .input("gamma", F32, &[4])
            .outputs(&["y", "mean"])
    };
    assert_eq!(infers(&node(None)), vec![typed(F32), typed(F32)]);
    refused(&node(fixed(&[])), "SkipLayerNormalization: input must have rank >= 1");
}
