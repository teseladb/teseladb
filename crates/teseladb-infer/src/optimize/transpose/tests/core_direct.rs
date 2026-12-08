//! The core helpers of the transpose optimizer called on small graphs (026 T374): what a handler asks of them on
//! inputs the handlers' graphs do not give, the quantization of a node, the nodes it adds and the match of a
//! DequantizeLinear and QuantizeLinear pair.

use crate::model::AttrValue;
use crate::model::ValueType;
use crate::optimize::graph_edit::Editor;
use crate::optimize::tests::{Builder, ty};
use crate::optimize::transpose::api::Api;
use crate::optimize::transpose::core::{
    Ctx, normalize_input_ranks, permute_1d_constant, transpose_input, transpose_outputs,
    unsqueeze_input,
};
use crate::optimize::transpose::quant::{
    QuantizationMode, QuantizeAttrs, check_qdq_node_pair_match,
    dq_with_const_input_and_single_consumer, make_dequantize_op, make_qdq_node_unit,
    make_quantize_op, make_squeeze_or_unsqueeze, quantization_info,
};
use crate::tensor::DataType;

const OPSET: i64 = 18;

/// Runs `f` on the graph `b` builds.
fn with_api(b: Builder, f: impl FnOnce(&mut Api<'_, '_, '_>)) {
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let mut api = Api::new(&mut editor, &mut weights, OPSET);
    f(&mut api);
}

fn count(api: &Api<'_, '_, '_>, op: &str) -> usize {
    api.nodes().into_iter().filter(|&n| api.op_type(n) == op).count()
}

fn f32s(data: &[u8]) -> Vec<f32> {
    data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// `Add(x, c)` with `c` a weight of three elements; with `shared`, a Neg reads `c` too.
fn add_of_1d_weight(shared: bool) -> (Builder, usize, u32) {
    let mut b = Builder::named("add_1d");
    b.input("x", ty(DataType::F32, &[3, 3, 3]));
    let c = b.f32_weight("c", &[3], &[1.0, 2.0, 3.0]);
    let add = b.node("add", "Add", &["x", "c"], &["y"]);
    b.output("y");
    if shared {
        b.node("neg", "Neg", &["c"], &["z"]);
        b.output("z");
    }
    (b, add, c)
}

#[test]
fn a_1d_weight_of_as_many_elements_as_the_perm_is_permuted() {
    for shared in [false, true] {
        let (b, add, c) = add_of_1d_weight(shared);
        with_api(b, |api| {
            transpose_input(api, add, 1, &[2, 0, 1], &[1, 2, 0]);
            let new = api.input(add, 1).expect("an input");
            assert_ne!(new, c);
            let data = api.get_constant(Some(new)).expect("a weight").data;
            assert_eq!(f32s(&data), [3.0, 1.0, 2.0]);
            assert_eq!(api.get_constant(Some(c)).is_some(), shared, "the old weight");
        });
    }
    // An empty perm changes nothing.
    let (b, add, c) = add_of_1d_weight(false);
    with_api(b, |api| {
        let constant = api.get_constant(Some(c)).expect("a weight");
        permute_1d_constant(api, add, &constant, 1, c, &[]);
        assert_eq!(api.input(add, 1), Some(c));
    });
}

#[test]
fn reshape_shapes_that_do_not_resolve() {
    use crate::optimize::transpose::reshape::finalize_reshape_shape as finalize;
    assert_eq!(finalize(&[2, 6], &[0, -1], false), Some(vec![2, 6]));
    assert_eq!(finalize(&[2, -1], &[2, 6], false), None, "an unknown input size");
    assert_eq!(finalize(&[2, 6, 1], &[2, 6], false), None, "another rank (a stale shape)");
    assert_eq!(finalize(&[2, 6], &[-1, -1], false), None, "two sizes to infer");
    assert_eq!(finalize(&[2, 6], &[0, -1], true), None, "a zero kept with a size to infer");
    assert_eq!(finalize(&[2, 6], &[5, -1], false), None, "a size that does not divide");
    assert_eq!(finalize(&[2, 6], &[3, 3], false), None, "another number of elements");
}

#[test]
fn splits_of_an_empty_dimension_or_past_the_requested_shape() {
    use crate::optimize::transpose::reshape::split_groups;
    assert_eq!(split_groups(&[6, 2], &[2, 3, 2]), Some(vec![(0, 2), (2, 3)]));
    assert_eq!(split_groups(&[0, 2], &[3, 2]), None, "an empty dimension of sizes above zero");
    assert_eq!(split_groups(&[0], &[0]), Some(vec![(0, 1)]));
    assert_eq!(split_groups(&[6], &[4]), None, "the requested shape ends first");
    assert_eq!(split_groups(&[6], &[4, 2]), None, "a group past the size");
    assert_eq!(split_groups(&[2], &[2, 3]), None, "sizes left over");
}

#[test]
fn transposes_after_the_outputs_a_node_has() {
    let mut b = Builder::named("split");
    b.input("x", ty(DataType::F32, &[2, 4]));
    let split = b.node("split", "Split", &["x"], &["a", ""]);
    b.output("a");
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let api = Api::new(&mut editor, &mut weights, OPSET);
    let mut ctx = Ctx { api, opset: OPSET, cost_check: None };
    transpose_outputs(&mut ctx, split, &[1, 0]);
    assert_eq!(count(&ctx.api, "Transpose"), 1);
    assert_eq!(ctx.api.outputs(split)[1], None);
}

#[test]
fn inputs_a_node_does_not_have_are_left_alone() {
    let mut b = Builder::named("missing");
    b.input("x", ty(DataType::F32, &[2, 3]));
    let clip = b.node("clip", "Clip", &["x", ""], &["y"]);
    b.output("y");
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let api = Api::new(&mut editor, &mut weights, OPSET);
    let mut ctx = Ctx { api, opset: OPSET, cost_check: None };
    for i in [1, 5] {
        transpose_input(&mut ctx.api, clip, i, &[1, 0], &[1, 0]);
        unsqueeze_input(&mut ctx, clip, i, &[0]);
    }
    assert_eq!(count(&ctx.api, "Transpose") + count(&ctx.api, "Unsqueeze"), 0);
    assert_eq!(ctx.api.inputs(clip), vec![ctx.api.input(clip, 0), None]);
}

#[test]
fn ranks_are_not_normalized_when_one_is_unknown() {
    let mut b = Builder::named("unknown_rank");
    b.input("x", ValueType { dtype: DataType::F32, shape: None });
    b.input("y", ty(DataType::F32, &[2]));
    let add = b.node("add", "Add", &["x", "y"], &["z"]);
    b.output("z");
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let api = Api::new(&mut editor, &mut weights, OPSET);
    let mut ctx = Ctx { api, opset: OPSET, cost_check: None };
    assert!(!normalize_input_ranks(&mut ctx, add, 2, &[0, 1]));
    assert!(!normalize_input_ranks(&mut ctx, add, 2, &[1, 0]));
}

/// `x -> Relu`, `x -> Neg` and, with `transposed`, `x -> Transpose([1, 0])`.
#[test]
fn a_transpose_of_the_same_perm_among_other_readers_is_reused() {
    for transposed in [true, false] {
        let mut b = Builder::named("reuse");
        b.input("x", ty(DataType::F32, &[2, 3]));
        b.node("relu", "Relu", &["x"], &["r"]);
        b.output("r");
        if transposed {
            let t = b.node("t", "Transpose", &["x"], &["t_out"]);
            b.attribute(t, "perm", AttrValue::Ints(vec![1, 0]));
            b.output("t_out");
        }
        let neg = b.node("neg", "Neg", &["x"], &["n"]);
        b.output("n");
        with_api(b, |api| {
            transpose_input(api, neg, 0, &[1, 0], &[1, 0]);
            assert_eq!(count(api, "Transpose"), 1, "{transposed}");
            let producer = api.producer(api.input(neg, 0)).expect("a Transpose");
            assert_eq!(api.op_type(producer), "Transpose");
        });
    }
}

/// `x -> Transpose(perm) -> t -> Neg`, with `t` a graph output or read by a Relu as well.
fn transpose_before_neg(
    perm: Option<&[i64]>,
    t_is_output: bool,
    t_read_twice: bool,
) -> (Builder, usize) {
    let mut b = Builder::named("before");
    b.input("x", ty(DataType::F32, &[2, 3, 4]));
    let t = b.node("t", "Transpose", &["x"], &["t_out"]);
    if let Some(perm) = perm {
        b.attribute(t, "perm", AttrValue::Ints(perm.to_vec()));
    }
    let neg = b.node("neg", "Neg", &["t_out"], &["n"]);
    b.output("n");
    if t_is_output {
        b.output("t_out");
    }
    if t_read_twice {
        b.node("relu", "Relu", &["t_out"], &["r"]);
        b.output("r");
    }
    (b, neg)
}

#[test]
fn a_transpose_before_that_does_not_cancel_is_kept_while_read() {
    for (is_output, read_twice, left) in [(false, false, 1), (true, false, 2), (false, true, 2)] {
        let (b, neg) = transpose_before_neg(Some(&[1, 2, 0]), is_output, read_twice);
        with_api(b, |api| {
            transpose_input(api, neg, 0, &[1, 2, 0], &[2, 0, 1]);
            assert_eq!(count(api, "Transpose"), left, "{is_output} {read_twice}");
        });
    }
    // A Transpose of no perm, or of a perm of another length, is not merged: a new Transpose follows it.
    for perm in [None, Some(&[1, 0][..])] {
        let (b, neg) = transpose_before_neg(perm, false, false);
        with_api(b, |api| {
            transpose_input(api, neg, 0, &[1, 2, 0], &[2, 0, 1]);
            assert_eq!(count(api, "Transpose"), 2, "{perm:?}");
        });
    }
}

/// `DequantizeLinear(q, scale, zp) -> d -> Neg` with `q` a weight of `dims` and the given scale and axis.
fn dq_before_neg(
    dims: &[usize],
    scale_dims: &[usize],
    axis: Option<i64>,
) -> (Builder, usize, usize, u32) {
    let mut b = Builder::named("dq");
    let n: usize = dims.iter().product();
    let q = b.weight("q", DataType::U8, dims, vec![1; n]);
    let s: usize = scale_dims.iter().product();
    b.f32_weight("scale", scale_dims, &vec![0.5; s]);
    b.weight("zp", DataType::U8, scale_dims, vec![0; s]);
    let dq = b.node_in("", OPSET, "dq", "DequantizeLinear", &["q", "scale", "zp"], &["d"]);
    if let Some(axis) = axis {
        b.attribute(dq, "axis", AttrValue::Int(axis));
    }
    let neg = b.node("neg", "Neg", &["d"], &["n"]);
    b.output("n");
    (b, dq, neg, q)
}

#[test]
fn a_dequantized_scalar_is_left_connected() {
    let (b, dq, neg, q) = dq_before_neg(&[], &[], None);
    with_api(b, |api| {
        let d = api.input(neg, 0);
        transpose_input(api, neg, 0, &[1, 0], &[1, 0]);
        assert_eq!(api.input(neg, 0), d);
        assert_eq!(api.input(dq, 0), Some(q));
    });
}

#[test]
fn a_per_axis_dequantization_whose_axis_the_perm_does_not_index_is_not_transposed() {
    let (b, _, neg, _) = dq_before_neg(&[2, 3, 4], &[4], Some(2));
    with_api(b, |api| {
        let d = api.input(neg, 0);
        transpose_input(api, neg, 0, &[1, 0], &[1, 0]);
        assert_eq!(api.input(neg, 0), d);
        assert_eq!(count(api, "Transpose"), 0);
    });
}

#[test]
fn a_dequantized_weight_that_is_a_graph_output_is_not_looked_past() {
    for output in [false, true] {
        let (mut b, _, _, _) = dq_before_neg(&[2, 3], &[], None);
        if output {
            b.output("q");
        }
        with_api(b, |api| {
            let d = api.input(1, 0);
            assert_eq!(dq_with_const_input_and_single_consumer(api, d).is_some(), !output);
        });
    }
}

#[test]
fn quantization_of_an_invalid_axis_or_by_blocks() {
    let (b, dq, _, _) = dq_before_neg(&[2, 3, 4], &[4], Some(5));
    with_api(b, |api| assert_eq!(quantization_info(api, dq), None));
    let (mut b, dq, _, _) = dq_before_neg(&[2, 3, 4], &[4], Some(-1));
    b.attribute(dq, "block_size", AttrValue::Int(2));
    with_api(b, |api| {
        let info = quantization_info(api, dq).expect("a quantization");
        assert_eq!((info.mode, info.norm_axis), (QuantizationMode::Blocked, 2));
    });
}

#[test]
fn nodes_added_before_opset_13_or_of_an_unknown_domain() {
    let mut b = Builder::named("added");
    let x = b.input("x", ty(DataType::F32, &[2]));
    with_api(b, |api| {
        let unsqueeze = make_squeeze_or_unsqueeze(api, 12, "Unsqueeze", x, &[0]);
        assert_eq!(api.attr_ints(unsqueeze, "axes"), Some(vec![0]));
        assert_eq!(api.inputs(unsqueeze).len(), 1);
        let attrs = QuantizeAttrs { axis: Some(0), saturate: Some(0), ..QuantizeAttrs::default() };
        let q = make_quantize_op(api, "other.domain", &[Some(x)], attrs);
        assert_eq!((api.attr_int(q, "axis"), api.attr_int(q, "saturate")), (Some(0), None));
        let dq = make_dequantize_op(api, "other.domain", &[Some(x)], Some(0), Some(4));
        assert_eq!((api.attr_int(dq, "axis"), api.attr_int(dq, "block_size")), (Some(0), None));
    });
}

/// `x -> DequantizeLinear(x, scale[, zp]) -> Transpose([1, 0]) -> t`, the DequantizeLinear of `domain`, `x` of
/// `dtype` (untyped when `None`) or missing when `missing_x`, `t` missing when `missing_t`; whether
/// `make_qdq_node_unit` added a pair at `opset`.
struct QdqUnit<'a> {
    dtype: Option<DataType>,
    zero_point: bool,
    domain: &'a str,
    opset: i64,
    block_size: bool,
    missing_x: bool,
    missing_t: bool,
}

impl QdqUnit<'_> {
    fn adds(self) -> bool {
        let mut b = Builder::named("qdq_unit");
        match self.dtype {
            Some(dtype) => b.input("x", ty(dtype, &[2, 3])),
            None => b.input("x", ValueType { dtype: DataType::U8, shape: None }),
        };
        if self.dtype.is_none() {
            b.graph.values[0].ty = None;
        }
        // By blocks, one scale per column (a scalar scale quantizes per tensor whatever the attributes).
        if self.block_size {
            b.f32_weight("scale", &[3], &[0.5; 3]);
        } else {
            b.f32_weight("scale", &[], &[0.5]);
        }
        let mut inputs = vec![if self.missing_x { "" } else { "x" }, "scale"];
        if self.zero_point {
            b.u8_weight("zp", 0);
            inputs.push("zp");
        }
        let dq = b.node_in(self.domain, 21, "dq", "DequantizeLinear", &inputs, &["d"]);
        if self.block_size {
            b.attribute(dq, "block_size", AttrValue::Int(2));
        }
        let t = b.node("t", "Transpose", &["d"], &[if self.missing_t { "" } else { "t" }]);
        b.attribute(t, "perm", AttrValue::Ints(vec![1, 0]));
        if !self.missing_t {
            b.output("t");
        }
        let mut weights = b.weights;
        let mut editor = Editor::new(b.graph);
        let mut api = Api::new(&mut editor, &mut weights, self.opset);
        make_qdq_node_unit(&mut api, dq)
    }
}

