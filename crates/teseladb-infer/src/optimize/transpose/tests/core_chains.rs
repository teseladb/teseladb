//! The core helpers of the transpose optimizer on chains of a DequantizeLinear, a Squeeze or a Transpose before the
//! input they change (026 T374): weights of a graph around this one, readers that are not all known, quantizations
//! the optimizer does not handle, and the estimate of the cost behind such chains.

use std::collections::BTreeMap;

use crate::model::{AttrValue, ValueType};
use crate::optimize::graph_edit::Editor;
use crate::optimize::tests::{Builder, ty};
use crate::optimize::transpose::api::Api;
use crate::optimize::transpose::core::{
    Ctx, estimate_transpose_inputs_cost, transpose_input, unsqueeze_input,
};
use crate::tensor::DataType;

const OPSET: i64 = 18;

/// Runs `f` on the context of the graph `b` builds at `opset`, with the weights of the graphs around it `outer`.
fn with_ctx(
    b: Builder,
    opset: i64,
    outer: BTreeMap<String, u32>,
    f: impl FnOnce(&mut Ctx<'_, '_, '_>),
) {
    let mut weights = b.weights;
    let mut editor = Editor::with_outer_constants(b.graph, outer);
    let api = Api::new(&mut editor, &mut weights, opset);
    let mut ctx = Ctx { api, opset, cost_check: None };
    f(&mut ctx);
}

fn count(api: &Api<'_, '_, '_>, op: &str) -> usize {
    api.nodes().into_iter().filter(|&n| api.op_type(n) == op).count()
}

/// The op of the node that writes input 0 of `node`.
fn producer_op(api: &Api<'_, '_, '_>, node: usize) -> Option<String> {
    api.producer(api.input(node, 0)).map(|p| api.op_type(p).to_string())
}

fn i64_weight(b: &mut Builder, name: &str, values: &[i64]) -> u32 {
    let data = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    b.weight(name, DataType::I64, &[values.len()], data)
}

/// `DequantizeLinear(src, scale, zp) -> d -> Neg`, of a scalar scale and zero point; the Neg.
fn dq_then_neg(b: &mut Builder, src: &str) -> (usize, usize) {
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zp", 0);
    let dq = b.node_in("", OPSET, "dq", "DequantizeLinear", &[src, "scale", "zp"], &["d"]);
    let neg = b.node("neg", "Neg", &["d"], &["n"]);
    b.output("n");
    (dq, neg)
}

/// A DequantizeLinear of a weight of a graph around this one: the weight is not changed in place and stays connected.
#[test]
fn a_dequantized_weight_of_an_outer_graph_stays_connected() {
    for unsqueeze in [false, true] {
        let mut b = Builder::named("outer");
        let q = b.weight("q", DataType::U8, &[2, 3], vec![1; 6]);
        b.graph.initializers.retain(|i| i.value != q);
        let (dq, neg) = dq_then_neg(&mut b, "q");
        let outer = BTreeMap::from([("q".to_string(), 0)]);
        with_ctx(b, OPSET, outer, |ctx| {
            if unsqueeze {
                unsqueeze_input(ctx, neg, 0, &[0]);
            } else {
                transpose_input(&mut ctx.api, neg, 0, &[1, 0], &[1, 0]);
            }
            // After the new node a pair of QuantizeLinear and DequantizeLinear repeats the quantization.
            let added = if unsqueeze { "Unsqueeze" } else { "Transpose" };
            assert_eq!(count(&ctx.api, added), 1);
            assert_eq!(producer_op(&ctx.api, neg).as_deref(), Some("DequantizeLinear"));
            assert_eq!(ctx.api.input(dq, 0), Some(q), "{unsqueeze}");
        });
    }
}

/// A weight that is also a graph output is not changed in place: a node is added before the reader.
#[test]
fn a_weight_that_is_a_graph_output_is_not_changed_in_place() {
    for unsqueeze in [false, true] {
        let mut b = Builder::named("weight_output");
        b.input("x", ty(DataType::F32, &[2, 3]));
        let c = b.f32_weight("c", &[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        let add = b.node("add", "Add", &["x", "c"], &["y"]);
        b.output("y");
        b.output("c");
        with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
            if unsqueeze {
                unsqueeze_input(ctx, add, 1, &[0]);
            } else {
                transpose_input(&mut ctx.api, add, 1, &[1, 0], &[1, 0]);
            }
            let added = if unsqueeze { "Unsqueeze" } else { "Transpose" };
            let producer = ctx.api.producer(ctx.api.input(add, 1)).expect("a node before");
            assert_eq!(ctx.api.op_type(producer), added);
            assert_eq!(ctx.api.get_constant(Some(c)).expect("the weight").shape, [2, 3]);
        });
    }
}

/// `x (u8, [2, 3, 4]) -> DequantizeLinear -> Neg` of an axis out of range, or by blocks.
fn unhandled_dq(blocked: bool) -> (Builder, usize) {
    let mut b = Builder::named("unhandled");
    b.input("x", ty(DataType::U8, &[2, 3, 4]));
    b.f32_weight("scale", &[4], &[0.5; 4]);
    b.weight("zp", DataType::U8, &[4], vec![0; 4]);
    let dq = b.node_in("", OPSET, "dq", "DequantizeLinear", &["x", "scale", "zp"], &["d"]);
    b.attribute(dq, "axis", AttrValue::Int(if blocked { -1 } else { 5 }));
    if blocked {
        b.attribute(dq, "block_size", AttrValue::Int(2));
    }
    let neg = b.node("neg", "Neg", &["d"], &["n"]);
    b.output("n");
    (b, neg)
}

/// A DequantizeLinear of no quantization the optimizer handles is not looked past: a node is added after it.
#[test]
fn an_unhandled_dequantization_is_not_looked_past() {
    for blocked in [false, true] {
        for unsqueeze in [false, true] {
            let (b, neg) = unhandled_dq(blocked);
            with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
                if unsqueeze {
                    unsqueeze_input(ctx, neg, 0, &[0]);
                } else {
                    transpose_input(&mut ctx.api, neg, 0, &[1, 0, 2], &[1, 0, 2]);
                }
                let added = if unsqueeze { "Unsqueeze" } else { "Transpose" };
                assert_eq!(producer_op(&ctx.api, neg).as_deref(), Some(added), "{blocked}");
                assert_eq!(count(&ctx.api, "DequantizeLinear"), 1);
            });
        }
    }
}

