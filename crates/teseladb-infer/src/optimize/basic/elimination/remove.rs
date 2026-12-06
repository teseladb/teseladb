// Origin: e17ee944b6761a0c2cc27ea60f9a9eaba6d35a9ddc7f5c0446f8e92e8bf5c2a8
// Origin: 3cbed5d1d76e44a56972516c33572150960242c63deb4e7911f4bf1f32fcdbdf
// Origin: 240d89c43238092b09ebbb8f2e486c93270f2c58fa00e74124ced495765759f9
// Origin: d8575387ddab14fe4124c31f72d17c8974a7a83130049b498c51cba5c60f19eb
// Origin: 03d49e523cb0a06bed8b64fed14b0e1cee884d419ded079ddf8f6f832653dd29
// Origin: 9e1bf88960ed2e670d3c2d1ce5255e0b36493e051685160d9b5332bc87e54a14
// Origin: 3893ede5b6abae9218c13a02a8eab011b19c5808847b725d4de37d2196f61f35
// Origin: a2324ac1e980b54b83cbe826f31fa3a72c6618de0bb559cefe99591afd919e2b
// Origin: 1f0a30c52acab2983f12f4e86d1e413da2d3b16daf0c865950c69bdf641e3002
// Origin: 8b1b3b9783270b6d01dd18479106a20dd2ea50d4cfef3fab8861e97623ed50c0
// Origin: 8379a54b07ffc9a42553feafa80f4741c8c751b0d091419a9eaa2b6077df0946
// Origin: 7c06734ed3e2e9470c3e5461321a9ee1477f46fe9dc5b8c641dc44dbb4c8aed0
// Origin: 03bd3d28f4dce610c3308bde67f490fd7f2ddecbc4b06b338d25ed2eb95cd9ca
// Origin: d2f7b9157c934bafc22012fd99989ce534d3a13fd356522006af654c763a45ae
// Origin: 0802235cfe04ace6cd1173a46c34ea785d7c2a28ee2251476bcf27d3b4a6f3cc
// Origin: e8d45fc152f963a07c10455677d8ba02900cb28eb8d21286d0e2960ca7cd5b3e
//! The rewrite rules that remove a node that changes nothing (026 FR-126), from the original's identity, slice,
//! dropout, expand, cast, cast chain, pre-shape and no-op eliminations.

use crate::model::Weight;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{
    Editor, input_index, is_attribute_with_expected_value, is_supported_optype_version_and_domain,
    matches_op_since_version, output_index, weight_f64s, weight_i64s,
};
use crate::optimize::rule::{RewriteRule, RuleEffect};
use crate::tensor::{DataType, Dim};

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

/// The body most of these rules share: the node goes and its readers read its input.
fn remove(graph: &mut Editor, node: usize) -> RuleEffect {
    if graph.remove_node_and_merge(node) {
        RuleEffect::RemovedCurrentNode
    } else {
        RuleEffect::None
    }
}

