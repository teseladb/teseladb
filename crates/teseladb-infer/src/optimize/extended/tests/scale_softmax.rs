// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's cases of `BiasSoftmaxFusion` and `MatMulScaleFusion` (026 T289, FR-126, FR-128). The original
//! assigns the softmax graphs to its GPU device, where the fusion runs: here [`BiasSoftmaxFusion::for_gpu`]. Its graph
//! of bfloat16 has no counterpart, since the importer has no bfloat16 type, and its case of an incompatible device of
//! the scale fusion needs a GPU device. The graphs of `matmul_scale_gen.py` and the softmax graph of opset 13 name
//! the original's own domain: they are built here as the script writes them.

use super::*;
use crate::optimize::extended::{BiasSoftmaxFusion, MatMulScaleFusion};
use crate::tensor::Dim;

/// The value of an integer attribute of the first node of `op_type`.
fn int_attribute(g: &Graph, op_type: &str, name: &str) -> Option<i64> {
    let node = g.nodes.iter().find(|n| n.op_type == op_type)?;
    match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Int(v)) => Some(*v),
        _ => None,
    }
}

fn run_bias_softmax(
    (mut g, mut w): (Graph, Vec<Weight<'static>>),
    fusion: BiasSoftmaxFusion,
) -> Graph {
    run_levels(&mut g, &mut w, &[&[&fusion]]);
    g
}

/// The original's `TestFusionOccurs`.
fn check_fusion_occurs(graph: (Graph, Vec<Weight<'static>>), axis: i64, is_inner_broadcast: bool) {
    let g = run_bias_softmax(graph, BiasSoftmaxFusion::for_gpu());
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Softmax"), 0);
    assert_eq!(count(&g, &contrib("BiasSoftmax")), 1);
    assert_eq!(int_attribute(&g, "BiasSoftmax", "axis"), Some(axis));
    assert_eq!(
        int_attribute(&g, "BiasSoftmax", "is_inner_broadcast"),
        Some(i64::from(is_inner_broadcast))
    );
}

/// The original's `TestNoFusionOccurs`.
fn check_no_fusion(g: &Graph) {
    assert_eq!(count(g, "Add"), 1);
    assert_eq!(count(g, "Softmax"), 1);
    assert_eq!(count(g, &contrib("BiasSoftmax")), 0);
}

#[test]
fn bias_softmax_fusion_test_gpu_only() {
    let g = run_bias_softmax(
        load_graph(graph_file!("fusion/bias_softmax_fusion_simple")),
        BiasSoftmaxFusion::default(),
    );
    check_no_fusion(&g);
}

#[test]
fn bias_softmax_fusion_test_simple_cuda() {
    check_fusion_occurs(load_graph(graph_file!("fusion/bias_softmax_fusion_simple")), 1, true);
}

/// The original's `bias_softmax_fusion_simple_no_axis_opset13.onnx`: an `Add` of two inputs of `[d_1, d_2]` and a
/// `Softmax` of opset 13 with no axis.
#[test]
fn bias_softmax_fusion_test_simple_opset13_default_axis() {
    const OPSET: i64 = 13;
    let mut b = Builder::named("bias_softmax");
    let t = ValueType {
        dtype: DataType::F32,
        shape: Some(
            SymbolicShape::new(vec![Dim::Param("d_1".to_string()), Dim::Param("d_2".to_string())])
                .expect("a shape"),
        ),
    };
    b.input("input", t.clone());
    b.input("bias", t);
    b.node_in("", OPSET, "add", "Add", &["input", "bias"], &["add_out"]);
    b.node_in("", OPSET, "softmax", "Softmax", &["add_out"], &["output"]);
    b.output("output");
    check_fusion_occurs(infer(b, OPSET), 1, true);
}

/// The original's graphs of `bias_softmax_gen.py` of an input of nine named dimensions `d_0` to `d_8`, one more than
/// the executor's largest rank: built here without `d_0`, which every case broadcasts alike, so the softmax axis and
/// the expected axis are one less. `bias` names the dimensions of the bias, `1` a fixed one.
fn rank_8_softmax(bias: &[&str], axis: i64, bias_first: bool) -> (Graph, Vec<Weight<'static>>) {
    const OPSET: i64 = 12;
    let named = |dims: &[&str]| {
        let dims = dims
            .iter()
            .map(|d| if *d == "1" { Dim::Value(1) } else { Dim::Param((*d).to_string()) });
        ValueType {
            dtype: DataType::F32,
            shape: Some(SymbolicShape::new(dims.collect()).expect("a shape")),
        }
    };
    let mut b = Builder::named("bias_softmax");
    b.input("input", named(&["d_1", "d_2", "d_3", "d_4", "d_5", "d_6", "d_7", "d_8"]));
    b.input("bias", named(bias));
    let inputs = if bias_first { ["bias", "input"] } else { ["input", "bias"] };
    b.node_in("", OPSET, "add", "Add", &inputs, &["add_out"]);
    let softmax = b.node_in("", OPSET, "softmax", "Softmax", &["add_out"], &["output"]);
    b.attribute(softmax, "axis", AttrValue::Int(axis));
    b.output("output");
    infer(b, OPSET)
}

/// The bias of the middle-ones graphs without `d_0`.
const MIDDLE_ONES: [&str; 8] = ["d_1", "d_2", "1", "1", "1", "d_6", "d_7", "d_8"];

#[test]
fn bias_softmax_fusion_test_middle_ones() {
    check_fusion_occurs(rank_8_softmax(&MIDDLE_ONES, 5, false), 5, true);
}

#[test]
fn bias_softmax_fusion_test_reversed_inputs() {
    check_fusion_occurs(rank_8_softmax(&MIDDLE_ONES, 5, true), 5, true);
}

#[test]
fn bias_softmax_fusion_test_bad_axis() {
    let graph = rank_8_softmax(&MIDDLE_ONES, 2, true);
    check_no_fusion(&run_bias_softmax(graph, BiasSoftmaxFusion::for_gpu()));
}

#[test]
fn bias_softmax_fusion_test_all_leading_ones() {
    let bias = ["1", "1", "1", "1", "1", "d_6", "d_7", "d_8"];
    check_fusion_occurs(rank_8_softmax(&bias, 5, false), 5, true);
}

#[test]
fn bias_softmax_fusion_test_some_leading_ones() {
    check_fusion_occurs(rank_8_softmax(&["1", "1", "d_6", "d_7", "d_8"], 5, false), 5, false);
}

#[test]
fn bias_softmax_fusion_test_no_leading_ones() {
    check_fusion_occurs(rank_8_softmax(&["d_6", "d_7", "d_8"], 5, false), 5, false);
}

/// An `Add` of an input of `[2, 3, 3, 3, 2, 3, 3, 3]` and a bias of `bias_shape`, and a `Softmax` on axis 6.
fn add_softmax(opset: i64, bias_shape: &[usize]) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("bias_softmax");
    b.input("input", ty(DataType::F32, &[2, 3, 3, 3, 2, 3, 3, 3]));
    b.input("bias", ty(DataType::F32, bias_shape));
    b.node_in("", opset, "add", "Add", &["input", "bias"], &["add_out"]);
    let softmax = b.node_in("", opset, "softmax", "Softmax", &["add_out"], &["output"]);
    b.attribute(softmax, "axis", AttrValue::Int(6));
    b.output("output");
    infer(b, opset)
}

#[test]
fn bias_softmax_fusion_test_outer_broadcast() {
    // The bias of a lower rank, then of the same rank.
    for bias_shape in [&[2, 3, 3, 3][..], &[1, 1, 1, 1, 2, 3, 3, 3]] {
        let graph = add_softmax(12, bias_shape);
        assert_eq!(count(&graph.0, "Softmax"), 1);
        check_fusion_occurs(graph, 6, false);
    }
}

#[test]
fn bias_softmax_fusion_test_opset13_invalid_axis() {
    let graph = add_softmax(14, &[2, 3, 3, 3]);
    let g = run_bias_softmax(graph, BiasSoftmaxFusion::for_gpu());
    assert_eq!(count(&g, "Softmax"), 1);
    assert_eq!(count(&g, &contrib("BiasSoftmax")), 0);
}

/// An `Add` of inputs of `(dtype, dims)` and a `Softmax` of `opset` and `axis`, the types given and not inferred.
fn typed_add_softmax(
    opset: i64,
    dtype: DataType,
    s1: &[usize],
    s2: &[usize],
    axis: Option<i64>,
) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("bias_softmax");
    b.input("input", ty(dtype, s1));
    b.input("bias", ty(dtype, s2));
    b.node_in("", opset, "add", "Add", &["input", "bias"], &["add_out"]);
    let softmax = b.node_in("", opset, "softmax", "Softmax", &["add_out"], &["output"]);
    if let Some(axis) = axis {
        b.attribute(softmax, "axis", AttrValue::Int(axis));
    }
    b.output("output");
    (b.graph, b.weights)
}

