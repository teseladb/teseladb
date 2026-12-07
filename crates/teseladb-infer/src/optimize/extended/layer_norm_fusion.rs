// Origin: da0bd11f765767f80e825ec792701d45a0256ce6d59bce384b39db2f9be93687
// Origin: e7065dff9289deac1cda5363326c6fd1a7be288dcacaa0f9a1970c60e5e6604e
//! The fusion of the subgraphs of a layer normalization into one `LayerNormalization` node, and of the root mean square
//! normalization into one `SimplifiedLayerNormalization` node (026 FR-126), from the original's `LayerNormFusion` and
//! `SimplifiedLayerNormFusion`.
//!
//! ```text
//! +---------------------+
//! |                     v
//! X --> ReduceMean --> Sub --> Pow --> ReduceMean --> Add --> Sqrt --> Div --> Mul --> Add
//!                       |                                               ^
//!                       +-----------------------------------------------+
//! ```
//!
//! The layer normalization also takes the duplicated `Sub` of older exporters, a `Cast` before the `Pow` (between it
//! and the `Sub`, or on its exponent), a `Cast` on the input and a `Cast` between the `Div` and the `Mul`: the
//! normalization computes in single or double precision whatever the types of its input and scale.
//!
//! ```text
//! X --> Pow --> ReduceMean --> Add --> Sqrt --> Div --> Mul
//! |                                              ^
//! +----------------------------------------------+
//! ```
//!
//! The root mean square normalization takes the casts only where the device of the node allows inputs and scale of
//! different types, which the CPU does not.

use super::Level;
use super::utils::{
    constant_weight, first_child_by_type, first_output_node, first_parent_by_type, input_at,
    new_node, output_edges_count, output0, standard_opset, value_dims, value_dtype,
};
use crate::model::{AttrValue, Attribute, Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{
    Editor, is_supported_optype_version_and_domain, weight_f64s, weight_i64s,
};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim};

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
/// The element types the normalizations take; half precision reaches the optimizers in single precision.
const SUPPORTED_TYPES: [DataType; 2] = [DataType::F32, DataType::F64];
/// The epsilon of a normalization whose `Add` has no constant one.
const DEFAULT_LAYERNORM_EPSILON: f32 = 1e-5;
/// The standard opset from which `LayerNormalization` is a standard operator.
const STANDARD_LAYER_NORM_OPSET: i64 = 17;
/// The versions of the schema of `Cast`.
const CAST_VERSIONS: [i64; 7] = [9, 13, 19, 21, 23, 24, 25];
const BINARY_VERSIONS: [i64; 3] = [7, 13, 14];
const REDUCE_MEAN_VERSIONS: [i64; 4] = [1, 11, 13, 18];
const POW_VERSIONS: [i64; 4] = [7, 12, 13, 15];

fn is_op(graph: &Editor, node: usize, op: &str, versions: &[i64]) -> bool {
    graph
        .node(node)
        .is_some_and(|n| is_supported_optype_version_and_domain(n, op, versions, DOMAIN))
}

/// Whether the first `first_n` inputs of a node (all of them for `None`) are of the supported types.
fn is_supported_data_type(graph: &Editor, node: usize, first_n: Option<usize>) -> bool {
    graph.node(node).is_some_and(|n| {
        n.inputs
            .iter()
            .take(first_n.unwrap_or(usize::MAX))
            .all(|&v| value_dtype(graph, v).is_some_and(|t| SUPPORTED_TYPES.contains(&t)))
    })
}

/// The original's `CheckAxesOnReduceMean`: the axes, made negative, are consecutive and end at the last dimension.
fn check_axes_on_reduce_mean(axes: &mut Vec<i64>, rank: Option<i64>) -> bool {
    axes.sort_unstable();
    if axes.last().is_some_and(|&a| a > 0) {
        let Some(rank) = rank else { return false };
        for a in axes.iter_mut() {
            if *a >= 0 {
                *a -= rank;
            }
        }
        axes.sort_unstable();
    }
    if axes.windows(2).any(|w| w[1] != w[0] + 1) {
        axes.clear();
    }
    axes.last() == Some(&-1)
}

