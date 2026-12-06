// Origin: 75cf34a4ecae6d4f729d32d3ba1a20e19c053eb863e7b170d83380acbbc5e1f6
// Origin: b47728faa27ad057847734c73689fba1925174d80f575cb05fb45ace88212b6b
//! The helpers of the original's optimizer and graph utilities that the encoder fusions use (026 FR-126): constant
//! scalars of an expected value, the element types of the inputs of a node, its first parent or child of an operator
//! and the shapes of its values.

use crate::model::{AttrValue, Node, Weight};
use crate::optimize::graph_edit::{Editor, is_scalar, since_version, weight_f64s, weight_i64s};
use crate::tensor::{DataType, Dim};

/// The absolute tolerance of [`is_initializer_with_expected_value`].
const ATOL: f64 = 1e-8;
/// Its relative tolerance.
const RTOL: f64 = 1e-5;

/// The constant weight a value is, by the original's `GetConstantInitializer`.
pub fn constant_weight<'a, 'w>(
    graph: &Editor,
    weights: &'a [Weight<'w>],
    value: Option<u32>,
) -> Option<&'a Weight<'w>> {
    let tensor = graph.constant_value(value)?;
    weights.get(tensor as usize)
}

/// Whether a value is a constant scalar of a floating type equal to `expected` within the original's tolerance, as
/// its `IsInitializerWithExpectedValue` of a float; a value of half precision reaches here in single precision.
#[must_use]
pub fn is_initializer_with_expected_value(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
    expected: f32,
) -> bool {
    scalar_weight(graph, weights, value, true).is_some_and(|w| float_weight_is(w, expected))
}

/// Whether a value is a scalar weight of this graph, constant or not, of a floating type equal to `expected`, as the
/// original's `IsInitializerWithExpectedValue` of a float that does not ask for a constant.
#[must_use]
pub fn is_initialized_with_expected_value(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
    expected: f32,
) -> bool {
    scalar_weight(graph, weights, value, false).is_some_and(|w| float_weight_is(w, expected))
}

/// Whether the first element of a floating weight is `expected` within the original's tolerance.
fn float_weight_is(weight: &Weight<'_>, expected: f32) -> bool {
    let Some(&first) = weight_f64s(weight).first() else { return false };
    let expected = f64::from(expected);
    match weight.dtype {
        DataType::F32 => {
            if first.is_nan() || first.is_infinite() {
                return first.is_infinite()
                    && expected.is_infinite()
                    && first.is_sign_negative() == expected.is_sign_negative();
            }
            within_tolerance(first, expected)
        }
        DataType::F64 => {
            !first.is_nan() && !first.is_infinite() && within_tolerance(first, expected)
        }
        _ => false,
    }
}

/// The original's comparison `!(diff > atol + rtol * |expected|)`: an expected NaN matches any finite element.
fn within_tolerance(first: f64, expected: f64) -> bool {
    let diff = (first - expected).abs();
    diff.partial_cmp(&(ATOL + RTOL * expected.abs())) != Some(std::cmp::Ordering::Greater)
}

/// The element type of a value, if it is known.
#[must_use]
pub fn value_dtype(graph: &Editor, value: Option<u32>) -> Option<DataType> {
    value.and_then(|v| graph.value(v)).and_then(|v| v.ty.as_ref()).map(|t| t.dtype)
}

/// The dimensions of a value, if its shape is known.
#[must_use]
pub fn value_dims(graph: &Editor, value: Option<u32>) -> Option<Vec<Dim>> {
    let ty = value.and_then(|v| graph.value(v)).and_then(|v| v.ty.as_ref())?;
    ty.shape.as_ref().map(|s| s.dims().to_vec())
}

/// Whether every input of a node is of one of `types`, as the original's `IsSupportedDataType`.
#[must_use]
pub fn is_supported_data_type(graph: &Editor, node: usize, types: &[DataType]) -> bool {
    graph.node(node).is_some_and(|n| {
        n.inputs.iter().all(|&v| value_dtype(graph, v).is_some_and(|t| types.contains(&t)))
    })
}