#[test]
fn bias_softmax_fusion_of_types_axes_and_shapes_it_cannot_align() {
    let f32 = DataType::F32;
    let no_fusion = [
        typed_add_softmax(11, DataType::I32, &[2, 4], &[2, 4], None),
        typed_add_softmax(11, f32, &[2, 4], &[2, 4], Some(5)),
        typed_add_softmax(11, f32, &[4], &[2, 3, 4], Some(1)),
        typed_add_softmax(13, f32, &[3, 4], &[2, 1, 4], None),
    ];
    for graph in no_fusion {
        check_no_fusion(&run_bias_softmax(graph, BiasSoftmaxFusion::for_gpu()));
    }
    // The default axis of opset 11 is 1.
    check_fusion_occurs(typed_add_softmax(11, f32, &[2, 4], &[2, 4], None), 1, true);
    // The bias first: the shorter shape.
    let g = run_bias_softmax(
        typed_add_softmax(13, f32, &[4], &[2, 4], None),
        BiasSoftmaxFusion::for_gpu(),
    );
    assert_eq!(count(&g, &contrib("BiasSoftmax")), 1);
    let fused = g.nodes.iter().find(|n| n.op_type == "BiasSoftmax").expect("the fused node");
    assert_eq!(g.values[fused.inputs[0].expect("an input") as usize].name, "bias");
}

