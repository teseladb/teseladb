// Origin: f6d7f028bd436fbf85bc538c14d0352f48a7550659099647b0f93b473d00b905
//! The original's cases of the skip layer normalization fusions (026 T289, FR-126, FR-128). The graphs of
//! `skip_layer_norm_gen.py` with casts name the original's own domain: they are built here as the script writes them,
//! in single precision. The original counts the `Cast` nodes it inserts to turn half precision into single; the
//! importer loads half precision in single precision, so the fusion inserts none and those counts are 0 here.

use super::*;
use crate::optimize::extended::{BiasSkipLayerNormFusion, SkipLayerNormFusion};

/// The counts the original's `TestSkipLayerNormFusion` checks after its levels: the layer normalization fusion at
/// levels 1 and 2 and the skip fusion at level 2.
fn check_skip_layer_norm_fusion(
    (mut g, mut w): (Graph, Vec<Weight<'static>>),
    add: usize,
    ln: usize,
    skip_ln: usize,
    cast: usize,
) {
    run_levels(
        &mut g,
        &mut w,
        &[
            &[&LayerNormFusion::new(Level::L1)],
            &[&LayerNormFusion::new(Level::L2), &SkipLayerNormFusion],
        ],
    );
    for op in ["Div", "Sub", "ReduceMean", "Pow", "Sqrt"] {
        assert_eq!(count(&g, op), 0, "{op}");
    }
    assert_eq!(count(&g, "Add"), add, "Add");
    assert_eq!(count(&g, "LayerNormalization"), ln, "LayerNormalization");
    assert_eq!(count(&g, &contrib("SkipLayerNormalization")), skip_ln, "SkipLayerNormalization");
    assert_eq!(count(&g, "Cast"), cast, "Cast");
}

#[test]
fn skip_layer_norm_fusion_test() {
    let cases: [(&[u8], usize, usize, usize); 9] = [
        (graph_file!("fusion/skip_layer_norm_format1"), 0, 0, 1),
        (graph_file!("fusion/skip_layer_norm_format2"), 0, 0, 1),
        (graph_file!("fusion/skip_layer_norm_format3"), 0, 0, 1),
        (graph_file!("fusion/skip_layer_norm_format1_partial"), 1, 0, 1),
        (graph_file!("fusion/skip_layer_norm_format2_partial"), 1, 0, 1),
        (graph_file!("fusion/skip_layer_norm_format3_no_fusion"), 1, 1, 0),
        (graph_file!("fusion/skip_layer_norm_format1_graph_output"), 1, 0, 1),
        (graph_file!("fusion/skip_layer_norm_format2_graph_output"), 1, 0, 1),
        (graph_file!("fusion/skip_layer_norm_format3_graph_output"), 1, 1, 0),
    ];
    for (bytes, add, ln, skip_ln) in cases {
        check_skip_layer_norm_fusion(load_graph(bytes), add, ln, skip_ln, 0);
    }
}

/// The formats of `skip_layer_norm_gen.py`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    One,
    Two,
    Three,
}

