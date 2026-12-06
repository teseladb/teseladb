// Origin: f6d7f028bd436fbf85bc538c14d0352f48a7550659099647b0f93b473d00b905
//! The original's layer normalization cases that build their graph (026 T289, FR-126, FR-128). Half precision is built
//! in single precision, which the importer turns half precision into. The original's case with a `Cast` before each
//! root mean square subgraph assigns the nodes to its GPU device, which this executor does not have: its CPU half is
//! `simplified_layer_norm_with_casts_fusion_test`. The case of the optimization loop runs a session and belongs to the
//! optimization pipeline (T296).

use super::*;

/// The opset of the original's built root mean square cases.
const SIMPLIFIED_OPSET: i64 = 17;
/// The epsilon of a normalization whose `Add` has no constant one of one element.
const DEFAULT_EPSILON: f32 = 1e-5;

fn op(
    b: &mut Builder,
    opset: i64,
    name: &str,
    op: &str,
    inputs: &[&str],
    outputs: &[&str],
) -> usize {
    b.node_in("", opset, name, op, inputs, outputs)
}

fn to_float(b: &mut Builder, node: usize) {
    b.attribute(node, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
}

/// The original's root mean square subgraph `Pow -> ReduceMean -> Add -> Sqrt -> Div -> Mul` on `input`, its node
/// names and values suffixed with `tag`.
fn simplified_subgraph(
    b: &mut Builder,
    tag: &str,
    input: &str,
    exponent: &str,
    epsilon_first: bool,
) {
    let v = |n: &str| format!("{n}_{tag}");
    let (pow, mean, add, sqrt, div, out) =
        (v("pow_out"), v("mean_out"), v("add_out"), v("sqrt_out"), v("div_out"), v("output"));
    op(b, SIMPLIFIED_OPSET, &v("pow"), "Pow", &[input, exponent], &[&pow]);
    let rm = op(b, SIMPLIFIED_OPSET, &v("reduce_mean"), "ReduceMean", &[&pow], &[&mean]);
    b.attribute(rm, "axes", AttrValue::Ints(vec![-1]));
    let add_inputs: [&str; 2] = if epsilon_first { ["epsilon", &mean] } else { [&mean, "epsilon"] };
    op(b, SIMPLIFIED_OPSET, &v("add"), "Add", &add_inputs, &[&add]);
    op(b, SIMPLIFIED_OPSET, &v("sqrt"), "Sqrt", &[&add], &[&sqrt]);
    op(b, SIMPLIFIED_OPSET, &v("div"), "Div", &[input, &sqrt], &[&div]);
    op(b, SIMPLIFIED_OPSET, &v("mul"), "Mul", &[&div, "scale"], &[&out]);
    b.output(&out);
}

/// A root mean square graph of input `[2, 4]`, scale of ones and the given epsilon.
fn simplified_graph(epsilon: f32) -> Builder {
    let mut b = Builder::named("simplified_layer_norm");
    b.input("input", ty(DataType::F32, &[2, 4]));
    b.f32_weight("epsilon", &[], &[epsilon]);
    b.f32_weight("scale", &[4], &[1.0; 4]);
    b
}

fn run_simplified(b: Builder) -> Graph {
    let (mut g, mut w) = infer(b, SIMPLIFIED_OPSET);
    run_levels(&mut g, &mut w, &[&[&SimplifiedLayerNormFusion]]);
    g
}

/// The epsilon attribute of every node of `op_type`.
fn epsilons(graph: &Graph, op_type: &str) -> Vec<f32> {
    graph
        .nodes
        .iter()
        .filter(|n| n.op_type == op_type)
        .map(|n| match n.attribute("epsilon").map(|a| &a.value) {
            Some(AttrValue::Float(e)) => *e,
            other => panic!("the epsilon of {op_type}: {other:?}"),
        })
        .collect()
}

#[test]
fn simplified_layer_norm_fusion_shared_cast_pow_exponent() {
    let mut b = Builder::named("simplified_layer_norm");
    b.f32_weight("pow_exponent_half", &[], &[2.0]);
    let cast =
        op(&mut b, SIMPLIFIED_OPSET, "cast", "Cast", &["pow_exponent_half"], &["pow_exponent"]);
    to_float(&mut b, cast);
    b.f32_weight("epsilon", &[], &[1e-5]);
    b.f32_weight("scale", &[4], &[1.0; 4]);
    for tag in ["a", "b"] {
        let input = format!("input_{tag}");
        b.input(&input, ty(DataType::F32, &[2, 4]));
        simplified_subgraph(&mut b, tag, &input, "pow_exponent", false);
    }
    let (mut g, mut w) = infer(b, SIMPLIFIED_OPSET);
    assert_eq!(count(&g, "Cast"), 1);
    assert_eq!(count(&g, "Pow"), 2);
    run_levels(&mut g, &mut w, &[&[&SimplifiedLayerNormFusion]]);
    assert_eq!(count(&g, "SimplifiedLayerNormalization"), 2);
    for op in ["Cast", "Pow", "ReduceMean", "Add", "Sqrt", "Div", "Mul"] {
        assert_eq!(count(&g, op), 0, "{op}");
    }
}

#[test]
fn simplified_layer_norm_fusion_add_epsilon_input0() {
    let mut b = simplified_graph(1e-4);
    b.f32_weight("pow_exponent", &[], &[2.0]);
    simplified_subgraph(&mut b, "a", "input", "pow_exponent", true);
    let g = run_simplified(b);
    assert_eq!(count(&g, "SimplifiedLayerNormalization"), 1);
    assert_eq!(epsilons(&g, "SimplifiedLayerNormalization"), [1e-4]);
}

#[test]
fn simplified_layer_norm_fusion_allows_integer_pow_exponent_two() {
    let exponents: [(DataType, Vec<u8>); 4] = [
        (DataType::I8, 2i8.to_le_bytes().to_vec()),
        (DataType::U8, 2u8.to_le_bytes().to_vec()),
        (DataType::I32, 2i32.to_le_bytes().to_vec()),
        (DataType::I64, 2i64.to_le_bytes().to_vec()),
    ];
    for (dtype, data) in exponents {
        let mut b = simplified_graph(1e-5);
        b.weight("pow_exponent", dtype, &[], data);
        simplified_subgraph(&mut b, "a", "input", "pow_exponent", false);
        let g = run_simplified(b);
        assert_eq!(count(&g, "SimplifiedLayerNormalization"), 1, "{dtype:?}");
        assert_eq!(count(&g, "Pow"), 0, "{dtype:?}");
    }
}

#[test]
fn simplified_layer_norm_fusion_requires_pow_exponent_two() {
    for has_cast_exponent in [false, true] {
        let mut b = simplified_graph(1e-5);
        if has_cast_exponent {
            b.f32_weight("pow_exponent_half", &[], &[3.0]);
            let cast = op(
                &mut b,
                SIMPLIFIED_OPSET,
                "cast",
                "Cast",
                &["pow_exponent_half"],
                &["pow_exponent"],
            );
            to_float(&mut b, cast);
        } else {
            b.f32_weight("pow_exponent", &[], &[3.0]);
        }
        simplified_subgraph(&mut b, "a", "input", "pow_exponent", false);
        let g = run_simplified(b);
        assert_eq!(count(&g, "SimplifiedLayerNormalization"), 0, "{has_cast_exponent}");
        assert_eq!(count(&g, "Pow"), 1, "{has_cast_exponent}");
    }
}

/// The original's `fusion/simplified_layer_norm_with_casts.onnx`, built here because the graph names the original's
/// own domain: a `Cast` of the input before the subgraph and one between the `Div` and the `Mul`.
#[test]
fn simplified_layer_norm_with_casts_fusion_test() {
    const OPSET: i64 = 12;
    let mut b = Builder::named("simplified_layer_norm_with_casts");
    b.input("A", ty(DataType::F32, &[16, 32, 4]));
    b.f32_weight("pow_in_2", &[], &[2.0]);
    b.f32_weight("const_e12", &[], &[1e-12]);
    b.f32_weight("gamma", &[4], &[1.0, 2.0, 3.0, 4.0]);
    // The nodes in topological order: the file lists the casts last.
    let cast_a = op(&mut b, OPSET, "cast A", "Cast", &["A"], &["cast_A"]);
    to_float(&mut b, cast_a);
    op(&mut b, OPSET, "pow", "Pow", &["cast_A", "pow_in_2"], &["pow_out"]);
    let rm = op(&mut b, OPSET, "reduce", "ReduceMean", &["pow_out"], &["rd2_out"]);
    b.attribute(rm, "axes", AttrValue::Ints(vec![-1]));
    b.attribute(rm, "keepdims", AttrValue::Int(1));
    op(&mut b, OPSET, "add", "Add", &["rd2_out", "const_e12"], &["add1_out"]);
    op(&mut b, OPSET, "sqrt", "Sqrt", &["add1_out"], &["sqrt_out"]);
    op(&mut b, OPSET, "div", "Div", &["cast_A", "sqrt_out"], &["div_out"]);
    let cast_2 = op(&mut b, OPSET, "cast_2", "Cast", &["div_out"], &["cast_div_out"]);
    to_float(&mut b, cast_2);
    op(&mut b, OPSET, "mul", "Mul", &["gamma", "cast_div_out"], &["C"]);
    b.output("C");
    let (mut g, mut w) = infer(b, OPSET);
    run_levels(&mut g, &mut w, &[&[&SimplifiedLayerNormFusion]]);
    assert_eq!(count(&g, "SimplifiedLayerNormalization"), 0);
}

#[test]
fn layer_norm_fusion_current_opset_test() {
    const HIDDEN_SIZE: usize = 64;
    let opset = MAX_STANDARD_OPSET;
    let mut b = Builder::named("layer_norm");
    b.input("input", ty(DataType::F32, &[2, 3, HIDDEN_SIZE]));
    // The original draws gamma and beta at random in [-1, 1] and [-0.5, 0.5]: the fusion does not read them.
    let steps = (0..HIDDEN_SIZE).map(|i| f32::from(u8::try_from(i).expect("a step")) / 64.0);
    let gamma: Vec<f32> = steps.clone().map(|s| s * 2.0 - 1.0).collect();
    let beta: Vec<f32> = steps.map(|s| s - 0.5).collect();
    b.f32_weight("gamma", &[HIDDEN_SIZE], &gamma);
    b.f32_weight("beta", &[HIDDEN_SIZE], &beta);
    b.f32_weight("two", &[], &[2.0]);
    b.f32_weight("eps", &[], &[1e-5]);
    b.weight("axes", DataType::I64, &[1], (-1i64).to_le_bytes().to_vec());
    op(&mut b, opset, "mean1", "ReduceMean", &["input", "axes"], &["mean1_out"]);
    op(&mut b, opset, "sub", "Sub", &["input", "mean1_out"], &["sub_out"]);
    op(&mut b, opset, "pow", "Pow", &["sub_out", "two"], &["pow_out"]);
    op(&mut b, opset, "mean2", "ReduceMean", &["pow_out", "axes"], &["mean2_out"]);
    op(&mut b, opset, "add_eps", "Add", &["mean2_out", "eps"], &["add_eps_out"]);
    op(&mut b, opset, "sqrt", "Sqrt", &["add_eps_out"], &["sqrt_out"]);
    op(&mut b, opset, "div", "Div", &["sub_out", "sqrt_out"], &["div_out"]);
    op(&mut b, opset, "mul", "Mul", &["div_out", "gamma"], &["mul_out"]);
    op(&mut b, opset, "add_beta", "Add", &["mul_out", "beta"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, opset);
    run_levels(&mut g, &mut w, &[&[&LayerNormFusion::new(Level::L1)]]);
    assert_eq!(count(&g, "LayerNormalization"), 1, "the fusion at opset {opset}");
    for op in ["ReduceMean", "Sub", "Pow", "Sqrt", "Div"] {
        assert_eq!(count(&g, op), 0, "{op} at opset {opset}");
    }
}

/// The original's `LayerNormFusionZeroNormalizedDimension`: a normalized dimension of zero is not fused, a symbolic
/// one is.
#[test]
fn layer_norm_fusion_zero_normalized_dimension() {
    for opset in [10, 17, 18] {
        for axis in [-1i64, 1] {
            for shape in
                [[Some(1), Some(0)], [Some(0), Some(4)], [Some(2), Some(4)], [Some(2), None]]
            {
                let hidden = shape[1].unwrap_or(4);
                let dims = shape
                    .iter()
                    .map(|d| d.map_or(Dim::Param("hidden".into()), Dim::Value))
                    .collect();
                let mut b = Builder::named("layer_norm_zero");
                b.input(
                    "input",
                    ValueType {
                        dtype: DataType::F32,
                        shape: Some(SymbolicShape::new(dims).expect("a shape")),
                    },
                );
                b.f32_weight("scale", &[hidden], &vec![1.0; hidden]);
                b.f32_weight("bias", &[hidden], &vec![0.0; hidden]);
                b.f32_weight("two", &[], &[2.0]);
                b.f32_weight("epsilon", &[], &[1e-5]);
                b.weight("axes", DataType::I64, &[1], axis.to_le_bytes().to_vec());
                let reduce_mean = |b: &mut Builder, name: &str, input: &str, output: &str| {
                    if opset >= 18 {
                        op(b, opset, name, "ReduceMean", &[input, "axes"], &[output]);
                    } else {
                        let rm = op(b, opset, name, "ReduceMean", &[input], &[output]);
                        b.attribute(rm, "axes", AttrValue::Ints(vec![axis]));
                    }
                };
                reduce_mean(&mut b, "mean", "input", "mean_out");
                op(&mut b, opset, "sub", "Sub", &["input", "mean_out"], &["centered"]);
                op(&mut b, opset, "pow", "Pow", &["centered", "two"], &["squared"]);
                reduce_mean(&mut b, "variance", "squared", "variance_out");
                op(
                    &mut b,
                    opset,
                    "add_eps",
                    "Add",
                    &["variance_out", "epsilon"],
                    &["variance_eps"],
                );
                op(&mut b, opset, "sqrt", "Sqrt", &["variance_eps"], &["stddev"]);
                op(&mut b, opset, "div", "Div", &["centered", "stddev"], &["normalized"]);
                op(&mut b, opset, "mul", "Mul", &["scale", "normalized"], &["scaled"]);
                op(&mut b, opset, "add", "Add", &["scaled", "bias"], &["output"]);
                b.output("output");
                let (mut g, mut w) = infer(b, opset);
                let level = if opset >= 17 { Level::L1 } else { Level::L2 };
                run_levels(&mut g, &mut w, &[&[&LayerNormFusion::new(level)]]);
                let fused = shape[1] != Some(0);
                let case = format!("opset {opset} axis {axis} shape {shape:?}");
                assert_eq!(count(&g, "LayerNormalization"), usize::from(fused), "{case}");
                assert_eq!(count(&g, "ReduceMean"), if fused { 0 } else { 2 }, "{case}");
            }
        }
    }
}

/// The original's zero-element-epsilon graphs: an input of no known shape, an epsilon of no element, the exponent,
/// and a scale of four ones.
fn zero_element_epsilon_graph(name: &str) -> Builder {
    let mut b = Builder::named(name);
    b.input("X", ValueType { dtype: DataType::F32, shape: None });
    b.weight("epsilon", DataType::F32, &[0], Vec::new());
    b.f32_weight("pow_exp", &[], &[2.0]);
    b.f32_weight("scale", &[4], &[1.0; 4]);
    b
}

fn reduce_mean_keepdims(b: &mut Builder, name: &str, input: &str, output: &str) {
    let rm = op(b, SIMPLIFIED_OPSET, name, "ReduceMean", &[input], &[output]);
    b.attribute(rm, "axes", AttrValue::Ints(vec![-1]));
    b.attribute(rm, "keepdims", AttrValue::Int(1));
}

#[test]
fn layer_norm_fusion_zero_element_epsilon() {
    let mut b = zero_element_epsilon_graph("LayerNormFusion_ZeroElem");
    b.f32_weight("bias", &[4], &[0.0; 4]);
    reduce_mean_keepdims(&mut b, "rm1", "X", "rm1_out");
    op(&mut b, SIMPLIFIED_OPSET, "sub", "Sub", &["X", "rm1_out"], &["sub_out"]);
    op(&mut b, SIMPLIFIED_OPSET, "pow", "Pow", &["sub_out", "pow_exp"], &["pow_out"]);
    reduce_mean_keepdims(&mut b, "rm2", "pow_out", "rm2_out");
    op(&mut b, SIMPLIFIED_OPSET, "add_eps", "Add", &["rm2_out", "epsilon"], &["add_eps_out"]);
    op(&mut b, SIMPLIFIED_OPSET, "sqrt", "Sqrt", &["add_eps_out"], &["sqrt_out"]);
    op(&mut b, SIMPLIFIED_OPSET, "div", "Div", &["sub_out", "sqrt_out"], &["div_out"]);
    op(&mut b, SIMPLIFIED_OPSET, "mul", "Mul", &["div_out", "scale"], &["mul_out"]);
    op(&mut b, SIMPLIFIED_OPSET, "add", "Add", &["mul_out", "bias"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, SIMPLIFIED_OPSET);
    run_levels(&mut g, &mut w, &[&[&LayerNormFusion::new(Level::L1)]]);
    assert_eq!(count(&g, "LayerNormalization"), 1);
    for op in ["ReduceMean", "Sub", "Pow", "Sqrt", "Div", "Mul"] {
        assert_eq!(count(&g, op), 0, "{op}");
    }
    assert_eq!(epsilons(&g, "LayerNormalization"), [DEFAULT_EPSILON]);
}

#[test]
fn simplified_layer_norm_fusion_zero_element_epsilon() {
    let mut b = zero_element_epsilon_graph("SimplifiedLayerNormFusion_ZeroElem");
    op(&mut b, SIMPLIFIED_OPSET, "pow", "Pow", &["X", "pow_exp"], &["pow_out"]);
    reduce_mean_keepdims(&mut b, "rm", "pow_out", "rm_out");
    op(&mut b, SIMPLIFIED_OPSET, "add_eps", "Add", &["rm_out", "epsilon"], &["add_eps_out"]);
    op(&mut b, SIMPLIFIED_OPSET, "sqrt", "Sqrt", &["add_eps_out"], &["sqrt_out"]);
    op(&mut b, SIMPLIFIED_OPSET, "div", "Div", &["X", "sqrt_out"], &["div_out"]);
    op(&mut b, SIMPLIFIED_OPSET, "mul", "Mul", &["div_out", "scale"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, SIMPLIFIED_OPSET);
    run_levels(&mut g, &mut w, &[&[&SimplifiedLayerNormFusion]]);
    assert_eq!(count(&g, "SimplifiedLayerNormalization"), 1);
    for op in ["Pow", "ReduceMean", "Sqrt", "Div", "Mul"] {
        assert_eq!(count(&g, op), 0, "{op}");
    }
    assert_eq!(epsilons(&g, "SimplifiedLayerNormalization"), [DEFAULT_EPSILON]);
}