/// The axes of a `ReduceMean`: its attribute, or its constant second input.
fn reduce_mean_axes(graph: &Editor, weights: &[Weight<'_>], node: usize) -> Vec<i64> {
    let Some(n) = graph.node(node) else { return Vec::new() };
    if let Some(a) = n.attribute("axes") {
        return match &a.value {
            AttrValue::Ints(v) => v.clone(),
            AttrValue::Int(v) => vec![*v],
            _ => Vec::new(),
        };
    }
    if n.inputs.len() == 2
        && let Some(w) = constant_weight(graph, weights, n.inputs[1])
    {
        return weight_i64s(w).unwrap_or_default();
    }
    Vec::new()
}

/// The rank of a value, when its shape is known.
fn rank_of(graph: &Editor, value: Option<u32>) -> Option<i64> {
    value_dims(graph, value).and_then(|d| i64::try_from(d.len()).ok())
}

/// The epsilon of the constant weight `value` when it is one float, else the default.
fn epsilon_of(graph: &Editor, weights: &[Weight<'_>], value: Option<u32>) -> f32 {
    match constant_weight(graph, weights, value) {
        Some(w) if w.dtype == DataType::F32 && w.data.len() == 4 => {
            f32::from_le_bytes([w.data[0], w.data[1], w.data[2], w.data[3]])
        }
        _ => DEFAULT_LAYERNORM_EPSILON,
    }
}

/// The node of a normalization with its attributes: epsilon, the stash type when an input is of double precision,
/// and the first axis.
fn normalization_node(
    graph: &Editor,
    name: String,
    op: &str,
    inputs: Vec<Option<u32>>,
    epsilon: f32,
    axis: i64,
) -> Node {
    let mut node = new_node(name, DOMAIN, standard_opset(graph), op, inputs.clone());
    node.attributes
        .push(Attribute { name: "epsilon".to_string(), value: AttrValue::Float(epsilon) });
    let double = inputs.iter().take(2).any(|&v| value_dtype(graph, v) == Some(DataType::F64));
    if double {
        let code = i64::from(DataType::F64.format_code());
        node.attributes
            .push(Attribute { name: "stash_type".to_string(), value: AttrValue::Int(code) });
    }
    node.attributes.push(Attribute { name: "axis".to_string(), value: AttrValue::Int(axis) });
    node
}

/// The input of `node` of `rank` dimensions, the last one that is.
fn input_of_rank(graph: &Editor, node: usize, rank: usize) -> Option<Option<u32>> {
    let n = graph.node(node)?;
    n.inputs.iter().copied().rev().find(|&v| value_dims(graph, v).is_some_and(|d| d.len() == rank))
}

/// The size of a dimension as the original reads it: 0 when it is not a fixed size.
fn dim_value(d: &Dim) -> usize {
    match d {
        Dim::Value(v) => *v,
        _ => 0,
    }
}

/// The transformer of the layer normalization, at the level it is registered at.
#[derive(Clone, Copy, Debug)]
pub struct LayerNormFusion {
    level: Level,
    allow_contrib_op_in_level_1: bool,
}

impl LayerNormFusion {
    /// The fusion registered at `level`.
    #[must_use]
    pub fn new(level: Level) -> LayerNormFusion {
        LayerNormFusion { level, allow_contrib_op_in_level_1: false }
    }

    /// The fusion registered at `level` that, at level 1, also fuses before the standard operator exists.
    #[must_use]
    pub fn with_contrib_op_in_level_1(level: Level) -> LayerNormFusion {
        LayerNormFusion { level, allow_contrib_op_in_level_1: true }
    }
}

/// A match of the layer normalization: the nodes to fuse and the inputs and attributes of the fused node.
struct LayerNormMatch {
    nodes: Vec<usize>,
    inputs: Vec<Option<u32>>,
    epsilon: f32,
    axis: i64,
    mul: usize,
}

/// The `Sub` nodes that read a `ReduceMean`: one, or two from older exporters; `None` when another node reads it.
fn sub_children(graph: &Editor, reduce_mean: usize) -> Option<(usize, Option<usize>)> {
    let mut subs = Vec::new();
    for e in graph.output_edges(reduce_mean) {
        if graph.node(e.dst).is_none_or(|n| n.op_type != "Sub") {
            return None;
        }
        subs.push(e.dst);
    }
    match subs.as_slice() {
        [s] => Some((*s, None)),
        [s, d] => Some((*s, Some(*d))),
        _ => None,
    }
}

/// The first input of a `Sub` that is not the output of the `ReduceMean`.
fn sub_input(graph: &Editor, sub: usize, mean: Option<u32>) -> Option<Option<u32>> {
    graph.node(sub)?.inputs.iter().copied().find(|&v| v != mean)
}

fn match_layer_norm(
    graph: &Editor,
    weights: &[Weight<'_>],
    reduce_mean: usize,
) -> Option<LayerNormMatch> {
    let edges = output_edges_count(graph, reduce_mean);
    if !is_op(graph, reduce_mean, "ReduceMean", &REDUCE_MEAN_VERSIONS)
        || (edges != 1 && edges != 2)
        || graph.node_produces_graph_output(reduce_mean)
        || !is_supported_data_type(graph, reduce_mean, Some(1))
    {
        return None;
    }
    let mut nodes = vec![reduce_mean];
    let (sub, sub_dup) = sub_children(graph, reduce_mean)?;
    if !is_op(graph, sub, "Sub", &BINARY_VERSIONS) || !is_supported_data_type(graph, sub, None) {
        return None;
    }
    nodes.push(sub);
    let mean = output0(graph, reduce_mean);
    let x = input_at(graph, reduce_mean, 0);
    if x.is_none() || sub_input(graph, sub, mean)? != x {
        return None;
    }
    if let Some(dup) = sub_dup
        && sub_input(graph, dup, mean)? != x
    {
        return None;
    }
    let sub_count = if sub_dup.is_some() { 2 } else { 1 };
    // A Cast on the input read by the subgraph alone goes too.
    let leading_cast = graph.input_node(reduce_mean, 0).filter(|&c| {
        is_op(graph, c, "Cast", &CAST_VERSIONS) && graph.check_output_edges(c, sub_count + 1)
    });
    if let Some(c) = leading_cast {
        nodes.insert(0, c);
    }
    // A Cast after the Sub, read by the Pow and the Div.
    let mut cast1 = None;
    if sub_dup.is_none() && output_edges_count(graph, sub) == 1 {
        let c = first_output_node(graph, sub)?;
        if is_op(graph, c, "Cast", &CAST_VERSIONS)
            && graph.check_output_edges(c, 2)
            && is_supported_data_type(graph, c, None)
        {
            cast1 = Some(c);
            nodes.push(c);
        }
    }
    let sub_edges = if sub_count == 1 && cast1.is_none() { 2 } else { 1 };
    if !graph.check_output_edges(sub, sub_edges) {
        return None;
    }
    let mut div = first_child_by_type(graph, cast1.unwrap_or(sub), "Div");
    if let Some(dup) = sub_dup {
        if !is_op(graph, dup, "Sub", &BINARY_VERSIONS)
            || !graph.check_output_edges(sub, 1)
            || !is_supported_data_type(graph, dup, None)
        {
            return None;
        }
        nodes.push(dup);
        if div.is_none() {
            div = first_child_by_type(graph, dup, "Div");
        }
    }
    let div = div?;
    if !is_op(graph, div, "Div", &BINARY_VERSIONS)
        || !graph.check_output_edges(div, 1)
        || !is_supported_data_type(graph, div, None)
    {
        return None;
    }
    nodes.push(div);
    let sqrt = first_parent_by_type(graph, div, "Sqrt")?;
    if !is_op(graph, sqrt, "Sqrt", &[6, 13])
        || !graph.check_output_edges(sqrt, 1)
        || !is_supported_data_type(graph, sqrt, None)
    {
        return None;
    }
    nodes.push(sqrt);
    let add2 = graph.input_edges(sqrt).first()?.src;
    if !is_op(graph, add2, "Add", &BINARY_VERSIONS)
        || !graph.check_output_edges(add2, 1)
        || !is_supported_data_type(graph, add2, None)
    {
        return None;
    }
    nodes.push(add2);
    let reduce_mean2 = first_parent_by_type(graph, add2, "ReduceMean")?;
    if !is_op(graph, reduce_mean2, "ReduceMean", &REDUCE_MEAN_VERSIONS)
        || !graph.check_output_edges(reduce_mean2, 1)
        || !is_supported_data_type(graph, reduce_mean2, Some(1))
    {
        return None;
    }
    nodes.push(reduce_mean2);
    let pow = graph.input_edges(reduce_mean2).first()?.src;
    if !is_op(graph, pow, "Pow", &POW_VERSIONS)
        || !graph.check_output_edges(pow, 1)
        || !is_supported_data_type(graph, pow, None)
    {
        return None;
    }
    nodes.push(pow);
    // A Cast between the Sub and the Pow, or on the exponent of the Pow.
    match first_parent_by_type(graph, pow, "Cast") {
        Some(c) if Some(c) != cast1 => {
            if !is_op(graph, c, "Cast", &CAST_VERSIONS) || !graph.check_output_edges(c, 1) {
                return None;
            }
            nodes.push(c);
        }
        Some(_) => {}
        None => {
            let sub2 = first_parent_by_type(graph, pow, "Sub")?;
            if sub2 != sub && Some(sub2) != sub_dup {
                return None;
            }
        }
    }
    // A Cast between the Div and the Mul.
    let mut next = first_output_node(graph, div)?;
    if is_op(graph, next, "Cast", &CAST_VERSIONS) && graph.check_output_edges(next, 1) {
        nodes.push(next);
        next = first_output_node(graph, next)?;
    }
    let mul = next;
    if !is_op(graph, mul, "Mul", &BINARY_VERSIONS)
        || !graph.check_output_edges(mul, 1)
        || !is_supported_data_type(graph, mul, None)
    {
        return None;
    }
    nodes.push(mul);
    // The outputs of the last Add go to the fused node: the count of its edges does not matter.
    let last_add = first_output_node(graph, mul)?;
    if !is_op(graph, last_add, "Add", &BINARY_VERSIONS)
        || !is_supported_data_type(graph, last_add, None)
    {
        return None;
    }
    nodes.push(last_add);
    let mut axes = reduce_mean_axes(graph, weights, reduce_mean);
    let mut axes2 = reduce_mean_axes(graph, weights, reduce_mean2);
    if axes.is_empty() || axes2.is_empty() {
        return None;
    }
    let rank = rank_of(graph, x);
    if !check_axes_on_reduce_mean(&mut axes, rank)
        || !check_axes_on_reduce_mean(&mut axes2, rank)
        || axes != axes2
    {
        return None;
    }
    // The unfused graph may give an empty tensor, but LayerNormalization refuses a normalized extent of zero; a
    // symbolic dimension is not taken as zero.
    if let Some(dims) = value_dims(graph, x) {
        let rank = i64::try_from(dims.len()).ok()?;
        let zero = |a: &i64| {
            usize::try_from(a + rank).ok().and_then(|i| dims.get(i)) == Some(&Dim::Value(0))
        };
        if axes.iter().any(zero) {
            return None;
        }
    }
    // Scale and bias of one dimension: those of more are for training only.
    if axes.len() != 1 {
        return None;
    }
    let scale = input_of_rank(graph, mul, axes.len())?;
    let bias = input_of_rank(graph, last_add, axes.len())?;
    let scale_dims = value_dims(graph, scale)?;
    let bias_dims = value_dims(graph, bias)?;
    if scale_dims.iter().zip(&bias_dims).any(|(s, b)| dim_value(s) != dim_value(b)) {
        return None;
    }
    let x_input = match leading_cast {
        Some(c) => input_at(graph, c, 0),
        None => x,
    };
    let epsilon = epsilon_of(graph, weights, input_at(graph, add2, 1));
    Some(LayerNormMatch { nodes, inputs: vec![x_input, scale, bias], epsilon, axis: axes[0], mul })
}

impl GraphTransformer for LayerNormFusion {
    fn name(&self) -> &str {
        match self.level {
            Level::L1 => "LayerNormFusionL1",
            Level::L2 => "LayerNormFusionL2",
        }
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let standard = standard_opset(graph) >= STANDARD_LAYER_NORM_OPSET;
        let fuse_in_level_1 = standard || self.allow_contrib_op_in_level_1;
        // A fusion registered at level 1 that may fuse has already fused what level 2 would.
        if (self.level == Level::L1) != fuse_in_level_1 {
            return Ok(false);
        }
        let mut modified = false;
        for index in graph.topological_order() {
            if graph.node(index).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            let Some(m) = match_layer_norm(graph, weights, index)
                .filter(|m| graph.can_finalize_fusion(&m.nodes))
            else {
                continue;
            };
            let base = graph.node(m.mul).map(|n| format!("{}/LayerNormFusion/", n.name));
            let name = graph.generate_node_name(&base.unwrap_or_default());
            let node =
                normalization_node(graph, name, "LayerNormalization", m.inputs, m.epsilon, m.axis);
            let fused = graph.add_node(node);
            graph.finalize_fusion(&m.nodes, fused);
            modified = true;
        }
        Ok(modified)
    }
}

/// Whether the exponent of a `Pow` is 2: a constant scalar, or a `Cast` of one.
fn is_pow_exponent_two(graph: &Editor, weights: &[Weight<'_>], pow: usize) -> bool {
    let exponent = input_at(graph, pow, 1);
    if exponent.is_none() {
        return false;
    }
    let scalar = |v: Option<u32>| {
        constant_weight(graph, weights, v).and_then(|w| match weight_f64s(w).as_slice() {
            [x] => Some(*x),
            _ => None,
        })
    };
    if let Some(e) = scalar(exponent) {
        return e == 2.0;
    }
    let Some(cast) = graph.input_node(pow, 1) else { return false };
    is_op(graph, cast, "Cast", &CAST_VERSIONS) && scalar(input_at(graph, cast, 0)) == Some(2.0)
}

/// Removes a node that nothing reads and is no graph output, then the nodes that wrote its inputs when nothing else
/// reads them, as the original's `RemoveNodesWithOneOutputBottomUp`.
fn remove_dead_bottom_up(graph: &mut Editor, node: usize) {
    let mut pending = vec![node];
    while let Some(n) = pending.pop() {
        if graph.node(n).is_none()
            || !graph.output_edges(n).is_empty()
            || graph.node_produces_graph_output(n)
        {
            continue;
        }
        pending.extend(graph.input_edges(n).iter().map(|e| e.src));
        graph.remove_node(n);
    }
}

/// The transformer of the root mean square normalization, for the CPU: the original's check of the device is that of
/// the CPU, whose normalization takes input and scale of the same type, so a `Cast` around the subgraph keeps it.
#[derive(Clone, Copy, Debug, Default)]
pub struct SimplifiedLayerNormFusion;

/// Whether the device of the nodes takes input and scale of different types: never on the CPU.
const SKIP_DEVICE_CHECK: bool = false;

/// A match of the root mean square normalization.
struct SimplifiedMatch {
    nodes: Vec<usize>,
    inputs: Vec<Option<u32>>,
    epsilon: f32,
    axis: i64,
    mul: usize,
}

fn match_simplified(
    graph: &Editor,
    weights: &[Weight<'_>],
    pow: usize,
    skip_device_check: bool,
) -> Option<SimplifiedMatch> {
    if !is_op(graph, pow, "Pow", &POW_VERSIONS)
        || !graph.check_output_edges(pow, 1)
        || !is_supported_data_type(graph, pow, Some(1))
        || !is_pow_exponent_two(graph, weights, pow)
    {
        return None;
    }
    let mut nodes = vec![pow];
    let reduce_mean = first_child_by_type(graph, pow, "ReduceMean")?;
    if !is_op(graph, reduce_mean, "ReduceMean", &REDUCE_MEAN_VERSIONS)
        || !graph.check_output_edges(reduce_mean, 1)
        || !is_supported_data_type(graph, reduce_mean, Some(1))
    {
        return None;
    }
    nodes.push(reduce_mean);
    let add = first_child_by_type(graph, reduce_mean, "Add")?;
    if !is_op(graph, add, "Add", &BINARY_VERSIONS)
        || !graph.check_output_edges(add, 1)
        || !is_supported_data_type(graph, add, None)
    {
        return None;
    }
    nodes.push(add);
    let mean = output0(graph, reduce_mean);
    let add_inputs = &graph.node(add)?.inputs;
    let epsilon_input = match add_inputs.as_slice() {
        [a, b, ..] if *a == mean => *b,
        [a, b, ..] if *b == mean => *a,
        _ => return None,
    };
    let sqrt = first_child_by_type(graph, add, "Sqrt")?;
    if !is_op(graph, sqrt, "Sqrt", &[6, 13])
        || !graph.check_output_edges(sqrt, 1)
        || !is_supported_data_type(graph, sqrt, None)
    {
        return None;
    }
    nodes.push(sqrt);
    let div = first_child_by_type(graph, sqrt, "Div")?;
    if !is_op(graph, div, "Div", &BINARY_VERSIONS)
        || !graph.check_output_edges(div, 1)
        || !is_supported_data_type(graph, div, None)
    {
        return None;
    }
    nodes.push(div);
    let x = input_at(graph, pow, 0);
    if x.is_none() || input_at(graph, div, 0) != x {
        return None;
    }
    // The CPU has the normalization of input and scale of single precision alone: a Cast before or after the
    // subgraph fuses only when the device check is skipped.
    let mut leading_cast = None;
    if skip_device_check
        && let Some(c) = graph.input_node(pow, 0)
        && is_op(graph, c, "Cast", &CAST_VERSIONS)
        && graph.check_output_edges(c, 2)
    {
        nodes.insert(0, c);
        leading_cast = Some(c);
    }
    let mut next = first_output_node(graph, div)?;
    if is_op(graph, next, "Cast", &CAST_VERSIONS) && graph.check_output_edges(next, 1) {
        if !skip_device_check {
            return None;
        }
        nodes.push(next);
        next = first_output_node(graph, next)?;
    }
    let mul = next;
    if !is_op(graph, mul, "Mul", &BINARY_VERSIONS) || !is_supported_data_type(graph, mul, None) {
        return None;
    }
    nodes.push(mul);
    let mut axes = reduce_mean_axes(graph, weights, reduce_mean);
    if axes.is_empty()
        || !check_axes_on_reduce_mean(&mut axes, rank_of(graph, input_at(graph, reduce_mean, 0)))
    {
        return None;
    }
    if axes.len() != 1 {
        return None;
    }
    // The scale has one dimension.
    let scale = input_of_rank(graph, mul, 1)?;
    let x_input = match leading_cast {
        Some(c) => input_at(graph, c, 0),
        None => x,
    };
    let epsilon = epsilon_of(graph, weights, epsilon_input);
    Some(SimplifiedMatch { nodes, inputs: vec![x_input, scale], epsilon, axis: axes[0], mul })
}

impl GraphTransformer for SimplifiedLayerNormFusion {
    fn name(&self) -> &str {
        "SimplifiedLayerNormFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for index in graph.topological_order() {
            if graph.node(index).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            let Some(m) = match_simplified(graph, weights, index, SKIP_DEVICE_CHECK)
                .filter(|m| graph.can_finalize_fusion(&m.nodes))
            else {
                continue;
            };
            let base = graph.node(m.mul).map(|n| format!("{}/SimplifiedLayerNormFusion/", n.name));
            let name = graph.generate_node_name(&base.unwrap_or_default());
            let op = "SimplifiedLayerNormalization";
            let node = normalization_node(graph, name, op, m.inputs.clone(), m.epsilon, m.axis);
            // The producers of the inputs of the first node that the fused node does not read may be left with no
            // reader: the exponent of the Pow and what writes it.
            let first = m.nodes[0];
            let mut unused: Vec<usize> = graph.input_node(index, 1).into_iter().collect();
            for e in graph.input_edges(first) {
                if !m.inputs.contains(&Some(e.value)) {
                    unused.push(e.src);
                }
            }
            let fused = graph.add_node(node);
            graph.finalize_fusion(&m.nodes, fused);
            for n in unused {
                remove_dead_bottom_up(graph, n);
            }
            modified = true;
        }
        Ok(modified)
    }
}