/// The scale of `matmul_scale_gen.py`.
const SCALE_VALUE: f32 = 3.0;
/// Its opset.
const SCALE_OPSET: i64 = 12;

/// A shape of fixed and named sizes.
fn shape(dtype: DataType, dims: &[&str]) -> ValueType {
    let dims = dims
        .iter()
        .map(|d| d.parse().map_or_else(|_| Dim::Param((*d).to_string()), Dim::Value))
        .collect();
    ValueType { dtype, shape: Some(SymbolicShape::new(dims).expect("a shape")) }
}

fn scale_node(b: &mut Builder, name: &str, op: &str, inputs: &[&str], output: &str) {
    b.node_in("", SCALE_OPSET, name, op, inputs, &[output]);
}

/// The script's `gen`: a `MatMul` or `FusedMatMul` with `alpha` of the scale, its inputs scaled by a `Mul` and a
/// `Div` and its output by a `Mul` as asked.
fn matmul_scale(
    fused: bool,
    scale_input_0: bool,
    scale_input_1: bool,
    scale_output: bool,
) -> Builder {
    let mut b = Builder::named("MatMulScaleTest");
    b.input("input_0", shape(DataType::F32, &["2", "M", "K"]));
    b.input("input_1", shape(DataType::F32, &["2", "K", "N"]));
    b.f32_weight("scale", &[], &[SCALE_VALUE]);
    b.f32_weight("scale_reciprocal", &[], &[1.0 / SCALE_VALUE]);
    if scale_input_0 {
        scale_node(&mut b, "scale input_0", "Mul", &["input_0", "scale"], "scaled_input_0");
    }
    if scale_input_1 {
        scale_node(
            &mut b,
            "scale input_1",
            "Div",
            &["input_1", "scale_reciprocal"],
            "scaled_input_1",
        );
    }
    let in0 = if scale_input_0 { "scaled_input_0" } else { "input_0" };
    let in1 = if scale_input_1 { "scaled_input_1" } else { "input_1" };
    let out = if scale_output { "unscaled_output" } else { "output" };
    if fused {
        let contrib_domain = teseladb_names::ONNX_DOMAIN_CONTRIB;
        let n = b.node_in(contrib_domain, 1, "FusedMatMul", "FusedMatMul", &[in0, in1], &[out]);
        b.attribute(n, "alpha", AttrValue::Float(SCALE_VALUE));
    } else {
        b.node_in("", SCALE_OPSET, "MatMul", "MatMul", &[in0, in1], &[out]);
    }
    if scale_output {
        scale_node(&mut b, "scale output", "Mul", &["scale", "unscaled_output"], "output");
    }
    b.output("output");
    b
}

/// The counts of every operator of the graph, as the original's `CountOpsInGraph`.
fn op_counts(g: &Graph) -> Vec<(String, usize)> {
    let mut ops: Vec<String> =
        g.nodes.iter().map(|n| format!("{}.{}", n.domain, n.op_type)).collect();
    ops.sort();
    ops.dedup();
    ops.into_iter()
        .map(|op| {
            (
                op.clone(),
                g.nodes.iter().filter(|n| format!("{}.{}", n.domain, n.op_type) == op).count(),
            )
        })
        .collect()
}