/// `x ([1, 2]) -> Squeeze(axes [0]) -> s -> Neg`, `s` read by a Relu as well with `read_twice`; the Squeeze of the
/// attribute at opsets before 13.
fn squeeze_then_neg(opset: i64, read_twice: bool) -> (Builder, usize, usize) {
    let mut b = Builder::named("squeeze");
    b.input("x", ty(DataType::F32, &[1, 2]));
    let squeeze = if opset < 13 {
        let squeeze = b.node_in("", opset, "squeeze", "Squeeze", &["x"], &["s"]);
        b.attribute(squeeze, "axes", AttrValue::Ints(vec![0]));
        squeeze
    } else {
        i64_weight(&mut b, "axes", &[0]);
        b.node("squeeze", "Squeeze", &["x", "axes"], &["s"])
    };
    let neg = b.node("neg", "Neg", &["s"], &["n"]);
    b.output("n");
    if read_twice {
        b.node("relu", "Relu", &["s"], &["r"]);
        b.output("r");
    }
    (b, squeeze, neg)
}

#[test]
fn a_squeeze_of_other_axes_is_kept_and_an_unsqueeze_added() {
    let (b, _, neg) = squeeze_then_neg(OPSET, false);
    with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
        unsqueeze_input(ctx, neg, 0, &[1]);
        assert_eq!(producer_op(&ctx.api, neg).as_deref(), Some("Unsqueeze"));
        assert_eq!(count(&ctx.api, "Squeeze"), 1);
    });
}

#[test]
fn a_squeeze_of_the_same_axes_goes_when_nothing_else_reads_it() {
    for (opset, read_twice, left) in [(OPSET, true, 1), (12, false, 0), (OPSET, false, 0)] {
        let (b, _, neg) = squeeze_then_neg(opset, read_twice);
        with_ctx(b, opset, BTreeMap::new(), |ctx| {
            let x = ctx.api.nodes().first().and_then(|&s| ctx.api.input(s, 0));
            unsqueeze_input(ctx, neg, 0, &[0]);
            assert_eq!(ctx.api.input(neg, 0), x, "{opset} {read_twice}");
            assert_eq!(count(&ctx.api, "Squeeze"), left, "{opset} {read_twice}");
        });
    }
}

/// A Squeeze whose output is also a graph output stays.
#[test]
fn a_squeeze_that_writes_a_graph_output_stays() {
    let (mut b, _, neg) = squeeze_then_neg(OPSET, false);
    b.output("s");
    with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
        unsqueeze_input(ctx, neg, 0, &[0]);
        assert_eq!(count(&ctx.api, "Squeeze"), 1);
    });
}

/// The axes of a removed Squeeze stay while another Squeeze reads them.
#[test]
fn shared_axes_stay_with_their_other_reader() {
    let (mut b, _, neg) = squeeze_then_neg(OPSET, false);
    b.input("x2", ty(DataType::F32, &[1, 3]));
    b.node("squeeze2", "Squeeze", &["x2", "axes"], &["s2"]);
    b.output("s2");
    with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
        let axes = ctx.api.nodes().first().and_then(|&s| ctx.api.input(s, 1));
        unsqueeze_input(ctx, neg, 0, &[0]);
        assert_eq!(count(&ctx.api, "Squeeze"), 1);
        assert!(ctx.api.get_constant(axes).is_some(), "the axes stay");
    });
}

