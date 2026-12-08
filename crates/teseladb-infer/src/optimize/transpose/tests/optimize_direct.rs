//! The steps of one pass of the transpose optimizer called on small graphs (026 T374): the handler of a node of
//! another domain, a push that a per-axis dequantization stops, the folding of a constant's Transpose or Squeeze, and
//! the repair of the quantization units a pass leaves.

use std::collections::BTreeSet;

use crate::model::AttrValue;
use crate::optimize::graph_edit::Editor;
use crate::optimize::tests::{Builder, ty};
use crate::optimize::transpose::api::Api;
use crate::optimize::transpose::core::{CostCheckResult, Ctx};
use crate::optimize::transpose::optimize::{
    fix_qdq_node_units, get_handler, optimize, process_transpose, try_constant_fold_node,
};
use crate::tensor::DataType;

const OPSET: i64 = 18;

fn with_ctx(b: Builder, f: impl FnOnce(&mut Ctx<'_, '_, '_>)) {
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let api = Api::new(&mut editor, &mut weights, OPSET);
    let mut ctx = Ctx { api, opset: OPSET, cost_check: None };
    f(&mut ctx);
}

fn count(ctx: &Ctx<'_, '_, '_>, op: &str) -> usize {
    ctx.api.nodes().into_iter().filter(|&n| ctx.api.op_type(n) == op).count()
}

#[test]
fn a_node_of_another_domain_has_no_handler() {
    let mut b = Builder::named("domain");
    b.input("x", ty(DataType::F32, &[2]));
    let relu = b.node_in("other.domain", 1, "relu", "Relu", &["x"], &["y"]);
    b.output("y");
    with_ctx(b, |ctx| assert!(get_handler(&ctx.api, relu).is_none()));
}

#[test]
fn a_model_of_an_opset_the_optimizer_does_not_handle_is_left_alone() {
    let mut b = Builder::named("old");
    b.input("x", ty(DataType::F32, &[2, 3]));
    let t = b.node("t", "Transpose", &["x"], &["y"]);
    b.attribute(t, "perm", AttrValue::Ints(vec![1, 0]));
    b.output("y");
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let api = Api::new(&mut editor, &mut weights, 6);
    assert!(!optimize(api, 6));
}

fn push(_: &Api<'_, '_, '_>, _: usize, _: &[i64], _: &BTreeSet<u32>) -> CostCheckResult {
    CostCheckResult::PushTranspose
}

/// `Add(Transpose(x), DequantizeLinear(q))` with a DequantizeLinear per axis 2, which a perm of two does not index.
#[test]
fn a_push_through_a_per_axis_dequantization_of_an_axis_out_of_the_perm_stops() {
    let mut b = Builder::named("push");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.weight("q", DataType::U8, &[2, 3, 4], vec![1; 24]);
    b.f32_weight("scale", &[4], &[0.5; 4]);
    b.weight("zp", DataType::U8, &[4], vec![0; 4]);
    let t = b.node("t", "Transpose", &["x"], &["t_out"]);
    b.attribute(t, "perm", AttrValue::Ints(vec![1, 0]));
    let dq = b.node("dq", "DequantizeLinear", &["q", "scale", "zp"], &["d"]);
    b.attribute(dq, "axis", AttrValue::Int(2));
    let add = b.node("add", "Add", &["t_out", "d"], &["y"]);
    b.output("y");
    with_ctx(b, |ctx| {
        ctx.cost_check = Some(push);
        assert!(!process_transpose(ctx, t, add, &[1, 0], 0, &BTreeSet::new()));
        assert_eq!(ctx.api.input(add, 0), ctx.api.outputs(t)[0]);
    });
}

/// `c -> op -> o` for a weight `c`, with `o` read by a Neg when `read` and a graph output when `output`, and `c` read
/// by an Abs when `c_shared`.
fn fold_case(op: &str, read: bool, output: bool, c_shared: bool) -> (Builder, usize) {
    let mut b = Builder::named("fold");
    b.f32_weight("c", &[1, 2], &[1.0, 2.0]);
    let node = b.node_in("", OPSET, "node", op, &["c"], &["o"]);
    if read {
        b.node("neg", "Neg", &["o"], &["n"]);
        b.output("n");
    }
    if output {
        b.output("o");
    }
    if c_shared {
        b.node("abs", "Abs", &["c"], &["a"]);
        b.output("a");
    }
    (b, node)
}

#[test]
fn constant_folds_that_do_not_apply_or_keep_what_is_still_read() {
    // Nothing but the graph output reads the Transpose.
    let (mut b, node) = fold_case("Transpose", false, true, false);
    b.attribute(node, "perm", AttrValue::Ints(vec![1, 0]));
    with_ctx(b, |ctx| assert!(!try_constant_fold_node(ctx, node)));
    // A Transpose of no perm.
    let (b, node) = fold_case("Transpose", true, false, false);
    with_ctx(b, |ctx| assert!(!try_constant_fold_node(ctx, node)));
    // A Squeeze whose axes are a graph input.
    let (mut b, node) = fold_case("Squeeze", true, false, false);
    b.input("axes", ty(DataType::I64, &[1]));
    let axes = b.value("axes");
    b.graph.nodes[node].inputs.push(Some(axes));
    with_ctx(b, |ctx| assert!(!try_constant_fold_node(ctx, node)));
    // The Transpose's output is also a graph output and the weight has another reader: both stay.
    let (mut b, node) = fold_case("Transpose", true, true, true);
    b.attribute(node, "perm", AttrValue::Ints(vec![1, 0]));
    with_ctx(b, |ctx| {
        let c = ctx.api.input(node, 0);
        assert!(try_constant_fold_node(ctx, node));
        assert_eq!(count(ctx, "Transpose"), 1);
        assert!(ctx.api.get_constant(c).is_some());
    });
}

/// `q (u8) -> DequantizeLinear -> d -> Transpose -> t` and the readers of `t` `readers` makes.
fn dq_transpose(readers: impl Fn(&mut Builder)) -> Builder {
    let mut b = Builder::named("dq_transpose");
    b.weight("q", DataType::U8, &[2, 3], vec![1; 6]);
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zp", 0);
    b.node("dq", "DequantizeLinear", &["q", "scale", "zp"], &["d"]);
    let t = b.node("t", "Transpose", &["d"], &["t_out"]);
    b.attribute(t, "perm", AttrValue::Ints(vec![1, 0]));
    readers(&mut b);
    b
}

#[test]
fn a_dequantized_transpose_read_by_two_nodes_or_by_a_quantize_is_not_repaired() {
    let two = dq_transpose(|b| {
        b.node("relu", "Relu", &["t_out"], &["r"]);
        b.node("neg", "Neg", &["t_out"], &["n"]);
        b.output("r");
        b.output("n");
    });
    let quantized = dq_transpose(|b| {
        b.node("q2", "QuantizeLinear", &["t_out", "scale", "zp"], &["y"]);
        b.output("y");
    });
    for b in [two, quantized] {
        with_ctx(b, |ctx| {
            assert!(!fix_qdq_node_units(ctx));
            assert_eq!(count(ctx, "DequantizeLinear"), 1);
        });
    }
}

/// `x -> Relu -> r -> Transpose -> t -> QuantizeLinear -> y`, with the changes `edit` makes.
fn transpose_q(edit: impl Fn(&mut Builder, usize)) -> Builder {
    let mut b = Builder::named("transpose_q");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zp", 0);
    b.node("relu", "Relu", &["x"], &["r"]);
    let t = b.node("t", "Transpose", &["r"], &["t_out"]);
    b.attribute(t, "perm", AttrValue::Ints(vec![1, 0]));
    let q = b.node("q", "QuantizeLinear", &["t_out", "scale", "zp"], &["y"]);
    b.output("y");
    edit(&mut b, q);
    b
}

#[test]
fn a_transpose_before_a_quantize_gets_its_pair() {
    let plain = transpose_q(|_, _| {});
    let no_zero_point = transpose_q(|b, q| {
        b.graph.nodes[q].inputs.truncate(2);
    });
    for b in [plain, no_zero_point] {
        with_ctx(b, |ctx| {
            assert!(fix_qdq_node_units(ctx));
            assert_eq!((count(ctx, "QuantizeLinear"), count(ctx, "DequantizeLinear")), (2, 1));
        });
    }
    let blocked = transpose_q(|b, q| {
        let scale = b.f32_weight("block_scale", &[3, 1], &[0.5; 3]);
        b.graph.nodes[q].inputs[1] = Some(scale);
        b.attribute(q, "block_size", AttrValue::Int(2));
    });
    let input_read_twice = transpose_q(|b, _| {
        b.node("neg", "Neg", &["r"], &["n"]);
        b.output("n");
    });
    let output_too = transpose_q(|b, _| b.output("t_out"));
    for b in [blocked, input_read_twice, output_too] {
        with_ctx(b, |ctx| {
            assert!(!fix_qdq_node_units(ctx));
            assert_eq!(count(ctx, "QuantizeLinear"), 1);
        });
    }
}

/// `xu8 -> Identity -> p -> DequantizeLinear -> QuantizeLinear -> y (graph output)`, with `p` read by an Abs too when
/// `shared`.
#[test]
fn an_empty_pair_before_a_graph_output_goes_when_its_parent_has_one_reader() {
    for shared in [false, true] {
        let mut b = Builder::named("empty_pair");
        b.input("x", ty(DataType::U8, &[4]));
        b.f32_weight("scale", &[], &[0.5]);
        b.u8_weight("zp", 0);
        b.typed("p", ty(DataType::U8, &[4]));
        b.typed("y", ty(DataType::U8, &[4]));
        b.node("identity", "Identity", &["x"], &["p"]);
        b.node("dq", "DequantizeLinear", &["p", "scale", "zp"], &["d"]);
        b.node("q", "QuantizeLinear", &["d", "scale", "zp"], &["y"]);
        b.output("y");
        if shared {
            b.node("abs", "Abs", &["p"], &["a"]);
            b.output("a");
        }
        with_ctx(b, |ctx| {
            assert_eq!(fix_qdq_node_units(ctx), !shared);
            assert_eq!(count(ctx, "DequantizeLinear"), usize::from(shared));
        });
    }
}

/// Nodes that write nothing: a QuantizeLinear after a DequantizeLinear, a Transpose after one, and the
/// QuantizeLinear after a Transpose that gets its pair.
#[test]
fn units_of_nodes_that_write_nothing() {
    let mut b = Builder::named("q_no_output");
    b.input("x", ty(DataType::U8, &[4]));
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zp", 0);
    b.node("dq", "DequantizeLinear", &["x", "scale", "zp"], &["d"]);
    b.node("q", "QuantizeLinear", &["d", "scale", "zp"], &[""]);
    with_ctx(b, |ctx| {
        assert!(!fix_qdq_node_units(ctx));
        assert_eq!(count(ctx, "QuantizeLinear"), 1);
    });
    let b = dq_transpose(|b| b.graph.nodes[1].outputs = vec![None]);
    with_ctx(b, |ctx| {
        assert!(!fix_qdq_node_units(ctx));
        assert_eq!(count(ctx, "QuantizeLinear"), 0);
    });
    let b = transpose_q(|b, q| {
        b.graph.nodes[q].outputs = vec![None];
        b.graph.outputs.clear();
    });
    with_ctx(b, |ctx| {
        assert!(fix_qdq_node_units(ctx));
        assert_eq!((count(ctx, "QuantizeLinear"), count(ctx, "DequantizeLinear")), (2, 1));
    });
}

/// A DequantizeLinear and QuantizeLinear in a cycle: the repair of the Q removes the DQ the list reaches after it.
#[test]
fn a_pair_in_a_cycle_is_removed_once() {
    let mut b = Builder::named("cycle");
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zp", 0);
    b.typed("y", ty(DataType::U8, &[4]));
    b.node("q", "QuantizeLinear", &["d", "scale", "zp"], &["y"]);
    b.node("dq", "DequantizeLinear", &["y", "scale", "zp"], &["d"]);
    with_ctx(b, |ctx| {
        assert!(fix_qdq_node_units(ctx));
        assert_eq!(ctx.api.nodes().len(), 0);
    });
}

/// Two Transposes in a cycle: the push of the first removes the second, which the pass then skips.
#[test]
fn transposes_in_a_cycle_are_reached_once() {
    let mut b = Builder::named("cycle");
    b.typed("a", ty(DataType::F32, &[2, 3]));
    b.typed("c", ty(DataType::F32, &[3, 2]));
    let t1 = b.node("t1", "Transpose", &["c"], &["a"]);
    b.attribute(t1, "perm", AttrValue::Ints(vec![1, 0]));
    let t2 = b.node("t2", "Transpose", &["a"], &["c"]);
    b.attribute(t2, "perm", AttrValue::Ints(vec![1, 0]));
    with_ctx(b, |ctx| {
        assert!(crate::optimize::transpose::optimize::optimize_impl(ctx));
        assert!(count(ctx, "Transpose") < 2);
    });
}

#[test]
fn a_constant_fold_of_a_node_that_writes_nothing_does_not_apply() {
    let (mut b, node) = fold_case("Transpose", false, false, false);
    b.attribute(node, "perm", AttrValue::Ints(vec![1, 0]));
    b.graph.nodes[node].outputs = vec![None];
    with_ctx(b, |ctx| assert!(!try_constant_fold_node(ctx, node)));
}