fn run_scale(
    (mut g, mut w): (Graph, Vec<Weight<'static>>),
    fusion: &MatMulScaleFusion,
) -> (Vec<(String, usize)>, Graph) {
    let before = op_counts(&g);
    run_levels(&mut g, &mut w, &[&[fusion]]);
    (before, g)
}

#[test]
fn matmul_scale_fusion_fusable_models() {
    for (fused, in0, in1, out) in [
        (false, true, false, false),
        (false, true, true, false),
        (false, true, true, true),
        (true, true, true, true),
    ] {
        let (before, g) = run_scale(
            infer(matmul_scale(fused, in0, in1, out), SCALE_OPSET),
            &MatMulScaleFusion::default(),
        );
        for op in ["Mul", "Div", "MatMul"] {
            assert_eq!(count(&g, op), 0, "{op}");
        }
        assert_eq!(count(&g, &contrib("FusedMatMul")), 1);
        let scales = before
            .iter()
            .filter(|(op, _)| {
                op.ends_with(".Mul") || op.ends_with(".Div") || op.ends_with(".FusedMatMul")
            })
            .map(|(_, n)| *n)
            .sum::<usize>();
        let node = g.nodes.iter().find(|n| n.op_type == "FusedMatMul").expect("the fused node");
        let alpha = match node.attribute("alpha").map(|a| &a.value) {
            Some(AttrValue::Float(a)) => *a,
            other => panic!("alpha: {other:?}"),
        };
        let expected = SCALE_VALUE.powi(i32::try_from(scales).expect("a count"));
        assert!((alpha - expected).abs() <= expected * 1e-6, "alpha {alpha}, expected {expected}");
    }
}

/// The script's `gen_unfusable` and `gen_unfusable_scale_broadcast_changes_shape`.
fn matmul_scale_unfusable(case: usize) -> Builder {
    let mut b = Builder::named("MatMulScaleTest");
    if case == 3 {
        b.input("input_0", shape(DataType::F32, &["M", "K"]));
        b.input("input_1", shape(DataType::F32, &["1", "K", "N"]));
        b.f32_weight("scale_with_leading_dims", &[1, 1, 1], &[SCALE_VALUE]);
        scale_node(
            &mut b,
            "scale input_0",
            "Mul",
            &["scale_with_leading_dims", "input_0"],
            "scaled_input_0",
        );
    } else {
        b.input("input_0", shape(DataType::F32, &["2", "M", "K"]));
        b.input("input_1", shape(DataType::F32, &["2", "K", "N"]));
        b.f32_weight("scale", &[], &[SCALE_VALUE]);
        b.f32_weight("scale_non_scalar", &[2, 1, 1], &[SCALE_VALUE, SCALE_VALUE]);
        let (op, inputs) = match case {
            0 => ("Div", ["scale", "input_0"]),
            1 => ("Mul", ["scale_non_scalar", "input_0"]),
            _ => ("Mul", ["input_0", "input_0"]),
        };
        scale_node(&mut b, "scale input_0", op, &inputs, "scaled_input_0");
    }
    b.node_in("", SCALE_OPSET, "MatMul", "MatMul", &["scaled_input_0", "input_1"], &["output"]);
    b.output("output");
    b
}

#[test]
fn matmul_scale_fusion_unfusable_models() {
    // The division of a scale by the input, a scale of two elements, a scale that is no constant, and a scale whose
    // leading dimensions would broadcast the input to a larger rank.
    for case in 0..4 {
        let (before, g) = run_scale(
            infer(matmul_scale_unfusable(case), SCALE_OPSET),
            &MatMulScaleFusion::default(),
        );
        assert_eq!(op_counts(&g), before, "case {case}");
    }
}

#[test]
fn matmul_scale_fusion_reused_input_scale() {
    let mut b = Builder::named("MatMulScaleTest");
    b.input("input_0", shape(DataType::F32, &["2", "M", "K"]));
    b.input("input_1", shape(DataType::F32, &["2", "K", "N"]));
    b.input("input_2", shape(DataType::F32, &["2", "K", "N"]));
    b.f32_weight("scale", &[], &[SCALE_VALUE]);
    scale_node(&mut b, "scale input_0", "Mul", &["input_0", "scale"], "scaled_input_0");
    b.node_in(
        "",
        SCALE_OPSET,
        "MatMul input_0 and input_1",
        "MatMul",
        &["scaled_input_0", "input_1"],
        &["output_0"],
    );
    b.node_in(
        "",
        SCALE_OPSET,
        "MatMul input_0 and input_2",
        "MatMul",
        &["scaled_input_0", "input_2"],
        &["output_1"],
    );
    b.output("output_0");
    b.output("output_1");
    let (_, g) = run_scale(infer(b, SCALE_OPSET), &MatMulScaleFusion::default());
    for op in ["Mul", "Div", "MatMul"] {
        assert_eq!(count(&g, op), 0, "{op}");
    }
    assert_eq!(count(&g, &contrib("FusedMatMul")), 2);
}

#[test]
fn matmul_scale_fusion_excluded_initializer_name() {
    let graph = infer(matmul_scale(false, true, false, false), SCALE_OPSET);
    let (before, g) = run_scale(graph, &MatMulScaleFusion::excluding(&["scale"]));
    assert_eq!(op_counts(&g), before);
}

/// The script's `gen_int32` and `gen_double`: one `Mul` by a scale of `dtype` before a `MatMul`, at `opset`.
fn matmul_scale_typed(
    dtype: DataType,
    scale: Vec<u8>,
    opset: i64,
) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("MatMulScaleTest");
    b.input("input_0", shape(dtype, &["2", "M", "K"]));
    b.input("input_1", shape(dtype, &["2", "K", "N"]));
    b.weight("scale", dtype, &[], scale);
    b.node_in("", opset, "scale input_0", "Mul", &["input_0", "scale"], &["scaled_input_0"]);
    b.node_in(
        "",
        opset,
        "MatMul input_0 and input_1",
        "MatMul",
        &["scaled_input_0", "input_1"],
        &["output"],
    );
    b.output("output");
    infer(b, opset)
}

