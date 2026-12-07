// Origin: 51bdcaeb3df35c2a2f7fa7706a2e1f13426b86365fffea89b51ec222c4d69f1a
// Origin: 00b842e716f4d068b9ef572d8470ffc26b1cac2fbdb67462cad6e082c026d40c
//! The fusion of the embeddings of an encoder and the layer normalization after them into one
//! `EmbedLayerNormalization` node of the original's own domain (026 FR-126), from the original's
//! `EmbedLayerNormFusion`.
//!
//! ```text
//!   (input_ids) -------->  Gather ---------+       (segment_ids)
//!     |                                    |           |
//!     |                                    v           v
//!     +--> Shape --> Expand -> Gather---->Add        Gather
//!     |                ^                    \         /
//!     |                |                     \       /
//!     +---(optional graph)                      Add
//!                                                |
//!                                        LayerNormalization
//! ```
//!
//! The fusion runs only where an `Attention` reads the normalization, after the attention fusion. A distilled encoder
//! has no segment embedding: its `Add` reads the two `Gather` nodes. The original takes an embedding of half
//! precision too; the importer loads half precision in single precision, so every embedding here is of single
//! precision.

use super::attention_fusion_helper::{
    BINARY, CONCAT, CONTRIB, DOMAIN, GATHER, LAYER_NORM, RESHAPE, SHAPE, TRANSPOSE, UNSQUEEZE,
    edges_out, is_op, step,
};
use super::utils::{
    first_child_by_type, initialized_weight, input_at, is_full_shape_node,
    is_initializer_with_expected_int, new_node, output0, remove_nodes_with_one_output_bottom_up,
    standard_opset, tensor_from_initializer, value_dims, value_dtype,
};
use crate::model::{AttrValue, Attribute, ValueType, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{EdgeEndToMatch, Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim, SymbolicShape};

const EXPAND: &[i64] = &[8, 13];
const CAST: &[i64] = &[9, 13, 19, 21, 23, 24, 25];
const NON_ZERO: &[i64] = &[9, 13];
const CONSTANT_OF_SHAPE: &[i64] = &[9, 20, 21, 23, 24, 25];
const RANGE: &[i64] = &[11, 27];
const WHERE: &[i64] = &[9, 16];
const EQUAL: &[i64] = &[1, 7, 11, 13, 19];
/// The epsilon of a fused node whose `LayerNormalization` has none, the original's `kDefaultEmbedLayerNormEpsilon`.
pub const DEFAULT_EMBED_LAYER_NORM_EPSILON: f32 = 1e-12;
/// The `to` of a `Cast` to 32-bit integers.
const INT32_CODE: i64 = 6;

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbedLayerNormFusion;

/// The original's `CastToInt32`: the input as 32-bit integers, through a new `Cast` unless it is of them already.
fn cast_to_int32(graph: &mut Editor, input: u32) -> u32 {
    if value_dtype(graph, Some(input)) == Some(DataType::I32) {
        return input;
    }
    let dims = value_dims(graph, Some(input)).unwrap_or_default().into_iter().take(2).collect();
    let ty = ValueType { dtype: DataType::I32, shape: SymbolicShape::new(dims).ok() };
    let base = graph.value_name(input).to_string();
    let cast32 = graph.add_value(&format!("{base}_Int32"), Some(ty));
    let name = graph.generate_node_name(&format!("{base}_Cast"));
    let mut node = new_node(name, DOMAIN, standard_opset(graph), "Cast", vec![Some(input)]);
    node.attributes.push(Attribute { name: "to".to_string(), value: AttrValue::Int(INT32_CODE) });
    node.outputs = vec![Some(cast32)];
    graph.add_node(node);
    cast32
}

/// The original's `CheckInput`: ids of two dimensions, of 64 or 32-bit integers.
fn check_input(graph: &Editor, input: Option<u32>) -> bool {
    value_dims(graph, input).is_some_and(|d| d.len() == 2)
        && matches!(value_dtype(graph, input), Some(DataType::I64 | DataType::I32))
}

/// The sizes of a shape as the original's `GetTensorShapeFromTensorShapeProto` gives them: -1 for one not fixed.
fn tensor_shape(graph: &Editor, value: Option<u32>) -> Option<Vec<i64>> {
    let dims = value_dims(graph, value)?;
    Some(
        dims.iter()
            .map(|d| match d {
                Dim::Value(v) => i64::try_from(*v).unwrap_or(-1),
                Dim::Param(_) | Dim::Unknown => -1,
            })
            .collect(),
    )
}

/// The fixed size of dimension `index` of a value; 0 when it is not fixed, as the original's `dim_value()`.
fn dim_value(graph: &Editor, value: Option<u32>, index: usize) -> Option<i64> {
    let dims = value_dims(graph, value)?;
    Some(match dims.get(index) {
        Some(Dim::Value(v)) => i64::try_from(*v).unwrap_or(0),
        _ => 0,
    })
}

/// The original's `MatchInputToConcatSubgraph`: input `index` of `cur_node` is a `Concat` of the first two sizes of
/// `input_ids`, each one a `Shape`, a `Gather` and an `Unsqueeze`; the `Gather` of the second size is
/// `expected_gather_node_1`, which the position subgraph shares. The two `Shape` nodes may be one.
fn match_input_to_concat_subgraph(
    graph: &Editor,
    weights: &[Weight<'_>],
    cur_node: usize,
    input_ids: Option<u32>,
    index: usize,
    expected_gather_node_1: usize,
) -> bool {
    let path1 = [
        step(0, index, "Concat", CONCAT),
        step(0, 0, "Unsqueeze", UNSQUEEZE),
        step(0, 0, "Gather", GATHER),
        step(0, 0, "Shape", SHAPE),
    ];
    let Some(p) = graph.find_path(cur_node, true, &path1) else { return false };
    let shape_index = p.len() - 1;
    // The Shape may have several readers when the shapes are shared: it is checked below.
    if p.iter().enumerate().any(|(i, &n)| i != shape_index && !edges_out(graph, n, 1)) {
        return false;
    }
    let (concat, gather_node_0, shape_node_0) = (p[0], p[2], p[3]);
    if !graph.node(shape_node_0).is_some_and(is_full_shape_node)
        || !is_initializer_with_expected_int(graph, weights, input_at(graph, gather_node_0, 1), 0)
    {
        return false;
    }
    let concat_path = [
        step(0, 1, "Unsqueeze", UNSQUEEZE),
        step(0, 0, "Gather", GATHER),
        step(0, 0, "Shape", SHAPE),
    ];
    let Some(q) = graph.find_path(concat, true, &concat_path) else { return false };
    let (gather_node_1, shape_node_1) = (q[1], q[2]);
    if !edges_out(graph, q[0], 1)
        || !edges_out(graph, gather_node_1, 2)
        || !graph.node(shape_node_1).is_some_and(is_full_shape_node)
        || expected_gather_node_1 != gather_node_1
        || !is_initializer_with_expected_int(graph, weights, input_at(graph, gather_node_1, 1), 1)
        || input_at(graph, shape_node_0, 0) != input_ids
        || input_at(graph, shape_node_1, 0) != input_ids
    {
        return false;
    }
    if !edges_out(graph, shape_node_0, 1) || !edges_out(graph, shape_node_1, 1) {
        let readers = graph.output_edges(shape_node_0).len();
        return shape_node_0 == shape_node_1 && (readers == 2 || readers == 4);
    }
    true
}

/// The four paths of positions the original's `MatchPositionEmbeddingSubgraphsFromGather` tries, in its order.
fn position_paths() -> [Vec<EdgeEndToMatch>; 4] {
    let expand = step(0, 1, "Expand", EXPAND);
    let unsqueeze = step(0, 0, "Unsqueeze", UNSQUEEZE);
    let gather = step(0, 0, "Gather", GATHER);
    let shape = step(0, 0, "Shape", SHAPE);
    let non_zero_tail = [
        step(0, 0, "Squeeze", UNSQUEEZE),
        step(0, 0, "Transpose", TRANSPOSE),
        step(0, 0, "NonZero", NON_ZERO),
        step(0, 0, "ConstantOfShape", CONSTANT_OF_SHAPE),
        unsqueeze,
        gather,
        shape,
    ];
    let mut path_1 = vec![expand, unsqueeze, step(0, 0, "Cast", CAST)];
    path_1.extend(non_zero_tail);
    let mut path_2 = vec![expand, unsqueeze];
    path_2.extend(non_zero_tail);
    let range = step(0, 0, "Range", RANGE);
    let path_3 = vec![expand, unsqueeze, range, step(0, 1, "Cast", CAST), gather, shape];
    let path_4 = vec![expand, unsqueeze, range, step(0, 1, "Gather", GATHER), shape];
    [path_1, path_2, path_3, path_4]
}

/// The original's `MatchPositionEmbeddingSubgraphsFromGather`: the positions the `Gather` of the position embedding
/// reads are an `Expand` of `0, 1, …` built from the shape of `input_ids`.
fn match_position_embedding_subgraphs_from_gather(
    graph: &Editor,
    weights: &[Weight<'_>],
    position_gather_node: usize,
    input_ids: Option<u32>,
) -> bool {
    let Some(p) =
        position_paths().iter().find_map(|path| graph.find_path(position_gather_node, true, path))
    else {
        return false;
    };
    let (gather_index, shape_index) = (p.len() - 2, p.len() - 1);
    for (i, &n) in p.iter().enumerate() {
        if edges_out(graph, n, 1)
            || (i == gather_index && edges_out(graph, n, 2))
            || (i == shape_index && (edges_out(graph, n, 2) || edges_out(graph, n, 4)))
        {
            continue;
        }
        return false;
    }
    let (expand_node, gather_node) = (p[0], p[gather_index]);
    if graph.node(p[2]).is_some_and(|n| n.op_type == "Range")
        && (!is_initializer_with_expected_int(graph, weights, input_at(graph, p[2], 0), 0)
            || !is_initializer_with_expected_int(graph, weights, input_at(graph, p[2], 2), 1))
    {
        return false;
    }
    if graph.output_edges(gather_node).len() == 1 {
        if !is_initializer_with_expected_int(graph, weights, input_at(graph, gather_node, 1), 1) {
            return false;
        }
        let Some(q) = graph.find_path(expand_node, true, &[step(0, 1, "Shape", SHAPE)]) else {
            return false;
        };
        return input_at(graph, p[shape_index], 0) == input_ids
            && input_at(graph, q[0], 0) == input_ids;
    }
    let optional_path =
        [step(0, 1, "Where", WHERE), step(0, 0, "Equal", EQUAL), step(0, 0, "Reshape", RESHAPE)];
    if let Some(r) = graph.find_path(expand_node, true, &optional_path) {
        let (where_node, reshape_node) = (r[0], r[2]);
        return edges_out(graph, where_node, 1)
            && edges_out(graph, r[1], 1)
            && edges_out(graph, reshape_node, 2)
            && input_at(graph, where_node, 2) == output0(graph, reshape_node)
            && match_input_to_concat_subgraph(
                graph,
                weights,
                reshape_node,
                input_ids,
                0,
                gather_node,
            );
    }
    match_input_to_concat_subgraph(graph, weights, expand_node, input_ids, 1, gather_node)
}

/// The original's `MatchPositionEmbeddingSubgraph`: the `Gather` of the position embedding that input 1 of the `Add`
/// reads, with constant positions `0, 1, …` for each batch or a subgraph that builds them. The `Gather`, from which
/// the nodes of the positions are removed, and the position embedding.
fn match_position_embedding_subgraph(
    graph: &Editor,
    weights: &[Weight<'_>],
    add_node: usize,
    input_ids: Option<u32>,
) -> Option<(usize, Option<u32>)> {
    let position_gather_node = graph.find_path(add_node, true, &[step(0, 1, "Gather", GATHER)])?[0];
    if !edges_out(graph, position_gather_node, 1) {
        return None;
    }
    let position_embedding = input_at(graph, position_gather_node, 0);
    let positions = input_at(graph, position_gather_node, 1);
    if graph.constant_value(positions).is_some() {
        let data = tensor_from_initializer(graph, weights, positions)?;
        let dims = value_dims(graph, input_ids)?;
        let (Some(Dim::Value(batch)), Some(Dim::Value(sequence))) = (dims.first(), dims.get(1))
        else {
            return None;
        };
        if data.len() != batch * sequence {
            return None;
        }
        let sequence = i64::try_from(*sequence).ok()?;
        let mut expected = 0;
        for &v in &data {
            if v != expected {
                return None;
            }
            expected += 1;
            if expected >= sequence {
                expected = 0;
            }
        }
    } else if !match_position_embedding_subgraphs_from_gather(
        graph,
        weights,
        position_gather_node,
        input_ids,
    ) {
        return None;
    }
    Some((position_gather_node, position_embedding))
}

/// The original's `ExtractEmbedding`: the position embedding of one batch of a constant of `batch` by `sequence` by
/// `hidden` whose batches all hold the same data, as a new weight.
fn extract_embedding(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    tensor: usize,
    batch: usize,
    sequence: usize,
    hidden: usize,
) -> Option<u32> {
    let element_bytes = sequence * hidden * DataType::F32.size();
    let data = &weights.get(tensor)?.data;
    if data.len() < batch * element_bytes {
        return None;
    }
    let first = &data[..element_bytes];
    if (1..batch).any(|b| &data[b * element_bytes..(b + 1) * element_bytes] != first) {
        return None;
    }
    let first = first.to_vec();
    Some(graph.add_initializer(
        weights,
        "position_embeddings",
        DataType::F32,
        vec![sequence, hidden],
        first,
    ))
}

/// The original's `CreateEmbedLayernormNode`: the ids as 32-bit integers and the `EmbedLayerNormalization` with the
/// epsilon of the `LayerNormalization`.
fn create_embed_layer_norm_node(
    graph: &mut Editor,
    input_ids: u32,
    segment: Option<(u32, u32)>,
    word_embedding: Option<u32>,
    position_embedding: Option<u32>,
    layer_norm: usize,
) {
    let input_ids = cast_to_int32(graph, input_ids);
    let (segment_ids, segment_embedding) = match segment {
        Some((ids, embedding)) => (Some(cast_to_int32(graph, ids)), Some(embedding)),
        None => (None, None),
    };
    // The caller found the normalization in the graph.
    let epsilon = graph.node(layer_norm).and_then(|ln| ln.attribute("epsilon").cloned()).unwrap_or(
        Attribute {
            name: "epsilon".to_string(),
            value: AttrValue::Float(DEFAULT_EMBED_LAYER_NORM_EPSILON),
        },
    );
    let inputs = vec![
        Some(input_ids),
        segment_ids,
        word_embedding,
        position_embedding,
        segment_embedding,
        input_at(graph, layer_norm, 1),
        input_at(graph, layer_norm, 2),
    ];
    let output = output0(graph, layer_norm);
    let mask_index = graph.add_value("mask_index", None);
    let name = graph.generate_node_name("EmbedLayerNormalization");
    let mut node = new_node(name, CONTRIB, CONTRIB_OPSET, "EmbedLayerNormalization", inputs);
    node.attributes.push(epsilon);
    node.outputs = vec![output, Some(mask_index)];
    graph.add_node(node);
}

/// Whether a value has a known first dimension of size `hidden`, as the original's checks of gamma and beta.
fn first_dim_is(graph: &Editor, value: Option<u32>, hidden: i64) -> bool {
    dim_value(graph, value, 0) == Some(hidden)
}

/// The fixed second size of an embedding of two dimensions.
fn embedding_width(graph: &Editor, embedding: Option<u32>) -> Option<i64> {
    let dims = value_dims(graph, embedding)?;
    match dims.as_slice() {
        [_, Dim::Value(w)] => i64::try_from(*w).ok(),
        _ => None,
    }
}

/// The position embedding of an encoder whose `Add` reads a constant: the original's case of a position subgraph
/// folded into a constant of batch by sequence by hidden, of which one batch is taken.
fn folded_position_embedding(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    add_input: Option<u32>,
    input_ids: Option<u32>,
    hidden_size: i64,
) -> Option<u32> {
    let dims = value_dims(graph, input_ids)?;
    let [Dim::Value(batch), Dim::Value(sequence)] = dims.as_slice() else {
        return None;
    };
    let (batch, sequence) = (*batch, *sequence);
    if batch == 0 || sequence == 0 {
        return None;
    }
    let weight = initialized_weight(graph, weights, add_input)?;
    let hidden = usize::try_from(hidden_size).ok()?;
    if weight.dims != [batch, sequence, hidden] || weight.dtype != DataType::F32 {
        return None;
    }
    let tensor = add_input.and_then(|v| graph.initializer_tensor(v))? as usize;
    extract_embedding(graph, weights, tensor, batch, sequence, hidden)
}

/// The original's `FuseSubGraph`: the word, position and segment embeddings, their two `Add` nodes and the
/// `LayerNormalization` into one `EmbedLayerNormalization`; whether it fused them. `modified` is set when the position
/// embedding was taken out of a constant, even when the fusion stops after it.
fn fuse_sub_graph(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    layer_norm_add: usize,
    layer_norm: usize,
    modified: &mut bool,
) -> bool {
    let Some(p) = graph.find_path(layer_norm_add, true, &[step(0, 1, "Gather", GATHER)]) else {
        return false;
    };
    let segment_gather = p[0];
    if !edges_out(graph, segment_gather, 1) {
        return false;
    }
    let segment_embedding = input_at(graph, segment_gather, 0);
    let Some(hidden_size) = embedding_width(graph, segment_embedding).filter(|&h| h > 0) else {
        return false;
    };
    let word_path = [step(0, 0, "Add", BINARY), step(0, 0, "Gather", GATHER)];
    let Some(p) = graph.find_path(layer_norm_add, true, &word_path) else { return false };
    let (add_node, word_gather) = (p[0], p[1]);
    if !edges_out(graph, add_node, 1) || !edges_out(graph, word_gather, 1) {
        return false;
    }
    let word_embedding = input_at(graph, word_gather, 0);
    if embedding_width(graph, word_embedding) != Some(hidden_size) {
        return false;
    }
    let input_ids = input_at(graph, word_gather, 1);
    let add_input = input_at(graph, add_node, 1);
    let (position_gather, position_embedding) = if graph.constant_value(add_input).is_some() {
        let position = folded_position_embedding(graph, weights, add_input, input_ids, hidden_size);
        *modified |= position.is_some();
        (None, position)
    } else {
        match match_position_embedding_subgraph(graph, weights, add_node, input_ids) {
            Some((gather, embedding)) => (Some(gather), embedding),
            None => return false,
        }
    };
    // An embedding of no value has no width.
    if embedding_width(graph, position_embedding) != Some(hidden_size) {
        return false;
    }
    let ids_of = |v: Option<u32>| v.filter(|&v| check_input(graph, Some(v)));
    let segment_ids = input_at(graph, segment_gather, 1);
    let (Some(ids), Some(segment)) = (ids_of(input_ids), ids_of(segment_ids)) else {
        return false;
    };
    if tensor_shape(graph, input_ids) != tensor_shape(graph, segment_ids)
        || !first_dim_is(graph, input_at(graph, layer_norm, 1), hidden_size)
        || !first_dim_is(graph, input_at(graph, layer_norm, 2), hidden_size)
    {
        return false;
    }
    let taken = [word_gather, segment_gather, add_node, layer_norm_add, layer_norm];
    if !graph.reads_stay_inside(&taken, &[output0(graph, layer_norm)]) {
        return false;
    }
    create_embed_layer_norm_node(
        graph,
        ids,
        segment_embedding.map(|embedding| (segment, embedding)),
        word_embedding,
        position_embedding,
        layer_norm,
    );
    if let Some(gather) = position_gather {
        remove_nodes_with_one_output_bottom_up(graph, gather);
    }
    for n in taken {
        graph.remove_node(n);
    }
    true
}

/// The original's `FuseSubGraphDistilBert`: the word and position embeddings of a distilled encoder, which has no
/// segment embedding, their `Add` and the `LayerNormalization`; whether it fused them.
fn fuse_sub_graph_distil_bert(
    graph: &mut Editor,
    weights: &[Weight<'_>],
    add_node: usize,
    layer_norm: usize,
) -> bool {
    let Some(p) = graph.find_path(add_node, true, &[step(0, 0, "Gather", GATHER)]) else {
        return false;
    };
    let word_gather = p[0];
    if !edges_out(graph, word_gather, 1) {
        return false;
    }
    let word_embedding = input_at(graph, word_gather, 0);
    let Some(hidden_size) = embedding_width(graph, word_embedding) else { return false };
    let input_ids = input_at(graph, word_gather, 1);
    let Some((position_gather, position_embedding)) =
        match_position_embedding_subgraph(graph, weights, add_node, input_ids)
    else {
        return false;
    };
    let Some(ids) = input_ids.filter(|&v| check_input(graph, Some(v))) else { return false };
    // An embedding of no value has no width.
    if embedding_width(graph, position_embedding) != Some(hidden_size)
        || !first_dim_is(graph, input_at(graph, layer_norm, 1), hidden_size)
        || !first_dim_is(graph, input_at(graph, layer_norm, 2), hidden_size)
    {
        return false;
    }
    let taken = [word_gather, add_node, layer_norm];
    if !graph.reads_stay_inside(&taken, &[output0(graph, layer_norm)]) {
        return false;
    }
    create_embed_layer_norm_node(graph, ids, None, word_embedding, position_embedding, layer_norm);
    remove_nodes_with_one_output_bottom_up(graph, position_gather);
    for n in taken {
        graph.remove_node(n);
    }
    true
}

/// Whether the `Add` before the normalization reads exactly two nodes, both `Gather`, as the original's check of a
/// distilled encoder.
fn reads_two_gathers(graph: &Editor, add: usize) -> bool {
    let edges = graph.input_edges(add);
    edges.len() == 2
        && edges.iter().all(|e| graph.node(e.src).is_some_and(|n| n.op_type == "Gather"))
}

impl GraphTransformer for EmbedLayerNormFusion {
    fn name(&self) -> &str {
        "EmbedLayerNormFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        // A fusion removes the normalization it is on and nodes before it: every node of the order is there when its
        // turn comes.
        for layer_norm in graph.topological_order() {
            modified |= recurse(self, graph, weights, layer_norm, level)?;
            if !is_op(graph, layer_norm, "LayerNormalization", LAYER_NORM) {
                continue;
            }
            // The bias is optional in the standard normalization: the fusion needs it.
            if graph.node(layer_norm).is_none_or(|n| n.inputs.len() != 3)
                || input_at(graph, layer_norm, 2).is_none()
            {
                continue;
            }
            let Some(attention) = first_child_by_type(graph, layer_norm, "Attention") else {
                continue;
            };
            if !graph.node(attention).is_some_and(|n| {
                is_supported_optype_version_and_domain(n, "Attention", &[1], CONTRIB)
            }) {
                continue;
            }
            let Some(p) = graph.find_path(layer_norm, true, &[step(0, 0, "Add", BINARY)]) else {
                continue;
            };
            let layer_norm_add = p[0];
            if reads_two_gathers(graph, layer_norm_add) {
                modified |= fuse_sub_graph_distil_bert(graph, weights, layer_norm_add, layer_norm);
            } else {
                let mut extracted = false;
                let fused =
                    fuse_sub_graph(graph, weights, layer_norm_add, layer_norm, &mut extracted);
                modified |= fused || extracted;
            }
        }
        Ok(modified)
    }
}
