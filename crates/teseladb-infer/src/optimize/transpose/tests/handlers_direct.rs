//! The handlers of Concat, Softmax, Pad, the reductions, Squeeze, the quantization nodes, Slice and Tile called on
//! small graphs (026 T374): the axes, pads and repeats they refuse, the pads of a weight of another length than the
//! permutation, and the weights another node still reads.

use crate::model::AttrValue;
use crate::model::ValueType;
use crate::optimize::graph_edit::Editor;
use crate::optimize::tests::{Builder, ty};
use crate::optimize::transpose::api::Api;
use crate::optimize::transpose::core::{Ctx, HandlerArgs, HandlerFn};
use crate::optimize::transpose::handlers::{
    PAD_HANDLER, handle_concat, handle_reduce_ops, handle_simple_node_with_axis,
    handle_soft_hard_max,
};
use crate::optimize::transpose::handlers_more::{
    QUANTIZE_DEQUANTIZE_LINEAR_HANDLER, SLICE_HANDLER, SQUEEZE_HANDLER, TILE_HANDLER,
};
use crate::tensor::{DataType, Dim, SymbolicShape};

/// Runs `handler` on node `node` of `b` for a Transpose of perm `[1, 0]` before its first input, at `opset`; then
/// `f` on the graph. The handler's answer is returned.
fn run(
    b: Builder,
    opset: i64,
    node: usize,
    handler: HandlerFn,
    f: impl FnOnce(&Api<'_, '_, '_>),
) -> bool {
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let api = Api::new(&mut editor, &mut weights, opset);
    let mut ctx = Ctx { api, opset, cost_check: None };
    let mut args = HandlerArgs {
        transpose: usize::MAX,
        node,
        perm: vec![1, 0],
        perm_inv: vec![1, 0],
        transposible_inputs: vec![0],
        outputs_leading_to_transpose: std::collections::BTreeSet::new(),
    };
    let done = handler(&mut ctx, &mut args);
    f(&ctx.api);
    done
}

fn count(api: &Api<'_, '_, '_>, op: &str) -> usize {
    api.nodes().into_iter().filter(|&n| api.op_type(n) == op).count()
}

/// `op(x)` of a 2-D `x`, with the extra inputs `extra` and the integer attribute `axis` when given.
fn unary(op: &str, extra: &[&str], axis: Option<i64>) -> (Builder, usize) {
    let mut b = Builder::named(op);
    b.input("x", ty(DataType::F32, &[2, 3]));
    let mut inputs = vec!["x"];
    inputs.extend_from_slice(extra);
    let node = b.node(op, op, &inputs, &["y"]);
    b.output("y");
    if let Some(axis) = axis {
        b.attribute(node, "axis", AttrValue::Int(axis));
    }
    (b, node)
}

fn no_change(api: &Api<'_, '_, '_>) {
    assert_eq!(count(api, "Transpose"), 0);
}

#[test]
fn axes_the_permutation_does_not_index_are_refused() {
    let (b, node) = unary("Concat", &[], None);
    assert!(!run(b, 18, node, handle_concat, no_change), "a Concat without axis");
    let (b, node) = unary("Concat", &[], Some(2));
    assert!(!run(b, 18, node, handle_concat, no_change), "an axis past the rank");
    let (b, node) = unary("Concat", &[], Some(-3));
    let with_axis: HandlerFn = |ctx, args| handle_simple_node_with_axis(ctx, args, None);
    assert!(!run(b, 18, node, with_axis, no_change), "an axis before the first");
    let (b, node) = unary("Softmax", &[], Some(2));
    assert!(!run(b, 11, node, handle_soft_hard_max, no_change), "a Softmax of opset 11");
}

#[test]
fn pads_of_another_length_go_through_a_gather() {
    for (length, gathers) in [(0, 0), (3, 1)] {
        let (mut b, node) = unary("Pad", &["pads"], None);
        b.weight("pads", DataType::I64, &[length], vec![0; length * 8]);
        let done = run(b, 18, node, PAD_HANDLER.handler, |api| {
            assert_eq!(count(api, "Gather"), gathers, "pads of {length}");
        });
        assert!(done);
    }
}

#[test]
fn pad_without_pads_of_its_rank_is_refused() {
    let (b, node) = unary("Pad", &[], None);
    assert!(!run(b, 10, node, PAD_HANDLER.handler, no_change), "no pads");
    let (mut b, node) = unary("Pad", &[], None);
    b.attribute(node, "pads", AttrValue::Ints(vec![0, 0]));
    assert!(!run(b, 10, node, PAD_HANDLER.handler, no_change), "pads of rank 1");
}

#[test]
fn reductions_of_axes_they_cannot_follow_are_refused() {
    let (mut b, node) = unary("ReduceSum", &[], None);
    b.attribute(node, "axes", AttrValue::Ints(vec![2]));
    assert!(!run(b, 11, node, handle_reduce_ops, no_change), "an attribute axis past the rank");
    let (mut b, node) = unary("ReduceSum", &["axes"], None);
    b.weight("axes", DataType::I32, &[1], 0i32.to_le_bytes().to_vec());
    assert!(!run(b, 13, node, handle_reduce_ops, no_change), "axes of 32-bit integers");
    let (mut b, node) = unary("ReduceSum", &["axes"], None);
    b.input("axes", ty(DataType::I64, &[1]));
    assert!(!run(b, 13, node, handle_reduce_ops, no_change), "axes that are not a weight");
    let (mut b, node) = unary("ReduceSum", &["axes"], None);
    i64_weight(&mut b, "axes", &[2]);
    assert!(!run(b, 13, node, handle_reduce_ops, no_change), "an axis weight past the rank");
}

fn i64_weight(b: &mut Builder, name: &str, values: &[i64]) -> u32 {
    let data = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    b.weight(name, DataType::I64, &[values.len()], data)
}

/// `op(x, inputs...)` at opset 13, its inputs weights of 64-bit integers, the last one read by a Neg too when shared:
/// that weight stays only when shared.
fn last_weight_read_by_another(op: &str, handler: HandlerFn, inputs: &[(&str, &[i64])]) {
    for shared in [false, true] {
        let names: Vec<&str> = inputs.iter().map(|(n, _)| *n).collect();
        let (mut b, node) = unary(op, &names, None);
        let mut last = 0;
        for (name, values) in inputs {
            last = i64_weight(&mut b, name, values);
        }
        if shared {
            let name = names[names.len() - 1];
            b.node("neg", "Neg", &[name], &["z"]);
            b.output("z");
        }
        let done = run(b, 13, node, handler, |api| {
            assert_eq!(api.get_constant(Some(last)).is_some(), shared, "{op} shared {shared}");
        });
        assert!(done, "{op}");
    }
}

#[test]
fn weights_another_node_reads_stay() {
    last_weight_read_by_another("ReduceSum", handle_reduce_ops, &[("axes", &[1])]);
    last_weight_read_by_another("Squeeze", SQUEEZE_HANDLER.handler, &[("axes", &[1])]);
    last_weight_read_by_another("Tile", TILE_HANDLER.handler, &[("repeats", &[1, 2])]);
    let slice = [("starts", &[0][..]), ("ends", &[1]), ("axes", &[0])];
    last_weight_read_by_another("Slice", SLICE_HANDLER.handler, &slice);
}

#[test]
fn quantization_axes_past_the_rank_are_refused() {
    for opset in [13, 18] {
        let (mut b, node) = unary("QuantizeLinear", &["scale"], Some(5));
        b.f32_weight("scale", &[3], &[1.0; 3]);
        let handler = QUANTIZE_DEQUANTIZE_LINEAR_HANDLER.handler;
        assert!(!run(b, opset, node, handler, no_change));
    }
}

#[test]
fn slices_of_axes_or_starts_they_cannot_follow_are_refused() {
    let (mut b, node) = unary("Slice", &[], None);
    b.attribute(node, "axes", AttrValue::Ints(vec![2]));
    assert!(!run(b, 9, node, SLICE_HANDLER.handler, no_change), "an attribute axis past the rank");
    let unknown = ValueType {
        dtype: DataType::I64,
        shape: Some(SymbolicShape::new(vec![Dim::Unknown]).expect("a shape")),
    };
    for (starts, why) in [(ty(DataType::F32, &[1]), "floats"), (unknown, "of unknown length")] {
        let (mut b, node) = unary("Slice", &["starts", "ends"], None);
        b.input("starts", starts);
        i64_weight(&mut b, "ends", &[1]);
        assert!(!run(b, 13, node, SLICE_HANDLER.handler, no_change), "starts {why}");
    }
    let (mut b, node) = unary("Slice", &["starts", "ends", "axes"], None);
    i64_weight(&mut b, "starts", &[0]);
    i64_weight(&mut b, "ends", &[1]);
    i64_weight(&mut b, "axes", &[2]);
    assert!(!run(b, 13, node, SLICE_HANDLER.handler, no_change), "an axis input past the rank");
    let (mut b, node) = unary("Slice", &["starts", "ends", "axes"], None);
    i64_weight(&mut b, "starts", &[0]);
    i64_weight(&mut b, "ends", &[1]);
    b.weight("axes", DataType::I32, &[1], 0i32.to_le_bytes().to_vec());
    assert!(run(b, 13, node, SLICE_HANDLER.handler, |_| {}), "axes of 32-bit integers");
}

#[test]
fn tile_repeats_of_32_bit_integers_are_refused() {
    let (mut b, node) = unary("Tile", &["repeats"], None);
    b.weight("repeats", DataType::I32, &[2], vec![1, 0, 0, 0, 1, 0, 0, 0]);
    assert!(!run(b, 13, node, TILE_HANDLER.handler, no_change));
}