#[test]
fn matmul_scale_fusion_unsupported_input_type() {
    let graph = matmul_scale_typed(DataType::I32, 3i32.to_le_bytes().to_vec(), SCALE_OPSET);
    let (before, g) = run_scale(graph, &MatMulScaleFusion::default());
    assert_eq!(op_counts(&g), before);
}

#[test]
fn matmul_scale_fusion_double_type() {
    let graph =
        matmul_scale_typed(DataType::F64, f64::from(SCALE_VALUE).to_le_bytes().to_vec(), 13);
    let (_, g) = run_scale(graph, &MatMulScaleFusion::default());
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, "MatMul"), 0);
    assert_eq!(count(&g, &contrib("FusedMatMul")), 1);
}

/// An excluded divisor, and a scale whose weight holds bytes, are not taken.
#[test]
fn matmul_scale_fusion_refuses_an_excluded_divisor_and_a_scale_of_bytes() {
    let mut b = Builder::named("MatMulScaleTest");
    b.input("input_0", shape(DataType::F32, &["2", "M", "K"]));
    b.input("input_1", shape(DataType::F32, &["2", "K", "N"]));
    b.f32_weight("divisor", &[], &[SCALE_VALUE]);
    scale_node(&mut b, "scale input_0", "Div", &["input_0", "divisor"], "scaled_input_0");
    b.node_in("", SCALE_OPSET, "MatMul", "MatMul", &["scaled_input_0", "input_1"], &["output"]);
    b.output("output");
    let graph = infer(b, SCALE_OPSET);
    let (before, g) = run_scale(graph, &MatMulScaleFusion::excluding(&["divisor"]));
    assert_eq!(op_counts(&g), before);
    let (g, mut w) = matmul_scale_typed(DataType::F32, SCALE_VALUE.to_le_bytes().to_vec(), 13);
    let scale = g.value_id("scale").expect("the scale");
    let tensor = g.initializers.iter().find(|i| i.value == scale).expect("a weight").tensor;
    w[tensor as usize].dtype = DataType::U8;
    w[tensor as usize].data = vec![2].into();
    let (before, g) = run_scale((g, w), &MatMulScaleFusion::default());
    assert_eq!(op_counts(&g), before);
}

#[test]
fn matmul_scale_fusion_with_scale_input() {
    const OPSET: i64 = 14;
    let mut b = Builder::named("MatMulScaleTest");
    b.input("input_0", ty(DataType::F32, &[]));
    b.input("input_1", shape(DataType::F32, &["1", "K"]));
    b.f32_weight("scale", &[1], &[1.0]);
    b.node_in("", OPSET, "scale input_0", "Mul", &["input_0", "scale"], &["scaled_input_0"]);
    b.node_in(
        "",
        OPSET,
        "MatMul input_0 and input_1",
        "MatMul",
        &["scaled_input_0", "input_1"],
        &["output_0"],
    );
    b.output("output_0");
    let (_, g) = run_scale(infer(b, OPSET), &MatMulScaleFusion::default());
    assert_eq!(count(&g, "Mul"), 1);
    assert_eq!(count(&g, "MatMul"), 1);
    assert_eq!(count(&g, &contrib("FusedMatMul")), 0);
}