macro_rules! removing_rule {
    ($rule:ident, $name:literal, $targets:expr, $condition:ident) => {
        impl RewriteRule for $rule {
            fn name(&self) -> &str {
                $name
            }

            fn target_op_types(&self) -> &[&str] {
                $targets
            }

            fn satisfy_condition(
                &self,
                graph: &Editor,
                weights: &[Weight<'_>],
                node: usize,
            ) -> bool {
                $condition(graph, weights, node)
            }

            fn apply(
                &self,
                graph: &mut Editor,
                _: &mut Vec<Weight<'_>>,
                node: usize,
            ) -> Result<RuleEffect, OptimizeError> {
                Ok(remove(graph, node))
            }
        }
    };
}

/// Removes an Identity whose input is read by it alone and is no graph output; one that writes a graph output gives
/// that output to the node before it.
#[derive(Clone, Copy, Debug, Default)]
pub struct EliminateIdentity;

impl RewriteRule for EliminateIdentity {
    fn name(&self) -> &str {
        "EliminateIdentity"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Identity"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
        if graph.can_remove_node(node) {
            return true;
        }
        let Some(n) = graph.node(node) else { return false };
        if !graph.output_edges(node).is_empty()
            || n.outputs.len() != 1
            || !graph.node_produces_graph_output(node)
        {
            return false;
        }
        let Some(input_node) = graph.input_node(node, 0) else { return false };
        let Some(input) = graph.node(input_node) else { return false };
        if input.op_type == "YieldOp" {
            return false;
        }
        let Some(src) = n.inputs.first().copied().flatten().and_then(|v| output_index(input, v))
        else {
            return false;
        };
        if input.outputs[src].is_some_and(|v| graph.is_graph_output(v)) {
            return false;
        }
        graph.output_edges_of(input_node, src).len() <= 1
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        if !graph.node_produces_graph_output(node) {
            return Ok(remove(graph, node));
        }
        // The node before writes the graph output in place of the Identity.
        let n =
            graph.node(node).ok_or_else(|| OptimizeError::new("EliminateIdentity", "no node"))?;
        let output = n.outputs[0];
        let input = n.inputs[0];
        let input_node = graph
            .input_node(node, 0)
            .ok_or_else(|| OptimizeError::new("EliminateIdentity", "no input node"))?;
        let src = graph
            .node(input_node)
            .and_then(|p| input.and_then(|v| output_index(p, v)))
            .ok_or_else(|| OptimizeError::new("EliminateIdentity", "no input value"))?;
        graph.remove_node(node);
        if let Some(p) = graph.node_mut(input_node) {
            p.outputs[src] = output;
        }
        Ok(RuleEffect::RemovedCurrentNode)
    }
}

/// Removes a Slice of start 0 and end past the end on every axis, with steps of 1.
#[derive(Clone, Copy, Debug, Default)]
pub struct EliminateSlice;

fn slice_condition(graph: &Editor, weights: &[Weight<'_>], node: usize) -> bool {
    let Some(n) = graph.node(node) else { return false };
    if !is_supported_optype_version_and_domain(n, "Slice", &[1, 10, 11, 13], STANDARD)
        || !graph.can_remove_node(node)
    {
        return false;
    }
    let ints = |name: &str| n.attribute(name).and_then(|a| a.as_ints()).map(<[i64]>::to_vec);
    let (starts, ends) = if matches_op_since_version(n, &[1]) {
        let (Some(starts), Some(ends)) = (ints("starts"), ints("ends")) else { return false };
        if starts.len() != ends.len() || ints("axes").is_some_and(|a| a.len() != starts.len()) {
            return false;
        }
        (starts, ends)
    } else {
        let input = |i: usize| n.inputs.get(i).copied().flatten();
        let constant =
            |i: usize| graph.constant_value(input(i)).and_then(|t| weights.get(t as usize));
        let (Some(starts), Some(ends)) = (constant(1), constant(2)) else { return false };
        let starts = weight_i64s(starts).unwrap_or_default();
        let ends = weight_i64s(ends).unwrap_or_default();
        if starts.is_empty() || ends.is_empty() || starts.len() != ends.len() {
            return false;
        }
        if input(3).is_some() {
            let Some(axes) = constant(3) else { return false };
            if axes.dims.len() != 1 || axes.dims[0] != starts.len() {
                return false;
            }
            if input(4).is_some() {
                let Some(steps) = constant(4) else { return false };
                let steps = weight_i64s(steps).unwrap_or_default();
                if steps.len() != starts.len() || steps.iter().any(|&s| s != 1) {
                    return false;
                }
            }
        }
        (starts, ends)
    };
    starts.iter().zip(&ends).all(|(&s, &e)| s == 0 && e == i64::MAX)
}

removing_rule!(EliminateSlice, "EliminateSlice", &["Slice"], slice_condition);

/// Removes a Dropout whose mask nothing reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct EliminateDropout;

fn dropout_condition(graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
    graph.node(node).is_some_and(|n| {
        is_supported_optype_version_and_domain(n, "Dropout", &[1, 6, 7, 10, 12, 13, 22], STANDARD)
    }) && graph.can_remove_node(node)
        && !graph.is_output_used(node, 1)
}

removing_rule!(EliminateDropout, "EliminateDropout", &["Dropout"], dropout_condition);

/// Removes an Expand to a shape its input already has, by broadcasting.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExpandElimination;

fn expand_condition(graph: &Editor, weights: &[Weight<'_>], node: usize) -> bool {
    if !graph.can_remove_node(node) {
        return false;
    }
    let Some(n) = graph.node(node) else { return false };
    let input = n.inputs.first().copied().flatten().and_then(|v| graph.value(v));
    let Some(shape) = input.and_then(|v| v.ty.as_ref()).and_then(|t| t.shape.as_ref()) else {
        return false;
    };
    let target = graph
        .constant_value(n.inputs.get(1).copied().flatten())
        .and_then(|t| weights.get(t as usize));
    let Some(target) = target else { return false };
    if target.dims.len() != 1 || target.dims[0] == 0 || target.dtype != DataType::I64 {
        return false;
    }
    let target = weight_i64s(target).unwrap_or_default();
    let dims = shape.dims();
    if dims.len() < target.len() {
        return false;
    }
    dims.iter().rev().zip(target.iter().rev()).all(|(d, &t)| match d {
        Dim::Value(v) => i64::try_from(*v).is_ok_and(|v| v == t) || t <= 1,
        _ => t <= 1,
    })
}

removing_rule!(ExpandElimination, "ExpandElimination", &["Expand"], expand_condition);

/// Removes a Cast to the type its input already has.
#[derive(Clone, Copy, Debug, Default)]
pub struct CastElimination;

fn cast_condition(graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
    if !graph.can_remove_node(node) {
        return false;
    }
    let Some(n) = graph.node(node) else { return false };
    let input = n.inputs.first().copied().flatten().and_then(|v| graph.value(v));
    let Some(ty) = input.and_then(|v| v.ty.as_ref()) else { return false };
    is_attribute_with_expected_value(n, "to", i64::from(ty.dtype.format_code()))
}

removing_rule!(CastElimination, "CastElimination", &["Cast"], cast_condition);

/// Removes a Cast whose only reader is another Cast: the second casts the input of the first.
#[derive(Clone, Copy, Debug, Default)]
pub struct CastChainElimination;

impl RewriteRule for CastChainElimination {
    fn name(&self) -> &str {
        "CastChainElimination"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Cast"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
        if !graph.can_remove_node(node) {
            return false;
        }
        let edges = graph.output_edges(node);
        edges.len() == 1 && graph.node(edges[0].dst).is_some_and(|n| n.op_type == "Cast")
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let error = || OptimizeError::new("CastChainElimination", "the chain is gone");
        let next = graph.output_edges(node).first().map(|e| e.dst).ok_or_else(error)?;
        let n = graph.node(node).ok_or_else(error)?;
        let (input, output) = (n.inputs[0], n.outputs[0]);
        let slot = graph
            .node(next)
            .and_then(|m| output.and_then(|v| input_index(m, v)))
            .ok_or_else(error)?;
        if let Some(m) = graph.node_mut(next) {
            m.inputs[slot] = input;
        }
        graph.remove_node(node);
        Ok(RuleEffect::RemovedCurrentNode)
    }
}

/// Removes a Cast that only Shape nodes read: they read its input, of the same shape.
#[derive(Clone, Copy, Debug, Default)]
pub struct PreShapeNodeElimination;

impl RewriteRule for PreShapeNodeElimination {
    fn name(&self) -> &str {
        "PreShapeNodeElimination"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Cast"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
        if !graph.can_remove_node(node) {
            return false;
        }
        let Some(Some(output)) = graph.node(node).and_then(|n| n.outputs.first().copied()) else {
            return false;
        };
        let consumers = graph.consumers(output);
        !consumers.is_empty()
            && consumers.iter().all(|&c| {
                graph.node(c).is_some_and(|n| {
                    is_supported_optype_version_and_domain(
                        n,
                        "Shape",
                        &[13, 15, 19, 21, 23, 24, 25],
                        STANDARD,
                    )
                })
            })
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let consumers: Vec<usize> = graph.output_edges(node).iter().map(|e| e.dst).collect();
        let input = graph.node(node).and_then(|n| n.inputs.first().copied()).flatten();
        for c in consumers {
            if let Some(shape) = graph.node_mut(c) {
                shape.inputs[0] = input;
            }
        }
        graph.remove_node(node);
        Ok(RuleEffect::RemovedCurrentNode)
    }
}

/// Removes x+0, 0+x, x-0, x*1, 1*x and x/1 with a constant of one element.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopElimination;

fn noop_condition(graph: &Editor, weights: &[Weight<'_>], node: usize) -> bool {
    let Some(n) = graph.node(node) else { return false };
    let input = |i: usize| n.inputs.get(i).copied().flatten();
    let constant = |i: usize| graph.constant_value(input(i));
    let (c0, c1) = (constant(0), constant(1));
    if c0.is_some() == c1.is_some() {
        return false;
    }
    let op = n.op_type.as_str();
    if (op == "Sub" || op == "Div") && c1.is_none() {
        return false;
    }
    let (tensor, other) = match (c0, c1) {
        (Some(t), _) => (t, input(1)),
        (_, Some(t)) => (t, input(0)),
        _ => return false,
    };
    let Some(weight) = weights.get(tensor as usize) else { return false };
    let other_rank = other
        .and_then(|v| graph.value(v))
        .and_then(|v| v.ty.as_ref())
        .and_then(|t| t.shape.as_ref())
        .map(crate::tensor::SymbolicShape::rank);
    if other_rank.is_none_or(|r| weight.dims.len() > r) {
        return false;
    }
    if weight.dims.iter().product::<usize>() != 1 {
        return false;
    }
    if !matches!(weight.dtype, DataType::F32 | DataType::F64 | DataType::I32 | DataType::I64) {
        return false;
    }
    // The original reads the value as a 32-bit float.
    let value = weight_f64s(weight).first().map_or(f32::NAN, |&v| v as f32);
    if value != 0.0 && (op == "Add" || op == "Sub") {
        return false;
    }
    if value != 1.0 && (op == "Mul" || op == "Div") {
        return false;
    }
    graph.can_remove_node(node)
}

removing_rule!(NoopElimination, "NoopElimination", &["Add", "Sub", "Mul", "Div"], noop_condition);