/// The input of a node that reads a value, as the original's `IndexOfNodeInput`.
#[must_use]
pub fn index_of_node_input(node: &Node, value: Option<u32>) -> Option<usize> {
    value.and_then(|v| node.inputs.iter().position(|i| *i == Some(v)))
}

/// How many edges leave a node, as the original's `GetOutputEdgesCount`.
#[must_use]
pub fn output_edges_count(graph: &Editor, node: usize) -> usize {
    graph.output_edges(node).len()
}

/// The node at the end of the first edge that leaves a node, as the original's `OutputNodesBegin`.
#[must_use]
pub fn first_output_node(graph: &Editor, node: usize) -> Option<usize> {
    graph.output_edges(node).first().map(|e| e.dst)
}

/// The first node of operator `op_type` that writes an input of a node, as the original's `FirstParentByType`.
#[must_use]
pub fn first_parent_by_type(graph: &Editor, node: usize, op_type: &str) -> Option<usize> {
    graph
        .input_edges(node)
        .iter()
        .map(|e| e.src)
        .find(|&s| graph.node(s).is_some_and(|n| n.op_type == op_type))
}

/// The first node of operator `op_type` that reads an output of a node, as the original's `FirstChildByType`.
#[must_use]
pub fn first_child_by_type(graph: &Editor, node: usize, op_type: &str) -> Option<usize> {
    graph
        .output_edges(node)
        .iter()
        .map(|e| e.dst)
        .find(|&d| graph.node(d).is_some_and(|n| n.op_type == op_type))
}

/// The output of a node, the first one.
#[must_use]
pub fn output0(graph: &Editor, node: usize) -> Option<u32> {
    graph.node(node).and_then(|n| n.outputs.first().copied().flatten())
}

/// Input `input` of a node.
#[must_use]
pub fn input_at(graph: &Editor, node: usize, input: usize) -> Option<u32> {
    graph.node(node).and_then(|n| n.inputs.get(input).copied().flatten())
}

/// A node of the original's own domain or of the standard one, with no outputs yet, as the original's `AddNode`
/// before `FinalizeNodeFusion` gives it the outputs of the nodes it replaces.
#[must_use]
pub fn new_node(
    name: String,
    domain: &str,
    version: i64,
    op_type: &str,
    inputs: Vec<Option<u32>>,
) -> Node {
    Node {
        name,
        domain: domain.to_string(),
        op_type: op_type.to_string(),
        overload: String::new(),
        version,
        inputs,
        outputs: Vec::new(),
        attributes: Vec::new(),
    }
}

/// Whether a tensor of `dims` is a scalar or one element of one dimension, as the original's
/// `IsScalarOr1Element1DTensor`.
fn is_scalar_or_one_element(dims: &[usize]) -> bool {
    dims.is_empty() || dims == [1]
}

/// The integer types a quantized `Clip` bound may hold, and its zero point.
const QUANTIZED_TYPES: [DataType; 5] =
    [DataType::U8, DataType::I8, DataType::U16, DataType::I16, DataType::I32];

