//! The handlers of a transpose read by a transpose or a Reshape, of the quantized pooling and of the quantization
//! nodes of the original's domain, called on small graphs (026 T374): second nodes that write nothing, shapes that are
//! not known or stale, splits that keep the order of the axes, and the quantization units an Unsqueeze of invalid
//! axes breaks.

use crate::model::AttrValue;
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::apply_transformers;
use crate::optimize::tests::{Builder, ty};
use crate::optimize::transpose::TransposeOptimizer;
use crate::optimize::transpose::api::Api;
use crate::optimize::transpose::core::{Ctx, HandlerArgs, HandlerInfo};
use crate::optimize::transpose::ort::extended_handler;
use crate::optimize::transpose::quant::make_qdq_node_unit;
use crate::optimize::transpose::reshape::{RESHAPE_HANDLER, TRANSPOSE_HANDLER};
use crate::optimize::transpose::util::invert_perm;
use crate::tensor::DataType;

const OPSET: i64 = 18;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// Runs `handler` on node `node` of `b` for the Transpose `transpose` of `perm`; then `f` on the graph. The
/// handler's answer is returned.
fn run(
    b: Builder,
    transpose: usize,
    perm: &[i64],
    node: usize,
    handler: &HandlerInfo,
    f: impl FnOnce(&Api<'_, '_, '_>),
) -> bool {
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let api = Api::new(&mut editor, &mut weights, OPSET);
    let mut ctx = Ctx { api, opset: OPSET, cost_check: None };
    let mut args = HandlerArgs {
        transpose,
        node,
        perm: perm.to_vec(),
        perm_inv: invert_perm(perm),
        transposible_inputs: vec![0],
        outputs_leading_to_transpose: std::collections::BTreeSet::new(),
    };
    let done = (handler.handler)(&mut ctx, &mut args);
    f(&ctx.api);
    done
}

fn count(api: &Api<'_, '_, '_>, op: &str) -> usize {
    api.nodes().into_iter().filter(|&n| api.op_type(n) == op).count()
}

/// `x (x_dims) -> Transpose(perm) -> t -> Reshape(t, shape) -> y`, `t` and `y` of the shapes given when given.
fn transpose_reshape(
    x_dims: &[usize],
    perm: &[i64],
    t_dims: Option<&[usize]>,
    shape: &[i64],
    y_dims: Option<&[usize]>,
) -> Builder {
    let mut b = Builder::named("reshape");
    b.input("x", ty(DataType::F32, x_dims));
    if let Some(d) = t_dims {
        b.typed("t", ty(DataType::F32, d));
    }
    if let Some(d) = y_dims {
        b.typed("y", ty(DataType::F32, d));
    }
    let data = shape.iter().flat_map(|v| v.to_le_bytes()).collect();
    b.weight("shape", DataType::I64, &[shape.len()], data);
    let t = b.node("t", "Transpose", &["x"], &["t"]);
    b.attribute(t, "perm", AttrValue::Ints(perm.to_vec()));
    b.node("reshape", "Reshape", &["t", "shape"], &["y"]);
    b.output("y");
    b
}

#[test]
fn a_canceling_transpose_that_writes_nothing_goes_with_the_first() {
    let mut b = Builder::named("cancel");
    b.input("x", ty(DataType::F32, &[2, 3]));
    let t1 = b.node("t1", "Transpose", &["x"], &["t"]);
    b.attribute(t1, "perm", AttrValue::Ints(vec![1, 0]));
    let t2 = b.node("t2", "Transpose", &["t"], &[""]);
    b.attribute(t2, "perm", AttrValue::Ints(vec![1, 0]));
    assert!(run(b, t1, &[1, 0], t2, &TRANSPOSE_HANDLER, |api| {
        assert_eq!(count(api, "Transpose"), 0);
    }));
}

#[test]
fn reshapes_of_shapes_not_known_or_stale_are_refused() {
    // The Transpose writes no shape and its input is of another rank than the perm.
    let b = transpose_reshape(&[2, 3, 4], &[1, 0], None, &[6, 4], None);
    assert!(!run(b, 0, &[1, 0], 1, &RESHAPE_HANDLER, |_| {}));
    // A dimension of 1 asked that the transposed shape lacks: no transpose in disguise, and no split.
    let b = transpose_reshape(&[3, 2], &[1, 0], Some(&[2, 3]), &[1, 6], Some(&[1, 6]));
    assert!(!run(b, 0, &[1, 0], 1, &RESHAPE_HANDLER, |_| {}));
    // A split whose output shape is not known.
    let b = transpose_reshape(&[2, 6], &[1, 0], Some(&[6, 2]), &[3, 2, 2], None);
    assert!(!run(b, 0, &[1, 0], 1, &RESHAPE_HANDLER, |api| {
        assert_eq!(count(api, "Transpose"), 1);
    }));
}

/// A split after a Transpose that keeps the order of the axes needs no Transpose after the Reshape.
#[test]
fn a_split_in_the_order_of_the_axes_needs_no_transpose_after() {
    let b = transpose_reshape(&[2, 6], &[0, 1], Some(&[2, 6]), &[2, 2, 3], Some(&[2, 2, 3]));
    assert!(run(b, 0, &[0, 1], 1, &RESHAPE_HANDLER, |api| {
        assert_eq!(count(api, "Transpose"), 0);
        let reshape = api.nodes()[0];
        assert_eq!(api.op_type(reshape), "Reshape");
        assert_eq!(api.input(reshape, 0), Some(0));
    }));
}

/// `x ([2, 3]) -> op of the original's domain -> y`, with the attributes `edit` sets.
fn contrib_node(op: &str, extra: &[&str], edit: impl Fn(&mut Builder, usize)) -> (Builder, usize) {
    let mut b = Builder::named(op);
    b.input("x", ty(DataType::F32, &[2, 3]));
    let mut inputs = vec!["x"];
    inputs.extend_from_slice(extra);
    let node = b.node_in(CONTRIB, 1, op, op, &inputs, &["y"]);
    b.output("y");
    edit(&mut b, node);
    (b, node)
}

#[test]
fn quantized_nodes_of_the_original_domain_that_are_refused() {
    let pool = extended_handler(CONTRIB, "QLinearAveragePool").expect("a handler");
    let (b, node) = contrib_node("QLinearAveragePool", &[], |_, _| {});
    assert!(!run(b, usize::MAX, &[0], node, &pool, |_| {}), "a perm of rank 1");
    let quantize = extended_handler(CONTRIB, "QuantizeLinear").expect("a handler");
    let (b, node) = contrib_node("QuantizeLinear", &["scale"], |b, n| {
        b.f32_weight("scale", &[3], &[0.5; 3]);
        b.attribute(n, "axis", AttrValue::Int(5));
    });
    assert!(!run(b, usize::MAX, &[1, 0], node, &quantize, |api| {
        assert_eq!(count(api, "Transpose"), 0);
    }));
}

/// A per-axis DequantizeLinear read by an Unsqueeze of repeated axes gets no pair after it.
#[test]
fn a_unit_after_an_unsqueeze_of_invalid_axes_is_not_made() {
    let mut b = Builder::named("unsqueeze");
    b.input("x", ty(DataType::U8, &[2, 3]));
    b.f32_weight("scale", &[3], &[0.5; 3]);
    b.weight("zp", DataType::U8, &[3], vec![0; 3]);
    b.weight("axes", DataType::I64, &[2], [0i64, 0].iter().flat_map(|v| v.to_le_bytes()).collect());
    b.typed("d", ty(DataType::F32, &[2, 3]));
    let dq = b.node_in("", OPSET, "dq", "DequantizeLinear", &["x", "scale", "zp"], &["d"]);
    b.attribute(dq, "axis", AttrValue::Int(1));
    b.node("unsqueeze", "Unsqueeze", &["d", "axes"], &["u"]);
    b.output("u");
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let mut api = Api::new(&mut editor, &mut weights, OPSET);
    assert!(!make_qdq_node_unit(&mut api, dq));
}

/// A graph of no node of the standard domain has no opset the optimizer can tell: only its subgraphs are visited.
#[test]
fn a_graph_without_standard_nodes_is_left_alone() {
    let mut b = Builder::named("other");
    b.input("x", ty(DataType::F32, &[2]));
    b.node_in("other.domain", 1, "relu", "Relu", &["x"], &["y"]);
    b.output("y");
    let mut graph = b.graph;
    let mut weights = b.weights;
    let optimizer = TransposeOptimizer::basic();
    let changed = apply_transformers(&[&optimizer], &mut graph, &mut weights, 5);
    assert!(!changed.expect("the optimizer applies"));
}