const QDQ_UNIT: QdqUnit<'static> = QdqUnit {
    dtype: Some(DataType::U8),
    zero_point: true,
    domain: "",
    opset: 21,
    block_size: false,
    missing_x: false,
    missing_t: false,
};

#[test]
fn a_qdq_pair_is_added_after_a_transpose_of_a_dequantization_it_can_repeat() {
    assert!(QDQ_UNIT.adds());
    assert!(QdqUnit { dtype: None, zero_point: false, ..QDQ_UNIT }.adds(), "an untyped input");
    assert!(QdqUnit { zero_point: false, ..QDQ_UNIT }.adds(), "8-bit unsigned, no zero point");
    let i8_input = QdqUnit { dtype: Some(DataType::I8), zero_point: false, ..QDQ_UNIT };
    assert!(i8_input.adds(), "8-bit signed at opset 21");
    assert!(!QdqUnit { missing_x: true, ..QDQ_UNIT }.adds(), "no input");
    assert!(!QdqUnit { block_size: true, ..QDQ_UNIT }.adds(), "by blocks");
    assert!(!QdqUnit { missing_t: true, ..QDQ_UNIT }.adds(), "the Transpose writes nothing");
    let contrib = teseladb_names::ONNX_DOMAIN_CONTRIB;
    let signed = QdqUnit { dtype: Some(DataType::I8), zero_point: false, ..QDQ_UNIT };
    assert!(!QdqUnit { domain: contrib, ..signed }.adds(), "another domain");
    assert!(!QdqUnit { opset: 18, ..signed }.adds(), "before opset 21");
    let wide = QdqUnit { dtype: Some(DataType::I32), ..signed };
    assert!(!wide.adds(), "32-bit integers");
}