/// The value of a bound of a `Clip` read from its input `input`: the default when it has none, a constant of one
/// single-precision element, or a `DequantizeLinear` of constants of one element; `None` when it may change.
fn clip_bound(
    graph: &Editor,
    weights: &[Weight<'_>],
    node: usize,
    input: usize,
    default: f32,
) -> Option<f32> {
    let Some(value) = input_at(graph, node, input) else { return Some(default) };
    if let Some(w) = constant_weight(graph, weights, Some(value)) {
        return (w.dims.iter().product::<usize>() == 1 && w.dtype == DataType::F32)
            .then(|| weight_f64s(w).first().map(|&v| v as f32))
            .flatten();
    }
    let producer = graph.producer(value).map(|(n, _)| n)?;
    if graph.node(producer).is_none_or(|n| n.op_type != "DequantizeLinear") {
        return None;
    }
    let constant = |i: usize| constant_weight(graph, weights, input_at(graph, producer, i));
    let (x, scale, zero_point) = (constant(0)?, constant(1)?, constant(2)?);
    if !is_scalar_or_one_element(&scale.dims)
        || !is_scalar_or_one_element(&zero_point.dims)
        || !is_scalar_or_one_element(&x.dims)
        || scale.dtype != DataType::F32
        || !QUANTIZED_TYPES.contains(&zero_point.dtype)
        || !QUANTIZED_TYPES.contains(&x.dtype)
    {
        return None;
    }
    let first = |w: &Weight<'_>| weight_f64s(w).first().map(|&v| v as f32);
    Some(first(scale)? * (first(x)? - first(zero_point)?))
}

/// The bounds of a `Clip` when they cannot change, as the original's `GetClipConstantMinMax`: its attributes before
/// opset 11, its inputs from then on, each one the lowest or the largest float when it has none.
#[must_use]
pub fn clip_constant_min_max(
    graph: &Editor,
    weights: &[Weight<'_>],
    node: usize,
) -> Option<(f32, f32)> {
    let n = graph.node(node)?;
    if since_version(n).is_some_and(|v| v < 11) {
        let attribute = |name: &str, default: f32| match n.attribute(name).map(|a| &a.value) {
            Some(AttrValue::Float(v)) => *v,
            _ => default,
        };
        return Some((attribute("min", f32::MIN), attribute("max", f32::MAX)));
    }
    Some((
        clip_bound(graph, weights, node, 1, f32::MIN)?,
        clip_bound(graph, weights, node, 2, f32::MAX)?,
    ))
}

/// The version of the standard opset the nodes of a graph were written for; 0 when it has none.
#[must_use]
pub fn standard_opset(graph: &Editor) -> i64 {
    graph
        .node_indices()
        .iter()
        .filter_map(|&i| graph.node(i))
        .filter(|n| {
            crate::onnx::normalize_domain(&n.domain)
                == crate::onnx::normalize_domain(teseladb_names::ONNX_DOMAIN_DEFAULT)
        })
        .map(|n| n.version)
        .max()
        .unwrap_or(0)
}

/// Whether a value is a weight of this graph or a constant one of a graph around it, as the original's
/// `IsInitializer` that looks at the outer scope.
#[must_use]
pub fn is_initializer(graph: &Editor, value: Option<u32>) -> bool {
    value.is_some_and(|v| graph.initializer_tensor(v).is_some())
        || graph.constant_value(value).is_some()
}

/// The weight of this graph a value is, constant or not, as the original's `GetInitializedTensor`.
#[must_use]
pub fn initialized_weight<'a, 'w>(
    graph: &Editor,
    weights: &'a [Weight<'w>],
    value: Option<u32>,
) -> Option<&'a Weight<'w>> {
    let tensor = graph.initializer_tensor(value?)?;
    weights.get(tensor as usize)
}

/// The weight a scalar value is: a constant one when `is_constant`, any weight of this graph otherwise.
fn scalar_weight<'a, 'w>(
    graph: &Editor,
    weights: &'a [Weight<'w>],
    value: Option<u32>,
    is_constant: bool,
) -> Option<&'a Weight<'w>> {
    if !value.and_then(|v| graph.value(v)).is_some_and(is_scalar) {
        return None;
    }
    if is_constant {
        constant_weight(graph, weights, value)
    } else {
        initialized_weight(graph, weights, value)
    }
}

/// Whether a value is a constant scalar of an integer type equal to `expected`, as the original's
/// `IsInitializerWithExpectedValue` of an integer.
#[must_use]
pub fn is_initializer_with_expected_int(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
    expected: i64,
) -> bool {
    scalar_weight(graph, weights, value, true)
        .and_then(weight_i64s)
        .is_some_and(|v| v.first() == Some(&expected))
}

/// Whether a value is a scalar weight of this graph, constant or not, of an integer type equal to `expected`, as the
/// original's `IsInitializerWithExpectedValue` of an integer that does not ask for a constant: a weight that is also
/// a graph input counts.
#[must_use]
pub fn is_initialized_with_expected_int(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
    expected: i64,
) -> bool {
    scalar_weight(graph, weights, value, false)
        .and_then(weight_i64s)
        .is_some_and(|v| v.first() == Some(&expected))
}