/// A Squeeze of no input before a DequantizeLinear cancels: the reader reads the DequantizeLinear, which reads
/// nothing as the Squeeze did. (A Transpose of no input has no valid `perm` and is not looked at.)
#[test]
fn a_squeeze_of_no_input_behind_a_dequantization_cancels() {
    let mut b = Builder::named("no_input");
    i64_weight(&mut b, "axes", &[0]);
    b.node("before", "Squeeze", &["", "axes"], &["p"]);
    let (dq, neg) = dq_then_neg(&mut b, "p");
    with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
        let d = ctx.api.input(neg, 0);
        unsqueeze_input(ctx, neg, 0, &[0]);
        assert_eq!(ctx.api.input(neg, 0), d);
        assert_eq!(count(&ctx.api, "Squeeze"), 0);
        assert_eq!(ctx.api.input(dq, 0), None);
    });
}

/// A Transpose before a DequantizeLinear that does not cancel: a new Transpose follows the DequantizeLinear.
#[test]
fn a_transpose_behind_a_dequantization_that_does_not_cancel_is_kept() {
    let mut b = Builder::named("no_cancel");
    b.input("x", ty(DataType::U8, &[2, 3, 4]));
    let t = b.node("t", "Transpose", &["x"], &["p"]);
    b.attribute(t, "perm", AttrValue::Ints(vec![1, 2, 0]));
    let (_, neg) = dq_then_neg(&mut b, "p");
    with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
        let d = ctx.api.input(neg, 0);
        transpose_input(&mut ctx.api, neg, 0, &[1, 2, 0], &[2, 0, 1]);
        assert_eq!(count(&ctx.api, "Transpose"), 2);
        assert_ne!(ctx.api.input(neg, 0), d);
    });
}

/// A weight of rank 1 and another size than the perm is transposed as a tensor, which leaves it as it is.
#[test]
fn a_1d_weight_of_another_size_than_the_perm_is_kept() {
    let mut b = Builder::named("1d");
    b.input("x", ty(DataType::F32, &[5]));
    let c = b.f32_weight("c", &[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    let add = b.node("add", "Add", &["x", "c"], &["y"]);
    b.output("y");
    with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
        transpose_input(&mut ctx.api, add, 1, &[0], &[0]);
        assert_eq!(ctx.api.input(add, 1), Some(c));
        assert_eq!(ctx.api.get_constant(Some(c)).expect("the weight").shape, [5]);
    });
}

/// An input of no type gets an Unsqueeze of no type.
#[test]
fn an_untyped_input_is_unsqueezed_without_a_shape() {
    let mut b = Builder::named("untyped");
    b.input("x", ValueType { dtype: DataType::F32, shape: None });
    b.graph.values[0].ty = None;
    let neg = b.node("neg", "Neg", &["x"], &["n"]);
    b.output("n");
    with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
        unsqueeze_input(ctx, neg, 0, &[0]);
        let u = ctx.api.input(neg, 0).expect("an input");
        assert_eq!(producer_op(&ctx.api, neg).as_deref(), Some("Unsqueeze"));
        assert_eq!(ctx.api.shape(u), None);
    });
}

/// The estimate behind a DequantizeLinear of a node that is no Squeeze, of a Squeeze of no Transpose before it, and
/// of a Transpose whose first output is missing.
#[test]
fn estimates_behind_chains_that_hold_no_transpose_to_cancel() {
    for squeeze in [false, true] {
        let mut b = Builder::named("estimate");
        b.input("x", ty(DataType::U8, &[1, 2]));
        b.node("relu", "Relu", &["x"], &["r"]);
        let src = if squeeze {
            i64_weight(&mut b, "axes", &[0]);
            b.node("squeeze", "Squeeze", &["r", "axes"], &["s"]);
            "s"
        } else {
            "r"
        };
        let (_, neg) = dq_then_neg(&mut b, src);
        with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
            // `d` has no shape: the rank of an unknown shape.
            assert_eq!(estimate_transpose_inputs_cost(&ctx.api, neg, &[1, 0], &[0]), 5);
        });
    }
    let mut b = Builder::named("no_first_output");
    b.input("x", ty(DataType::F32, &[2, 3]));
    let t = b.node("t", "Transpose", &["x"], &["", "t"]);
    b.attribute(t, "perm", AttrValue::Ints(vec![1, 0]));
    let neg = b.node("neg", "Neg", &["t"], &["n"]);
    b.output("n");
    with_ctx(b, OPSET, BTreeMap::new(), |ctx| {
        assert_eq!(estimate_transpose_inputs_cost(&ctx.api, neg, &[1, 0], &[0]), 0);
    });
}