/// `x (u8) -> DequantizeLinear(scale_a) -> Relu -> QuantizeLinear(scale_b) -> y (u8)`; `scale_b` a graph input with
/// `scale_b_input`, and the Q of `q_domain`.
fn qdq_pair(
    scale_b: f32,
    scale_b_input: bool,
    x_typed: bool,
    q_domain: &str,
) -> (Builder, usize, usize) {
    let mut b = Builder::named("pair");
    if x_typed {
        b.input("x", ty(DataType::U8, &[4]));
    } else {
        b.input("x", ValueType { dtype: DataType::U8, shape: None });
        b.graph.values[0].ty = None;
    }
    b.f32_weight("scale_a", &[], &[0.5]);
    if scale_b_input {
        b.input("scale_b", ty(DataType::F32, &[]));
    } else {
        b.f32_weight("scale_b", &[], &[scale_b]);
    }
    b.u8_weight("zp", 0);
    let dq = b.node("dq", "DequantizeLinear", &["x", "scale_a", "zp"], &["d"]);
    b.node("relu", "Relu", &["d"], &["r"]);
    let q = b.node_in(q_domain, 1, "q", "QuantizeLinear", &["r", "scale_b", "zp"], &["y"]);
    b.typed("y", ty(DataType::U8, &[4]));
    b.output("y");
    (b, dq, q)
}

#[test]
fn a_dequantize_and_quantize_pair_matches_on_domain_type_and_scale() {
    for (scale_b, scale_b_input, x_typed, domain, matches) in [
        (0.5, false, true, "", true),
        (0.25, false, true, "", false),
        (0.5, true, true, "", false),
        (0.5, false, false, "", false),
        (0.5, false, true, teseladb_names::ONNX_DOMAIN_CONTRIB, false),
    ] {
        let (b, dq, q) = qdq_pair(scale_b, scale_b_input, x_typed, domain);
        with_api(b, |api| {
            assert_eq!(
                check_qdq_node_pair_match(api, dq, q),
                matches,
                "{scale_b} {scale_b_input} {x_typed} {domain}"
            );
        });
    }
}