/// The value of a scalar weight of single precision, as the original's `GetScalarInitializerValue` of a float: a
/// constant one when `is_constant`, any weight of this graph otherwise.
#[must_use]
pub fn scalar_initializer_f32(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
    is_constant: bool,
) -> Option<f32> {
    let weight = scalar_weight(graph, weights, value, is_constant)?;
    if weight.dtype != DataType::F32 {
        return None;
    }
    weight.data.as_chunks::<4>().0.first().map(|c| f32::from_le_bytes(*c))
}

/// The elements of a constant weight of this graph of 32 or 64-bit integers, as the original's
/// `AppendTensorFromInitializer` that asks for a constant.
#[must_use]
pub fn tensor_from_initializer(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
) -> Option<Vec<i64>> {
    let tensor = graph.constant_initializer(graph.value_name(value?), false)?;
    weights.get(tensor as usize).and_then(weight_i64s)
}

/// Whether a value has the shape `expected`, as the original's `ValidateShape`: a size of 0 or less matches any.
#[must_use]
pub fn validate_shape(graph: &Editor, value: Option<u32>, expected: &[i64]) -> bool {
    let Some(dims) = value_dims(graph, value) else { return false };
    dims.len() == expected.len()
        && dims.iter().zip(expected).all(|(d, &e)| {
            e <= 0 || matches!(d, Dim::Value(v) if i64::try_from(*v).is_ok_and(|v| v == e))
        })
}

/// The fixed sizes of a value of rank `rank`, when all of them are known, as the original's `IsShapeKnownOnAllDims`.
#[must_use]
pub fn known_dims(graph: &Editor, value: Option<u32>, rank: usize) -> Option<Vec<i64>> {
    let dims = value_dims(graph, value)?;
    if dims.len() != rank {
        return None;
    }
    dims.iter()
        .map(|d| match d {
            Dim::Value(v) => i64::try_from(*v).ok(),
            Dim::Param(_) | Dim::Unknown => None,
        })
        .collect()
}

/// The integers of an attribute of integers, as the original's `GetRepeatedNodeAttributeValues`.
#[must_use]
pub fn ints_attribute(node: &Node, name: &str) -> Option<Vec<i64>> {
    match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Ints(v)) => Some(v.clone()),
        _ => None,
    }
}

/// Whether an attribute of integers is `expected`, as the original's `IsAttributeWithExpectedValues`.
#[must_use]
pub fn is_attribute_with_expected_values(node: &Node, name: &str, expected: &[i64]) -> bool {
    ints_attribute(node, name).is_some_and(|v| v == expected)
}

/// Whether a `Shape` gives every dimension, as the original's `IsFullShapeNode`: no `start` but 0 and no `end` but
/// the largest integer.
#[must_use]
pub fn is_full_shape_node(node: &Node) -> bool {
    let int = |name: &str| node.attribute(name).and_then(crate::model::Attribute::as_int);
    int("start").is_none_or(|s| s == 0) && int("end").is_none_or(|e| e == i64::MAX)
}

/// Removes a node and, up from it, every node left with no reader that writes no graph output, as the original's
/// `RemoveNodesWithOneOutputBottomUp`; whether it removed any.
pub fn remove_nodes_with_one_output_bottom_up(graph: &mut Editor, start: usize) -> bool {
    let mut queue = std::collections::VecDeque::from([start]);
    let mut removed: Vec<usize> = Vec::new();
    while let Some(current) = queue.pop_front() {
        if removed.contains(&current) || graph.node(current).is_none() {
            continue;
        }
        let edges = graph.output_edges(current).len();
        if edges > 1 || graph.node_produces_graph_output(current) {
            continue;
        }
        let inputs = graph.node(current).map(|n| n.inputs.clone()).unwrap_or_default();
        for (i, input) in inputs.iter().enumerate() {
            if is_initializer(graph, *input) || input.is_some_and(|v| graph.is_graph_input(v)) {
                continue;
            }
            if let Some(parent) = graph.input_node(current, i) {
                queue.push_back(parent);
            }
        }
        if current == start || edges == 0 {
            graph.remove_node(current);
            removed.push(current);
        }
    }
    !removed.is_empty()
}