/// The original's `skip_layer_norm_gen.py` model with casts, in single precision: a `Cast` of the input of the layer
/// normalization, an `Add` that also reads it when `multi_output_add`, and the output of an `Add` as a graph output
/// when `add_output_in_graph_output`.
fn skip_layer_norm_with_cast(
    format: Format,
    multi_output_add: bool,
    add_output_in_graph_output: bool,
) -> (Graph, Vec<Weight<'static>>) {
    const OPSET: i64 = 12;
    const SHAPE: [usize; 3] = [16, 32, 4];
    let mut b = Builder::named("SkipLayerNorm_format3");
    let node = |b: &mut Builder, name: &str, op: &str, inputs: &[&str], outputs: &[&str]| {
        b.node_in("", OPSET, name, op, inputs, outputs)
    };
    b.input("A", ty(DataType::F32, &SHAPE));
    b.input("B", ty(DataType::F32, &SHAPE));
    b.f32_weight("pow_in_2", &[], &[2.0]);
    b.f32_weight("const_e12", &[], &[1e-12]);
    b.f32_weight("gamma", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("beta", &[4], &[0.1, 0.2, 0.3, 0.4]);
    // The Adds in front: the script lists them after the normalization, the builder needs them first.
    match format {
        Format::One => {
            b.f32_weight("bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
            node(&mut b, "add3", "Add", &["A", "bias"], &["add3_out"]);
            node(&mut b, "add2", "Add", &["add3_out", "B"], &["ln_in"]);
        }
        Format::Two => {
            b.f32_weight("bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
            node(&mut b, "add3", "Add", &["B", "bias"], &["add3_out"]);
            node(&mut b, "add2", "Add", &["A", "add3_out"], &["ln_in"]);
        }
        Format::Three => {
            node(&mut b, "add2", "Add", &["A", "B"], &["ln_in"]);
        }
    }
    let cast = node(&mut b, "cast", "Cast", &["ln_in"], &["c_out"]);
    b.attribute(cast, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
    let reduce = |b: &mut Builder, name: &str, input: &str, output: &str| {
        let n = node(b, name, "ReduceMean", &[input], &[output]);
        b.attribute(n, "axes", AttrValue::Ints(vec![-1]));
        b.attribute(n, "keepdims", AttrValue::Int(1));
    };
    reduce(&mut b, "reduce1", "c_out", "rd1_out");
    node(&mut b, "sub1", "Sub", &["c_out", "rd1_out"], &["sb1_out"]);
    node(&mut b, "sub2", "Sub", &["c_out", "rd1_out"], &["sb2_out"]);
    node(&mut b, "pow", "Pow", &["sb2_out", "pow_in_2"], &["pow_out"]);
    reduce(&mut b, "reduce2", "pow_out", "rd2_out");
    node(&mut b, "add1", "Add", &["rd2_out", "const_e12"], &["add1_out"]);
    node(&mut b, "sqrt", "Sqrt", &["add1_out"], &["sqrt_out"]);
    node(&mut b, "div1", "Div", &["sb1_out", "sqrt_out"], &["div_out"]);
    node(&mut b, "mul", "Mul", &["gamma", "div_out"], &["mul_out"]);
    node(&mut b, "add0", "Add", &["mul_out", "beta"], &["C"]);
    let extra = if format == Format::Three { "ln_in" } else { "add3_out" };
    if multi_output_add {
        node(&mut b, "neg", "Neg", &[extra], &["neg_out"]);
    }
    b.output("C");
    if add_output_in_graph_output {
        b.output(extra);
    }
    infer(b, OPSET)
}

#[test]
fn skip_layer_norm_fusion_with_cast_test() {
    let cases = [
        (Format::One, false, false, 0, 0, 1),
        (Format::Two, false, false, 0, 0, 1),
        (Format::Three, false, false, 0, 0, 1),
        (Format::One, true, false, 1, 0, 1),
        (Format::Two, true, false, 1, 0, 1),
        (Format::Three, true, false, 1, 1, 0),
        (Format::One, false, true, 1, 0, 1),
        (Format::Two, false, true, 1, 0, 1),
        (Format::Three, false, true, 1, 1, 0),
    ];
    for (format, multi_output_add, graph_output, add, ln, skip_ln) in cases {
        let graph = skip_layer_norm_with_cast(format, multi_output_add, graph_output);
        check_skip_layer_norm_fusion(graph, add, ln, skip_ln, 0);
    }
}

fn standard(b: &mut Builder, opset: i64, name: &str, op: &str, inputs: &[&str], outputs: &[&str]) {
    b.node_in("", opset, name, op, inputs, outputs);
}

/// An `Add` of two inputs of `shape` and the `LayerNormalization` of its output, with gamma and beta of
/// `norm_shape`.
fn add_layer_norm(
    opset: i64,
    shape: &[usize],
    norm_shape: &[usize],
    gamma: &[f32],
    beta: &[f32],
) -> Builder {
    let mut b = Builder::named("skip_layer_norm");
    b.input("input", ty(DataType::F32, shape));
    b.input("skip", ty(DataType::F32, shape));
    b.f32_weight("gamma", norm_shape, gamma);
    b.f32_weight("beta", norm_shape, beta);
    standard(&mut b, opset, "add", "Add", &["input", "skip"], &["add_out"]);
    let ln = b.node_in(
        "",
        opset,
        "ln",
        "LayerNormalization",
        &["add_out", "gamma", "beta"],
        &["output"],
    );
    b.attribute(ln, "axis", AttrValue::Int(-1));
    b.output("output");
    b
}

#[test]
fn skip_layer_norm_fusion_current_opset_test() {
    const HIDDEN_SIZE: usize = 64;
    let opset = MAX_STANDARD_OPSET;
    // The original draws gamma and beta at random: the fusion does not read them.
    let gamma: Vec<f32> = (0..HIDDEN_SIZE)
        .map(|i| f32::from(u8::try_from(i).expect("a step")) / 32.0 - 1.0)
        .collect();
    let beta: Vec<f32> = gamma.iter().map(|g| g / 2.0).collect();
    let b = add_layer_norm(opset, &[2, 3, HIDDEN_SIZE], &[HIDDEN_SIZE], &gamma, &beta);
    let (mut g, mut w) = infer(b, opset);
    run_levels(&mut g, &mut w, &[&[&SkipLayerNormFusion]]);
    assert_eq!(count(&g, &contrib("SkipLayerNormalization")), 1, "the fusion at opset {opset}");
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "LayerNormalization"), 0);
}

#[test]
fn skip_layer_norm_fusion_3d_gamma_no_fusion() {
    let b =
        add_layer_norm(17, &[16, 32, 4], &[1, 1, 4], &[1.0, 2.0, 3.0, 4.0], &[0.1, 0.2, 0.3, 0.4]);
    let (mut g, mut w) = infer(b, 17);
    run_levels(&mut g, &mut w, &[&[&SkipLayerNormFusion]]);
    assert_eq!(count(&g, "Add"), 1);
    assert_eq!(count(&g, "LayerNormalization"), 1);
    assert_eq!(count(&g, &contrib("SkipLayerNormalization")), 0);
}

/// The number of `SkipLayerNormalization` after the fusion of `b` at opset 17, its types inferred when `infer_types`.
fn skip_layer_norms(b: Builder, infer_types: bool) -> usize {
    let (mut g, mut w) = if infer_types { infer(b, 17) } else { (b.graph, b.weights) };
    apply_transformers(&[&SkipLayerNormFusion], &mut g, &mut w, STEPS).expect("it applies");
    count(&g, &contrib("SkipLayerNormalization"))
}

/// Sums of inputs of two dimensions, or of three and two, are not fused.
#[test]
fn skip_layer_norm_fusion_needs_two_inputs_of_three_dimensions() {
    let gamma = [1.0, 2.0, 3.0, 4.0];
    let b = add_layer_norm(17, &[2, 4], &[4], &gamma, &gamma);
    assert_eq!(skip_layer_norms(b, true), 0, "two dimensions");
    let mut b = add_layer_norm(17, &[2, 3, 4], &[4], &gamma, &gamma);
    let skip = b.graph.value_id("skip").expect("the skip");
    b.graph.values[skip as usize].ty = Some(ty(DataType::F32, &[3, 4]));
    assert_eq!(skip_layer_norms(b, true), 0, "three and two dimensions");
}

/// A bias sum whose other input has no shape is not taken (format 1, the types given by hand).
#[test]
fn skip_layer_norm_fusion_refuses_a_bias_sum_of_an_input_of_no_shape() {
    let gamma = [1.0, 2.0, 3.0, 4.0];
    let mut b = add_layer_norm(17, &[2, 3, 4], &[4], &gamma, &gamma);
    b.input("x", ValueType { dtype: DataType::F32, shape: None });
    b.f32_weight("bias", &[4], &gamma);
    b.node_in("", 17, "add2", "Add", &["x", "bias"], &["add2_out"]);
    b.typed("add2_out", ty(DataType::F32, &[2, 3, 4]));
    b.typed("add_out", ty(DataType::F32, &[2, 3, 4]));
    let add = b.graph.nodes.iter().position(|n| n.name == "add").expect("the Add");
    b.graph.nodes[add].inputs[0] = b.graph.value_id("add2_out");
    let b = sorted(b);
    // Format 3 still takes the first sum alone.
    assert_eq!(skip_layer_norms(b, false), 1);
}

/// The name of an input of a node.
fn input_name(g: &Graph, node: &crate::model::Node, i: usize) -> String {
    node.inputs[i].and_then(|v| g.value(v)).map(|v| v.name.clone()).expect("an input")
}

#[test]
fn skip_layer_norm_fusion_input_output_check() {
    // The graph with casts reads an input of half precision: the original's names of the casts it inserts
    // (`input.1_Float`, `6_Float`, `4_Float`) are the names of the inputs here, loaded in single precision.
    let cases: [(&[u8], bool); 2] = [
        (graph_file!("fusion/skip_layer_norm_input_output_check"), false),
        (graph_file!("fusion/skip_layer_norm_input_output_with_cast_check"), true),
    ];
    for (bytes, with_cast) in cases {
        let (mut g, mut w) = load_graph(bytes);
        run_levels(
            &mut g,
            &mut w,
            &[
                &[&LayerNormFusion::new(Level::L1)],
                &[&LayerNormFusion::new(Level::L2), &SkipLayerNormFusion],
            ],
        );
        let mut fused = 0;
        for node in &g.nodes {
            if node.op_type == "SkipLayerNormalization" {
                fused += 1;
                let names: Vec<String> =
                    (0..node.inputs.len()).map(|i| input_name(&g, node, i)).collect();
                assert_eq!(names, ["input.1", "6", "1", "2", "4"], "{with_cast}");
                assert_eq!(node.outputs.len(), 1);
                let output = node.outputs[0].and_then(|v| g.value(v)).map(|v| v.name.as_str());
                assert_eq!(output, Some("19"));
            } else {
                assert_eq!(node.op_type, "MatMul", "unexpected node {}", node.name);
            }
        }
        assert_eq!(fused, 1, "{with_cast}");
    }
}

#[test]
fn skip_layer_norm_fusion_no_beta() {
    let cases: [&[u8]; 2] = [
        graph_file!("fusion/skip_layer_norm_no_beta"),
        graph_file!("fusion/skip_layer_norm_no_beta_with_cast"),
    ];
    for bytes in cases {
        let (mut g, mut w) = load_graph(bytes);
        run_levels(&mut g, &mut w, &[&[&SkipLayerNormFusion]]);
        assert_eq!(count(&g, "Add"), 0);
        assert_eq!(count(&g, "LayerNormalization"), 0);
        assert_eq!(count(&g, &contrib("SkipLayerNormalization")), 1);
        assert_eq!(count(&g, "Cast"), 0);
    }
}

/// Where the bias `Add` of the original's bias cases sits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BiasAdd {
    /// At input 0 of the normalization, the bias as input 1 of the `Add`.
    Input0,
    /// At input 0, the bias as input 0 of the `Add`.
    BiasFirst,
    /// At input 1, the skip.
    Skip,
    /// At input 0, behind a `Cast` of the `MatMul`.
    Cast,
}

/// The original's bias cases: a `MatMul` of `[2, 4, 8]` by `[8, 4]`, the `Add` of `bias` and a
/// `SkipLayerNormalization` of four inputs; an `Identity` reads the `Add` when `identity_reads_add` and the
/// normalization when `identity_reads_sln`.
fn bias_skip_layer_norm(
    at: BiasAdd,
    bias_shape: &[usize],
    bias: &[f32],
    identity_reads_add: bool,
    identity_reads_sln: bool,
) -> (Graph, Vec<Weight<'static>>) {
    const OPSET: i64 = 17;
    let mut b = Builder::named("bias_skip_layer_norm");
    let other = if at == BiasAdd::Skip { "input" } else { "skip" };
    b.input("matmul_a", ty(DataType::F32, &[2, 4, 8]));
    b.input(other, ty(DataType::F32, &[2, 4, 4]));
    // The original draws the weight of the MatMul at random: the fusion does not read it.
    let matmul_b: Vec<f32> = (0..32u8).map(|i| f32::from(i) / 16.0 - 1.0).collect();
    b.f32_weight("matmul_b", &[8, 4], &matmul_b);
    b.f32_weight("gamma", &[4], &[1.0; 4]);
    b.f32_weight("beta", &[4], &[0.0; 4]);
    b.f32_weight("bias", bias_shape, bias);
    standard(&mut b, OPSET, "matmul", "MatMul", &["matmul_a", "matmul_b"], &["matmul_out"]);
    let add_input = if at == BiasAdd::Cast {
        let cast = b.node_in("", OPSET, "cast", "Cast", &["matmul_out"], &["cast_out"]);
        b.attribute(cast, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
        "cast_out"
    } else {
        "matmul_out"
    };
    let add_inputs =
        if at == BiasAdd::BiasFirst { ["bias", add_input] } else { [add_input, "bias"] };
    standard(&mut b, OPSET, "add", "Add", &add_inputs, &["add_out"]);
    let sln_inputs = if at == BiasAdd::Skip {
        ["input", "add_out", "gamma", "beta"]
    } else {
        ["add_out", "skip", "gamma", "beta"]
    };
    let contrib_domain = teseladb_names::ONNX_DOMAIN_CONTRIB;
    b.node_in(contrib_domain, 1, "sln", "SkipLayerNormalization", &sln_inputs, &["sln_out"]);
    if identity_reads_sln {
        standard(&mut b, OPSET, "identity", "Identity", &["sln_out"], &["identity_out"]);
    } else {
        b.output("sln_out");
    }
    if identity_reads_add {
        standard(&mut b, OPSET, "identity", "Identity", &["add_out"], &["identity_out"]);
    }
    if identity_reads_add || identity_reads_sln {
        b.output("identity_out");
    }
    infer(b, OPSET)
}

const BIAS: [f32; 4] = [0.1, 0.2, 0.3, 0.4];

fn run_bias(mut graph: (Graph, Vec<Weight<'static>>)) -> Graph {
    run_levels(&mut graph.0, &mut graph.1, &[&[&BiasSkipLayerNormFusion]]);
    graph.0
}

/// The node that writes a value, if any.
fn producer(g: &Graph, value: Option<u32>) -> Option<&crate::model::Node> {
    let v = value?;
    g.nodes.iter().find(|n| n.outputs.contains(&Some(v)))
}

/// The fused node's wiring: input `from_matmul` written by `writer`, the other of the first two a graph input, and
/// the bias of input 4 an initializer.
fn check_bias_fused(g: &Graph, from_matmul: usize, writer: &str) {
    assert_eq!(count(g, "Add"), 0);
    assert_eq!(count(g, &contrib("SkipLayerNormalization")), 1);
    let sln =
        g.nodes.iter().find(|n| n.op_type == "SkipLayerNormalization").expect("the fused node");
    assert_eq!(sln.inputs.len(), 5);
    assert_eq!(producer(g, sln.inputs[from_matmul]).map(|n| n.op_type.as_str()), Some(writer));
    let graph_input = sln.inputs[1 - from_matmul].expect("an input");
    assert!(producer(g, Some(graph_input)).is_none());
    assert!(g.inputs.contains(&graph_input));
    let bias = sln.inputs[4].expect("the bias");
    assert!(producer(g, Some(bias)).is_none());
    assert!(g.initializers.iter().any(|i| i.value == bias));
}

/// The graph is left as it was: the `Add` and the normalization of four inputs.
fn check_bias_not_fused(g: &Graph) {
    assert_eq!(count(g, "Add"), 1);
    assert_eq!(count(g, &contrib("SkipLayerNormalization")), 1);
    let sln = g.nodes.iter().find(|n| n.op_type == "SkipLayerNormalization").expect("the node");
    assert_eq!(sln.inputs.len(), 4);
}

/// A bias of no recorded type takes its size from its weight; gamma and beta of a size not fixed leave the hidden size
/// to the last dimension of the MatMul's output.
#[test]
fn bias_skip_layer_norm_fusion_sizes_from_the_weight_and_the_matmul() {
    let (mut g, w) = bias_skip_layer_norm(BiasAdd::Input0, &[4], &BIAS, false, false);
    let bias = g.value_id("bias").expect("the bias");
    g.values[bias as usize].ty = None;
    for name in ["gamma", "beta"] {
        let id = g.value_id(name).expect("the value");
        let free = SymbolicShape::new(vec![Dim::Param("hidden".to_string())]).expect("a shape");
        g.values[id as usize].ty = Some(ValueType { dtype: DataType::F32, shape: Some(free) });
    }
    let g = run_bias((g, w));
    check_bias_fused(&g, 0, "MatMul");
}

#[test]
fn bias_skip_layer_norm_fusion_add_at_input0() {
    let g = run_bias(bias_skip_layer_norm(BiasAdd::Input0, &[4], &BIAS, false, false));
    check_bias_fused(&g, 0, "MatMul");
}

#[test]
fn bias_skip_layer_norm_fusion_bias_as_first_add_input() {
    let g = run_bias(bias_skip_layer_norm(BiasAdd::BiasFirst, &[4], &BIAS, false, false));
    check_bias_fused(&g, 0, "MatMul");
}

#[test]
fn bias_skip_layer_norm_fusion_add_at_skip_input() {
    let g = run_bias(bias_skip_layer_norm(BiasAdd::Skip, &[4], &BIAS, false, false));
    check_bias_fused(&g, 1, "MatMul");
}

#[test]
fn bias_skip_layer_norm_fusion_with_cast() {
    // The original's MatMul is of half precision, built here in single precision.
    let g = run_bias(bias_skip_layer_norm(BiasAdd::Cast, &[4], &BIAS, false, false));
    check_bias_fused(&g, 0, "Cast");
}

#[test]
fn bias_skip_layer_norm_fusion_with_cast_bias_hidden_size_mismatch() {
    let g = run_bias(bias_skip_layer_norm(BiasAdd::Cast, &[1], &[0.5], false, false));
    check_bias_not_fused(&g);
}

#[test]
fn bias_skip_layer_norm_fusion_no_fusion_2d_bias() {
    let g = run_bias(bias_skip_layer_norm(BiasAdd::Input0, &[1, 4], &BIAS, false, false));
    check_bias_not_fused(&g);
}

#[test]
fn bias_skip_layer_norm_fusion_no_fusion_sln_has_5_inputs() {
    const OPSET: i64 = 17;
    let mut b = Builder::named("bias_skip_layer_norm");
    b.input("input", ty(DataType::F32, &[2, 4, 4]));
    b.input("skip", ty(DataType::F32, &[2, 4, 4]));
    b.f32_weight("gamma", &[4], &[1.0; 4]);
    b.f32_weight("beta", &[4], &[0.0; 4]);
    b.f32_weight("bias", &[4], &BIAS);
    let contrib_domain = teseladb_names::ONNX_DOMAIN_CONTRIB;
    let inputs = ["input", "skip", "gamma", "beta", "bias"];
    b.node_in(contrib_domain, 1, "sln", "SkipLayerNormalization", &inputs, &["sln_out"]);
    b.output("sln_out");
    let g = run_bias(infer(b, OPSET));
    assert_eq!(count(&g, &contrib("SkipLayerNormalization")), 1);
    assert!(g.nodes.iter().all(|n| n.op_type != "SkipLayerNormalization" || n.inputs.len() == 5));
}

#[test]
fn bias_skip_layer_norm_fusion_no_fusion_add_has_multiple_consumers() {
    let g = run_bias(bias_skip_layer_norm(BiasAdd::Input0, &[4], &BIAS, true, false));
    check_bias_not_fused(&g);
}

#[test]
fn bias_skip_layer_norm_fusion_downstream_consumer_preserved() {
    let g = run_bias(bias_skip_layer_norm(BiasAdd::Input0, &[4], &BIAS, false, true));
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, &contrib("SkipLayerNormalization")), 1);
    assert_eq!(count(&g, "Identity"), 1);
    let identity = g.nodes.iter().find(|n| n.op_type == "Identity").expect("the Identity");
    assert_eq!(identity.inputs.len(), 1);
    let writer = producer(&g, identity.inputs[0]).expect("the fused node writes the input");
    assert_eq!(writer.op_type, "SkipLayerNormalization");
    assert_eq!(writer.inputs.len(), 5);
}
