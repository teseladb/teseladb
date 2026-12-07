// Origin: 578f5aab93579c3f76825b6e0437b50e639ef19955a03f85c1c1f4faaef127a5
// Origin: 05563c6cdd1e141a7b9c74996823a45c9b4355908fee44a9f3f34153f8acacf5
//! The fusion of a MatMul and the Transposes before it into a FusedMatMul (026 FR-126), from the original's
//! `MatmulTransposeFusion`.
//!
//! A Transpose before an input of a MatMul or FusedMatMul goes into the FusedMatMul's flags when it moves the last
//! axis no further than the two last dimensions and keeps the batch dimensions in order: `transA` or `transB` when it
//! swaps the two last dimensions, `transBatchA` or `transBatchB` when it moves the first dimension behind the batch.
//! A Cast between the Transpose and the MatMul is moved before the Transpose first. A Transpose that other nodes
//! still read stays.
//!
//! The flags and `alpha` of an existing FusedMatMul are read as the node has them: the resolution of the graph
//! writes the schema's defaults into it.

use std::collections::BTreeMap;

use super::STANDARD;
use super::utils::dims;
use crate::model::{AttrValue, Attribute, Node, ValueType, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::DataType;

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
/// The version of the FusedMatMul schema of the original's own domain.
const FUSED_MATMUL_VERSION: i64 = 1;
/// The `alpha` of a FusedMatMul made from a MatMul, as the original.
const DEFAULT_ALPHA: f32 = 1.0;

/// Fuses a MatMul and the Transposes before it into a FusedMatMul.
#[derive(Clone, Copy, Debug, Default)]
pub struct MatmulTransposeFusion;

/// What a Transpose before an input does: swap the two last dimensions, move the first one behind the batch.
#[derive(Clone, Copy, Default)]
struct Trans {
    trans: bool,
    batch: bool,
}

/// The permutation of a Transpose: its `perm`, or the dimensions of its input reversed, as the original's
/// `GetTransposePerms`.
fn transpose_perms(graph: &Editor, node: &Node) -> Option<Vec<i64>> {
    if let Some(perm) = node.attribute("perm").and_then(Attribute::as_ints) {
        return Some(perm.to_vec());
    }
    let rank = i64::try_from(dims(graph, node.inputs.first().copied().flatten())?.len()).ok()?;
    Some((0..rank).rev().collect())
}

/// The Transpose that writes `value` when it can go into a FusedMatMul, and what it does, as the original's
/// `GetTransposeNodeFromOutput`.
fn transpose_of(graph: &Editor, value: Option<u32>) -> Option<(usize, Trans)> {
    let (index, _) = graph.producer(value?)?;
    let node = graph.node(index)?;
    if node.op_type != "Transpose" || graph.node_produces_graph_output(index) {
        return None;
    }
    let perms = transpose_perms(graph, node)?;
    let rank = perms.len();
    if rank < 2 {
        return None;
    }
    let last_axis = i64::try_from(rank - 1).ok()?;
    let last_axis_index = if perms[rank - 1] == last_axis {
        rank - 1
    } else if perms[rank - 2] == last_axis {
        rank - 2
    } else {
        return None;
    };
    // The batch dimensions keep their order and stay contiguous.
    if rank >= 3 {
        if perms[0] != 0 && perms[0] != 1 {
            return None;
        }
        if (0..rank - 3).any(|i| perms[i] + 1 != perms[i + 1]) {
            return None;
        }
    }
    Some((index, Trans { trans: last_axis_index == rank - 2, batch: rank >= 3 && perms[0] == 1 }))
}

/// How many readers of `value` are left once the fused node reads the value before it, as the original's
/// `UpdateConsumerCount`: the first time, the readers but one; after, one less each time.
fn update_consumer_count(graph: &Editor, value: u32, counts: &mut BTreeMap<u32, usize>) -> usize {
    let count = counts.entry(value).or_insert_with(|| graph.consumers(value).len());
    *count = count.saturating_sub(1);
    *count
}

/// The FusedMatMul element types the CPU takes, as the original's `IsAllowedFusedMatMulDataType` for the CPU.
fn is_allowed_data_type(graph: &Editor, value: Option<u32>) -> bool {
    let dtype = value.and_then(|v| graph.value(v)).and_then(|v| v.ty.as_ref()).map(|t| t.dtype);
    matches!(dtype, Some(DataType::F32 | DataType::F64))
}

fn flag(node: &Node, name: &str) -> bool {
    node.attribute(name).and_then(Attribute::as_int).is_some_and(|v| v != 0)
}

struct Pass {
    counts: BTreeMap<u32, usize>,
    removed: Vec<usize>,
}

impl Pass {
    /// Moves the Cast `cast` before the Transpose that writes its input, as the original's
    /// `ReorderCastAndTranspose`: a new Cast reads the Transpose's input and a new Transpose writes the Cast's
    /// output. The new Transpose, and what it does.
    fn reorder_cast_and_transpose(
        &mut self,
        graph: &mut Editor,
        cast: usize,
    ) -> Option<(usize, Trans)> {
        // A Cast whose output is a graph output stays: the reordering removes it.
        if graph.node_produces_graph_output(cast) {
            return None;
        }
        let cast_node = graph.node(cast)?.clone();
        let (transpose, trans) = transpose_of(graph, cast_node.inputs.first().copied().flatten())?;
        let transpose_node = graph.node(transpose)?.clone();
        let cast_output = cast_node.outputs.first().copied().flatten()?;
        let transpose_input = transpose_node.inputs.first().copied().flatten()?;
        let cast_dtype = graph.value(cast_output).and_then(|v| v.ty.as_ref()).map(|t| t.dtype)?;
        let shape =
            graph.value(transpose_input).and_then(|v| v.ty.as_ref()).and_then(|t| t.shape.clone());
        let base = format!("{}/MatmulTransposeFusion/", graph.value_name(cast_output));
        let new_cast_output = graph.add_value(&base, Some(ValueType { dtype: cast_dtype, shape }));
        let new_cast = Node {
            name: graph.generate_node_name(&format!("{}/MatmulTransposeFusion/", cast_node.name)),
            inputs: vec![Some(transpose_input)],
            outputs: vec![Some(new_cast_output)],
            ..cast_node
        };
        graph.add_node(new_cast);
        let transpose_output = transpose_node.outputs.first().copied().flatten()?;
        let new_transpose = Node {
            name: graph.generate_node_name(&format!("{}_transformed", transpose_node.name)),
            inputs: vec![Some(new_cast_output)],
            outputs: vec![Some(cast_output)],
            ..transpose_node
        };
        let new_transpose = graph.add_node(new_transpose);
        let consumers = update_consumer_count(graph, transpose_output, &mut self.counts);
        graph.remove_node(cast);
        if consumers == 0 {
            self.removed.push(transpose);
        }
        Some((new_transpose, trans))
    }

    /// The Transpose before input `value` of a MatMul, directly or through a Cast.
    fn input_transpose(
        &mut self,
        graph: &mut Editor,
        value: Option<u32>,
    ) -> Option<(usize, Trans)> {
        if let Some(found) = transpose_of(graph, value) {
            return Some(found);
        }
        let (producer, _) = graph.producer(value?)?;
        if graph.node(producer)?.op_type != "Cast" {
            return None;
        }
        self.reorder_cast_and_transpose(graph, producer)
    }

    /// The input the FusedMatMul reads in place of `value`: the Transpose's input, the Transpose going away when the
    /// MatMul was its last reader.
    fn bypass(&mut self, graph: &Editor, value: u32, transpose: usize) -> Option<u32> {
        if update_consumer_count(graph, value, &mut self.counts) == 0 {
            self.removed.push(transpose);
        }
        graph.node(transpose)?.inputs.first().copied().flatten()
    }

    fn fuse(&mut self, graph: &mut Editor, index: usize) -> bool {
        // A MatMul or a FusedMatMul.
        let Some(node) = graph
            .node(index)
            .filter(|n| {
                is_supported_optype_version_and_domain(n, "MatMul", &[9, 13], STANDARD)
                    || is_supported_optype_version_and_domain(n, "FusedMatMul", &[1], CONTRIB)
            })
            .cloned()
        else {
            return false;
        };
        let is_fused = node.op_type == "FusedMatMul";
        let left_input = node.inputs.first().copied().flatten();
        let right_input = node.inputs.get(1).copied().flatten();
        if !is_allowed_data_type(graph, left_input) || !is_allowed_data_type(graph, right_input) {
            return false;
        }
        // The same value on both sides is left alone, as in the original.
        if left_input == right_input {
            return false;
        }
        let mut left = None;
        if !is_fused || !flag(&node, "transBatchA") {
            left = self.input_transpose(graph, left_input);
        }
        let mut right = None;
        if !is_fused || !flag(&node, "transBatchB") {
            right = self.input_transpose(graph, right_input);
        }
        // A side that moves the batch needs both inputs of the same rank.
        if left.is_some_and(|(_, t)| t.batch) || right.is_some_and(|(_, t)| t.batch) {
            let rank = |v| dims(graph, v).map(<[_]>::len);
            let (l, r) = (rank(left_input), rank(right_input));
            if l.is_none() || r.is_none() || l != r {
                left = left.filter(|(_, t)| !t.batch);
                right = right.filter(|(_, t)| !t.batch);
            }
        }
        if left.is_none() && right.is_none() {
            return false;
        }
        let (mut trans_a, mut trans_b) = (Trans::default(), Trans::default());
        let mut inputs = vec![left_input, right_input];
        if let (Some((transpose, t)), Some(value)) = (left, left_input) {
            trans_a = t;
            inputs[0] = self.bypass(graph, value, transpose);
        }
        if let (Some((transpose, t)), Some(value)) = (right, right_input) {
            trans_b = t;
            inputs[1] = self.bypass(graph, value, transpose);
        }
        let mut alpha = DEFAULT_ALPHA;
        if is_fused {
            trans_a.trans ^= flag(&node, "transA");
            trans_b.trans ^= flag(&node, "transB");
            trans_a.batch ^= flag(&node, "transBatchA");
            trans_b.batch ^= flag(&node, "transBatchB");
            if let Some(a) = node.attribute("alpha").and_then(Attribute::as_float) {
                alpha = a;
            }
        }
        let int = |name: &str, v: bool| Attribute {
            name: name.to_string(),
            value: AttrValue::Int(i64::from(v)),
        };
        let fused = Node {
            name: graph.generate_node_name(&format!("{}/MatmulTransposeFusion/", node.name)),
            domain: CONTRIB.to_string(),
            op_type: "FusedMatMul".to_string(),
            overload: String::new(),
            version: FUSED_MATMUL_VERSION,
            inputs,
            outputs: vec![node.outputs.first().copied().flatten()],
            attributes: vec![
                int("transA", trans_a.trans),
                int("transB", trans_b.trans),
                int("transBatchA", trans_a.batch),
                int("transBatchB", trans_b.batch),
                Attribute { name: "alpha".to_string(), value: AttrValue::Float(alpha) },
            ],
        };
        let fused = graph.add_node(fused);
        graph.finalize_node_fusion(fused, index);
        true
    }
}

impl GraphTransformer for MatmulTransposeFusion {
    fn name(&self) -> &str {
        "MatmulTransposeFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        let mut pass = Pass { counts: BTreeMap::new(), removed: Vec::new() };
        // The pass removes a Cast before the MatMul that reads it and the Transposes at the end: every node of the
        // order is there when its turn comes.
        for index in graph.topological_order() {
            modified |= recurse(self, graph, weights, index, level)?;
            modified |= pass.fuse(graph, index);
        }
        for index in pass.removed {
            graph.remove_node(index);
        }
        Ok(modified)
    }
}
