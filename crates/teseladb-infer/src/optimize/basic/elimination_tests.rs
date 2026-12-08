// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
// Origin: a408383f7da0a84ad99073d3121698e263df48a660a32d65eee0518be911d601
//! The original's tests of the elimination optimizers (026 T283, FR-126, FR-128), with its graphs of
//! `test/testdata/transform` where it reads one, and its built graphs where it builds them. The original also runs
//! a built graph before and after the optimizer and compares the results; that comparison is the optimization
//! pipeline's (T296), which has the operator kernels: here each case checks the graph the optimizer leaves.

use super::elimination::{
    CastChainElimination, CastElimination, CommonSubexpressionElimination, ConstantSharing,
    EliminateDropout, EliminateIdentity, EliminateSlice, ExpandElimination, NoopElimination,
    PreShapeNodeElimination, UnsqueezeElimination,
};
use crate::model::check::{GraphLimits, check_model};
use std::borrow::Cow;

use crate::model::{AttrValue, Graph, Model, Node, Opset, Weight, from_onnx, load};
use crate::onnx::{self, ElemType, Limits, NoExternalFiles};
use crate::optimize::graph_edit::weight_f64s;
use crate::optimize::rule::{
    GraphTransformer, RewriteRule, RuleBasedTransformer, apply_transformers,
};
use crate::optimize::tests::{Builder, ty};
use crate::shape::infer_model;
use crate::tensor::{DataType, Dim};

/// The steps of the original's transformer manager in these tests.
const STEPS: usize = 5;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// A graph of the original's test data, loaded and with its types inferred, as the original's `Model::Load`.
pub(super) fn load_graph(bytes: &'static [u8]) -> (Graph, Vec<Weight<'static>>) {
    let loaded = load(bytes, &Limits::default(), &NoExternalFiles).expect("the model loads");
    let model = infer_model(&loaded.model, &loaded.weights).expect("the types are inferred");
    (model.graph, loaded.weights)
}

/// A graph of the original's test data with the types the file declares: the file declares a shape that its node
/// does not give, which the original's inference lets through with a warning and the executor's refuses.
pub(super) fn load_declared(bytes: &'static [u8]) -> (Graph, Vec<Weight<'static>>) {
    let loaded = load(bytes, &Limits::default(), &NoExternalFiles).expect("the model loads");
    (loaded.model.graph, loaded.weights)
}

/// The element of half precision of `bits` in single precision.
fn half_to_f32(bits: u16) -> f32 {
    let negative = bits >> 15 == 1;
    let exponent = (bits >> 10) & 0x1f;
    let mantissa = u32::from(bits & 0x3ff);
    let magnitude = match exponent {
        0 => f32::from(u16::try_from(mantissa).unwrap_or(0)) * 2f32.powi(-24),
        0x1f => f32::from_bits(0x7f80_0000 | (mantissa << 13)),
        _ => f32::from_bits(((u32::from(exponent) + 112) << 23) | (mantissa << 13)),
    };
    if negative { -magnitude } else { magnitude }
}

const FLOAT16_CODE: i64 = 10;

fn single_tensor(t: &mut onnx::TensorProto<'_>) {
    if t.elem == ElemType::Float16 {
        let data = t
            .data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| half_to_f32(u16::from_le_bytes(*c)).to_le_bytes())
            .collect();
        t.data = Cow::Owned(data);
        t.elem = ElemType::Tensor(DataType::F32);
    }
}

fn single_types(values: &mut [onnx::ValueInfo<'_>]) {
    for v in values {
        if let Some(t) = v.ty.as_mut()
            && t.elem == ElemType::Float16
        {
            t.elem = ElemType::Tensor(DataType::F32);
        }
    }
}

/// The graph with its half precision turned into single precision, as the importer does before it optimizes.
fn single_precision(g: &mut onnx::Graph<'_>) {
    single_types(&mut g.inputs);
    single_types(&mut g.outputs);
    single_types(&mut g.value_info);
    g.initializers.iter_mut().for_each(single_tensor);
    for node in &mut g.nodes {
        let cast = node.op_type == "Cast";
        for a in &mut node.attributes {
            match a.value.as_mut() {
                Some(onnx::AttributeValue::Tensor(t)) => single_tensor(t),
                Some(onnx::AttributeValue::Int(to))
                    if cast && a.name == "to" && *to == FLOAT16_CODE =>
                {
                    *to = i64::from(DataType::F32.format_code());
                }
                Some(onnx::AttributeValue::Graph(sub)) => single_precision(sub),
                _ => {}
            }
        }
    }
}

/// A graph of the original's test data of half precision, in single precision and with its types inferred.
pub(super) fn load_single(bytes: &'static [u8]) -> (Graph, Vec<Weight<'static>>) {
    let mut model =
        onnx::read_model(bytes, &Limits::default(), &NoExternalFiles).expect("the model reads");
    single_precision(&mut model.graph);
    let loaded = from_onnx(model).expect("the model loads");
    let model = infer_model(&loaded.model, &loaded.weights).expect("the types are inferred");
    (model.graph, loaded.weights)
}

/// A built graph with its types inferred for the standard opset `opset`.
pub(super) fn infer(b: Builder, opset: i64) -> (Graph, Vec<Weight<'static>>) {
    let model = Model {
        opsets: vec![Opset { domain: String::new(), version: opset }],
        graph: b.graph,
        functions: Vec::new(),
    };
    let model = infer_model(&model, &b.weights).expect("the types are inferred");
    (model.graph, b.weights)
}

/// How many nodes of an operator the graph has, those of its subgraphs included, as the original's
/// `CountOpsInGraph`.
pub(super) fn count(graph: &Graph, op: &str) -> usize {
    graph
        .nodes
        .iter()
        .map(|n| usize::from(n.op_type == op) + n.subgraphs().map(|g| count(g, op)).sum::<usize>())
        .sum()
}

fn rules(rule: Box<dyn RewriteRule>) -> RuleBasedTransformer {
    let mut t = RuleBasedTransformer::new("RuleTransformer1");
    t.register(rule);
    t
}

fn run(transformers: &[&dyn GraphTransformer], graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    // Every copy of the graph with one change ([`crate::optimize::mutation_tests`]) is rewritten, or refused with an
    // error, into a graph that still passes its checks.
    crate::optimize::mutation_tests::sweep_mutations(graph, weights, &|g, w| {
        let _refused = apply_transformers(transformers, g, w, STEPS);
    });
    apply_transformers(transformers, graph, weights, STEPS).expect("the transformers apply");
    let model = Model { opsets: Vec::new(), graph: graph.clone(), functions: Vec::new() };
    check_model(&model, weights.len(), &GraphLimits::default())
        .expect("the graph passes its checks");
}

fn run_rule(rule: Box<dyn RewriteRule>, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    run(&[&rules(rule)], graph, weights);
}

pub(super) fn value_name(graph: &Graph, id: Option<u32>) -> &str {
    graph.value(id.expect("a value")).map_or("", |v| v.name.as_str())
}

#[test]
fn identity_elimination() {
    let (mut g, mut w) = load_graph(graph_file!("abs-id-max"));
    assert_eq!(count(&g, "Identity"), 1);
    run_rule(Box::new(EliminateIdentity), &mut g, &mut w);
    assert_eq!(count(&g, "Identity"), 0);
}

#[test]
fn identity_elimination_with_graph_output() {
    let (mut g, mut w) = load_graph(graph_file!("abs-id"));
    assert_eq!(count(&g, "Identity"), 1);
    run_rule(Box::new(EliminateIdentity), &mut g, &mut w);
    assert_eq!(count(&g, "Identity"), 0);
}

#[test]
fn identity_with_shared_node_arg_not_eliminated() {
    let (mut g, mut w) = load_graph(graph_file!("id-elim"));
    assert_eq!(count(&g, "Identity"), 2);
    assert_eq!(count(&g, "Add"), 2);
    let cse = CommonSubexpressionElimination;
    let identity = rules(Box::new(EliminateIdentity));
    run(&[&cse, &identity], &mut g, &mut w);
    // After the common subexpression elimination one Add feeds both Identity nodes from the same output; they stay.
    assert_eq!(count(&g, "Identity"), 2);
    assert_eq!(count(&g, "Add"), 1);
}

#[test]
fn identity_input_is_graph_output_not_eliminated() {
    let (mut g, mut w) = load_declared(graph_file!("scan9_sum"));
    assert_eq!(count(&g, "Identity"), 1);
    run_rule(Box::new(EliminateIdentity), &mut g, &mut w);
    // The input of the Identity in the subgraph is also a graph output.
    assert_eq!(count(&g, "Identity"), 1);
}

#[test]
fn noop_elimination() {
    let (mut g, mut w) = load_single(graph_file!("noop-add"));
    assert_eq!(count(&g, "Add"), 5);
    run_rule(Box::new(NoopElimination), &mut g, &mut w);
    // Three Adds of a scalar or one-element zero go; the one whose weight has more dimensions than the other input
    // and the one of a weight of no element stay.
    assert_eq!(count(&g, "Add"), 2);
}

/// A case of the original's built graphs of the no-op elimination: MatMul of two inputs, then `op` with a weight, then
/// an Identity (or a graph output).
struct NoopCase {
    dtype: DataType,
    dims: &'static [usize],
    value: f64,
    op: &'static str,
    weight_first: bool,
    graph_output: bool,
    removed: bool,
}

fn element_bytes(dtype: DataType, value: f64) -> Vec<u8> {
    match dtype {
        DataType::F32 => (value as f32).to_le_bytes().to_vec(),
        DataType::F64 => value.to_le_bytes().to_vec(),
        DataType::I32 => (value as i32).to_le_bytes().to_vec(),
        DataType::I64 => (value as i64).to_le_bytes().to_vec(),
        other => panic!("no case of {other:?}"),
    }
}

fn noop_case(case: &NoopCase) {
    let mut b = Builder::named("noop");
    b.input("input1", ty(case.dtype, &[2, 3, 3, 3]));
    b.input("input2", ty(case.dtype, &[3, 3]));
    let size: usize = case.dims.iter().product();
    let data = (0..size).flat_map(|_| element_bytes(case.dtype, case.value)).collect();
    b.weight("init", case.dtype, case.dims, data);
    b.node("matmul", "MatMul", &["input1", "input2"], &["matmul_out"]);
    let inputs: [&str; 2] =
        if case.weight_first { ["init", "matmul_out"] } else { ["matmul_out", "init"] };
    b.node("op", case.op, &inputs, &["op_out"]);
    if case.graph_output {
        b.output("op_out");
    } else {
        b.node("identity", "Identity", &["op_out"], &["identity_out"]);
        b.output("identity_out");
    }
    let (mut g, mut w) = infer(b, 13);
    run_rule(Box::new(NoopElimination), &mut g, &mut w);
    let left: usize = ["Add", "Sub", "Mul", "Div"].iter().map(|op| count(&g, op)).sum();
    assert_eq!(left, usize::from(!case.removed), "{} of {:?} {:?}", case.op, case.dtype, case.dims);
}

#[test]
fn noop_elimination_built_graphs() {
    // The original's half-precision cases run in single precision: the importer turns half precision into it.
    let cases = [
        NoopCase {
            dtype: DataType::F32,
            dims: &[],
            value: 0.0,
            op: "Add",
            weight_first: false,
            graph_output: false,
            removed: true,
        },
        NoopCase {
            dtype: DataType::F32,
            dims: &[1],
            value: 0.0,
            op: "Add",
            weight_first: true,
            graph_output: false,
            removed: true,
        },
        NoopCase {
            dtype: DataType::F64,
            dims: &[1, 1],
            value: 0.0,
            op: "Sub",
            weight_first: false,
            graph_output: false,
            removed: true,
        },
        NoopCase {
            dtype: DataType::I32,
            dims: &[1, 1, 1],
            value: 1.0,
            op: "Mul",
            weight_first: false,
            graph_output: false,
            removed: true,
        },
        NoopCase {
            dtype: DataType::I64,
            dims: &[1, 1, 1, 1],
            value: 1.0,
            op: "Mul",
            weight_first: true,
            graph_output: false,
            removed: true,
        },
        NoopCase {
            dtype: DataType::F32,
            dims: &[],
            value: 1.0,
            op: "Div",
            weight_first: false,
            graph_output: false,
            removed: true,
        },
        // x+1.
        NoopCase {
            dtype: DataType::F32,
            dims: &[],
            value: 1.0,
            op: "Add",
            weight_first: false,
            graph_output: false,
            removed: false,
        },
        // The weight has more dimensions.
        NoopCase {
            dtype: DataType::F32,
            dims: &[1, 1, 1, 1, 1],
            value: 0.0,
            op: "Add",
            weight_first: true,
            graph_output: false,
            removed: false,
        },
        // 0-x.
        NoopCase {
            dtype: DataType::F64,
            dims: &[1, 1],
            value: 0.0,
            op: "Sub",
            weight_first: true,
            graph_output: false,
            removed: false,
        },
        // x-1.
        NoopCase {
            dtype: DataType::F64,
            dims: &[1, 1],
            value: 1.0,
            op: "Sub",
            weight_first: false,
            graph_output: false,
            removed: false,
        },
        // 0*x.
        NoopCase {
            dtype: DataType::I32,
            dims: &[1, 1, 1],
            value: 0.0,
            op: "Mul",
            weight_first: true,
            graph_output: false,
            removed: false,
        },
        // The output is a graph output.
        NoopCase {
            dtype: DataType::I64,
            dims: &[1, 1, 1, 1],
            value: 1.0,
            op: "Mul",
            weight_first: true,
            graph_output: true,
            removed: false,
        },
        // 1/x.
        NoopCase {
            dtype: DataType::F32,
            dims: &[],
            value: 1.0,
            op: "Div",
            weight_first: true,
            graph_output: false,
            removed: false,
        },
    ];
    for case in &cases {
        noop_case(case);
    }
}

fn zero_element_add(internal: bool) {
    let mut b = Builder::named("zero_element");
    b.input("X", ty(DataType::F32, &[0]));
    b.weight("zero_init", DataType::F32, &[0], Vec::new());
    let x = if internal {
        b.node("producer", "Identity", &["X"], &["id_out"]);
        "id_out"
    } else {
        "X"
    };
    b.node("add", "Add", &[x, "zero_init"], &["add_out"]);
    if internal {
        b.node("consumer", "Identity", &["add_out"], &["Y"]);
        b.output("Y");
    } else {
        b.output("add_out");
    }
    let (mut g, mut w) = infer(b, 13);
    run_rule(Box::new(NoopElimination), &mut g, &mut w);
    // A weight of no element is not a proven identity.
    assert_eq!(count(&g, "Add"), 1);
}

#[test]
fn noop_elimination_zero_element_initializer() {
    zero_element_add(false);
}

#[test]
fn noop_elimination_zero_element_initializer_internal_node() {
    zero_element_add(true);
}

#[test]
fn dropout_elimination() {
    let (mut g, mut w) = load_graph(graph_file!("dropout"));
    assert_eq!(count(&g, "Identity"), 5);
    assert_eq!(count(&g, "Dropout"), 6);
    run_rule(Box::new(EliminateDropout), &mut g, &mut w);
    // d1 stays because an Identity reads its mask; d6 because its mask is a graph output.
    assert_eq!(count(&g, "Identity"), 5);
    assert_eq!(count(&g, "Dropout"), 2);
}

#[test]
fn slice_elimination() {
    for bytes in [&graph_file!("slice-v1-elim")[..], &graph_file!("slice-v11-elim")[..]] {
        let (mut g, mut w) = load_graph(bytes);
        let initial = count(&g, "Slice");
        run_rule(Box::new(EliminateSlice), &mut g, &mut w);
        // Only one Slice is redundant.
        assert_eq!(count(&g, "Slice"), initial - 1);
    }
}

/// A case of the original's unsqueeze elimination: Unsqueeze of opset 12 with `axes` on a weight, then an Identity.
fn unsqueeze_case(dtype: DataType, dims: &[usize], axes: &[i64], expected: Option<&[usize]>) {
    let mut b = Builder::named("unsqueeze");
    let size: usize = dims.iter().product();
    let data = (0..size)
        .flat_map(|i| element_bytes(dtype, f64::from(u32::try_from(i).expect("small"))))
        .collect();
    b.weight("init", dtype, dims, data);
    let node = b.node_in("", 12, "unsqueeze", "Unsqueeze", &["init"], &["unsqueeze_out"]);
    b.attribute(node, "axes", AttrValue::Ints(axes.to_vec()));
    b.node_in("", 12, "identity", "Identity", &["unsqueeze_out"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, 12);
    assert_eq!(count(&g, "Unsqueeze"), 1);
    run_rule(Box::new(UnsqueezeElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Unsqueeze"), usize::from(expected.is_none()));
    if let Some(shape) = expected {
        let identity = g.nodes.iter().find(|n| n.op_type == "Identity").expect("the Identity");
        let input = g.value(identity.inputs[0].expect("an input")).expect("a value");
        let dims: Vec<Dim> = shape.iter().map(|&d| Dim::Value(d)).collect();
        let got = input.ty.as_ref().and_then(|t| t.shape.as_ref()).expect("a shape");
        assert_eq!(got.dims(), dims.as_slice(), "axes {axes:?}");
        let tensor =
            g.initializers.iter().find(|i| Some(i.value) == identity.inputs[0]).expect("a weight");
        assert_eq!(w[tensor.tensor as usize].dims, shape);
    }
}

#[test]
fn unsqueeze_elimination_basic_constant_input() {
    unsqueeze_case(DataType::F32, &[2, 3], &[0], Some(&[1, 2, 3]));
}

#[test]
fn unsqueeze_elimination_multiple_axes() {
    unsqueeze_case(DataType::F32, &[4], &[0, 2], Some(&[1, 4, 1]));
}

#[test]
fn unsqueeze_elimination_negative_axis() {
    unsqueeze_case(DataType::F32, &[2, 3], &[-1], Some(&[2, 3, 1]));
}

#[test]
fn unsqueeze_elimination_scalar_input() {
    unsqueeze_case(DataType::F32, &[], &[0, 1], Some(&[1, 1]));
}

#[test]
fn unsqueeze_elimination_axis_boundary_values() {
    unsqueeze_case(DataType::F32, &[2], &[-3, 2], Some(&[1, 2, 1]));
}

#[test]
fn unsqueeze_elimination_int32_initializer() {
    unsqueeze_case(DataType::I32, &[2, 2], &[1], Some(&[2, 1, 2]));
}

#[test]
fn unsqueeze_elimination_all_negative_axes() {
    unsqueeze_case(DataType::F32, &[2], &[-1, -3], Some(&[1, 2, 1]));
}

#[test]
fn unsqueeze_elimination_many_axes() {
    unsqueeze_case(DataType::F32, &[2], &[0, 2, 3], Some(&[1, 2, 1, 1]));
}

#[test]
fn unsqueeze_elimination_non_constant_input_not_eliminated() {
    let mut b = Builder::named("unsqueeze");
    b.input("input", ty(DataType::F32, &[2, 3]));
    let node = b.node_in("", 12, "unsqueeze", "Unsqueeze", &["input"], &["unsqueeze_out"]);
    b.attribute(node, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 12, "identity", "Identity", &["unsqueeze_out"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, 12);
    run_rule(Box::new(UnsqueezeElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Unsqueeze"), 1);
}

#[test]
fn unsqueeze_elimination_output_is_graph_output() {
    // The new weight's name would not be the graph output's.
    let mut b = Builder::named("unsqueeze");
    b.f32_weight("init", &[3], &[1.0, 2.0, 3.0]);
    let node = b.node_in("", 12, "unsqueeze", "Unsqueeze", &["init"], &["output"]);
    b.attribute(node, "axes", AttrValue::Ints(vec![0]));
    b.output("output");
    let (mut g, mut w) = infer(b, 12);
    run_rule(Box::new(UnsqueezeElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Unsqueeze"), 1);
}

#[test]
fn unsqueeze_elimination_mixed_constant_and_non_constant() {
    let mut b = Builder::named("unsqueeze");
    b.f32_weight("init", &[3], &[1.0, 2.0, 3.0]);
    b.input("graph_input", ty(DataType::F32, &[3]));
    let first = b.node_in("", 12, "unsqueeze1", "Unsqueeze", &["init"], &["out1"]);
    b.attribute(first, "axes", AttrValue::Ints(vec![0]));
    let second = b.node_in("", 12, "unsqueeze2", "Unsqueeze", &["graph_input"], &["out2"]);
    b.attribute(second, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 12, "add", "Add", &["out1", "out2"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, 12);
    assert_eq!(count(&g, "Unsqueeze"), 2);
    run_rule(Box::new(UnsqueezeElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Unsqueeze"), 1);
}

#[test]
fn expand_elimination() {
    let (mut g, mut w) = load_graph(graph_file!("expand_elimination"));
    assert_eq!(count(&g, "Expand"), 6);
    run_rule(Box::new(ExpandElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Expand"), 3);
}

#[test]
fn cast_elimination_simple() {
    let (mut g, mut w) = load_graph(graph_file!("cast_elimination"));
    assert_eq!(count(&g, "Cast"), 7);
    run_rule(Box::new(CastElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Cast"), 4);
}

#[test]
fn cast_chain_elimination_repeated_pattern() {
    let (mut g, mut w) = load_single(graph_file!("cast_elimination_complex"));
    assert_eq!(count(&g, "Cast"), 7);
    run_rule(Box::new(CastChainElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Cast"), 3);
}

#[test]
fn pre_shape_node_elimination() {
    let (mut g, mut w) = load_declared(graph_file!("pre_shape_node_elimination"));
    assert_eq!(count(&g, "Cast"), 3);
    run_rule(Box::new(PreShapeNodeElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Cast"), 2);
    // The Cast that only Shape nodes read is the one that went.
    assert!(g.nodes.iter().all(|n| n.op_type != "Cast" || n.name != "cast"));
}

/// The value a node reads at `input`, its weight and the elements of the weight.
pub(super) fn weight_read<'g>(
    g: &'g Graph,
    w: &[Weight<'_>],
    node: &Node,
    input: usize,
) -> (&'g str, usize, Vec<f64>) {
    let value = node.inputs[input].expect("an input");
    let init = g.initializers.iter().find(|i| i.value == value).expect("a weight");
    let weight = &w[init.tensor as usize];
    (value_name(g, Some(value)), weight.dims.len(), weight_f64s(weight))
}

fn constant_sharing_int(opset: i64, adder: i64, suber: i32, muler: i32) {
    let mut b = Builder::named("sharing");
    b.input("input", ty(DataType::I64, &[1, 1, 256, 256]));
    b.node("neg", "Neg", &["input"], &["neg_out"]);
    for i in 0..3 {
        b.weight(&format!("add_init_{i}"), DataType::I64, &[], adder.to_le_bytes().to_vec());
        b.weight(&format!("clip_min_{i}"), DataType::I64, &[], 0i64.to_le_bytes().to_vec());
        b.weight(&format!("clip_max_{i}"), DataType::I64, &[], 511i64.to_le_bytes().to_vec());
        b.node(
            &format!("add_{i}"),
            "Add",
            &["neg_out", &format!("add_init_{i}")],
            &[&format!("add_out_{i}")],
        );
        let clip_inputs =
            [format!("add_out_{i}"), format!("clip_min_{i}"), format!("clip_max_{i}")];
        let clip_inputs: Vec<&str> = clip_inputs.iter().map(String::as_str).collect();
        b.node(&format!("clip_{i}"), "Clip", &clip_inputs, &[&format!("clip_out_{i}")]);
        b.output(&format!("clip_out_{i}"));
    }
    let cast = b.node("cast", "Cast", &["neg_out"], &["cast_out"]);
    b.attribute(cast, "to", AttrValue::Int(i64::from(DataType::I32.format_code())));
    for i in 0..3 {
        b.weight(&format!("sub_init_{i}"), DataType::I32, &[], suber.to_le_bytes().to_vec());
        b.node(
            &format!("sub_{i}"),
            "Sub",
            &["cast_out", &format!("sub_init_{i}")],
            &[&format!("sub_out_{i}")],
        );
        b.output(&format!("sub_out_{i}"));
    }
    for i in 0..3 {
        b.weight(&format!("mul_init_{i}"), DataType::I32, &[1], muler.to_le_bytes().to_vec());
        b.node(
            &format!("mul_{i}"),
            "Mul",
            &["cast_out", &format!("mul_init_{i}")],
            &[&format!("mul_out_{i}")],
        );
        b.output(&format!("mul_out_{i}"));
    }
    for n in &mut b.graph.nodes {
        n.version = opset;
    }
    let (mut g, mut w) = infer(b, opset);
    assert_eq!(g.initializers.len(), 15);
    run(&[&ConstantSharing::default()], &mut g, &mut w);
    assert_eq!(g.initializers.len(), 5);
    for op in ["Add", "Clip", "Sub", "Mul"] {
        assert_eq!(count(&g, op), 3);
    }
    for node in &g.nodes {
        let reads: Vec<(usize, f64, usize)> = match node.op_type.as_str() {
            "Add" => vec![(1, adder as f64, 0)],
            "Clip" => vec![(1, 0.0, 0), (2, 511.0, 0)],
            "Sub" => vec![(1, f64::from(suber), 0)],
            "Mul" => vec![(1, f64::from(muler), 1)],
            _ => continue,
        };
        for (input, value, rank) in reads {
            let (_, r, values) = weight_read(&g, &w, node, input);
            assert_eq!((r, values), (rank, vec![value]));
        }
    }
    // Each operator's input reads one shared weight.
    for op in ["Add", "Sub", "Mul"] {
        let names: Vec<&str> = g
            .nodes
            .iter()
            .filter(|n| n.op_type == op)
            .map(|n| value_name(&g, n.inputs[1]))
            .collect();
        assert!(names.windows(2).all(|p| p[0] == p[1]), "{op} reads {names:?}");
    }
}

#[test]
fn constant_sharing_share_int_typed_initializer() {
    for (adder, suber, muler) in [(256, 128, 64), (512, 512, 512)] {
        for opset in [12, 13, 14] {
            constant_sharing_int(opset, adder, suber, muler);
        }
    }
}

#[test]
fn constant_sharing_share_float_typed_initializer() {
    let mut b = Builder::named("sharing");
    b.input("input0", ty(DataType::F32, &[1, 1, 256, 256]));
    b.input("input1", ty(DataType::F32, &[1, 1, 256, 256]));
    b.node("div", "Div", &["input0", "input1"], &["div_out"]);
    for i in 0..12 {
        b.f32_weight(&format!("mul_init_{i}"), &[], &[1.0]);
        b.node(
            &format!("mul_{i}"),
            "Mul",
            &["div_out", &format!("mul_init_{i}")],
            &[&format!("mul_out_{i}")],
        );
        b.output(&format!("mul_out_{i}"));
    }
    let (mut g, mut w) = infer(b, 13);
    assert_eq!(g.initializers.len(), 12);
    run(&[&ConstantSharing::default()], &mut g, &mut w);
    assert_eq!(g.initializers.len(), 1);
    assert_eq!(count(&g, "Mul"), 12);
    assert_eq!(count(&g, "Div"), 1);
}

#[test]
fn constant_sharing_share_int_max_or_float_infinity_initializer() {
    let mut b = Builder::named("sharing");
    b.input("input0", ty(DataType::F32, &[1, 1, 256, 256]));
    b.input("input1", ty(DataType::F32, &[1, 1, 256, 256]));
    b.node("div", "Div", &["input0", "input1"], &["div_out"]);
    let cast = b.node("cast", "Cast", &["div_out"], &["cast_out"]);
    b.attribute(cast, "to", AttrValue::Int(i64::from(DataType::I64.format_code())));
    for i in 0..12 {
        b.weight(&format!("mul_init_{i}"), DataType::I64, &[], i64::MAX.to_le_bytes().to_vec());
        b.node(
            &format!("mul_{i}"),
            "Mul",
            &["cast_out", &format!("mul_init_{i}")],
            &[&format!("mul_out_{i}")],
        );
        b.output(&format!("mul_out_{i}"));
        b.f32_weight(&format!("sub_init_{i}"), &[], &[f32::INFINITY]);
        b.node(
            &format!("sub_{i}"),
            "Sub",
            &["div_out", &format!("sub_init_{i}")],
            &[&format!("sub_out_{i}")],
        );
        b.output(&format!("sub_out_{i}"));
    }
    let (mut g, mut w) = infer(b, 13);
    assert_eq!(g.initializers.len(), 24);
    run(&[&ConstantSharing::default()], &mut g, &mut w);
    assert_eq!(g.initializers.len(), 2);
    for (op, n) in [("Div", 1), ("Mul", 12), ("Sub", 12), ("Cast", 1)] {
        assert_eq!(count(&g, op), n);
    }
}

#[test]
fn constant_sharing_should_not_share_for_graph_output() {
    let (mut g, mut w) = load_graph(graph_file!("scalar_const_not_share"));
    assert_eq!(count(&g, "Add"), 1);
    // The Constant nodes are weights already.
    assert_eq!(g.initializers.len(), 2);
    run(&[&ConstantSharing::default()], &mut g, &mut w);
    assert_eq!(g.initializers.len(), 2);
    assert_eq!(count(&g, "Add"), 1);
}

/// The original's `ConstantSharing_Share2DFloatOrHalfTypedInitializer`, in single precision: the half precision
/// half of the case needs float16 weights, which the executor's types leave out (the importer turns them into single
/// precision before it optimizes).
#[test]
fn constant_sharing_share_2d_float_typed_initializer() {
    let values: Vec<f32> = (0..8u8).map(f32::from).collect();
    for opset in [12, 13, 14, 23] {
        let mut b = Builder::named("sharing");
        b.input("input0", ty(DataType::F32, &[1, 1, 256, 8]));
        b.input("input1", ty(DataType::F32, &[1, 1, 256, 8]));
        b.node("div", "Div", &["input0", "input1"], &["div_out"]);
        for i in 0..12 {
            b.f32_weight(&format!("mul_init_{i}"), &[1, 8], &values);
            b.node(
                &format!("mul_{i}"),
                "Mul",
                &["div_out", &format!("mul_init_{i}")],
                &[&format!("mul_out_{i}")],
            );
            b.output(&format!("mul_out_{i}"));
        }
        for n in &mut b.graph.nodes {
            n.version = opset;
        }
        let (mut g, mut w) = infer(b, opset);
        assert_eq!(g.initializers.len(), 12);
        run(&[&ConstantSharing::default()], &mut g, &mut w);
        assert_eq!(g.initializers.len(), 1, "opset {opset}");
        assert_eq!((count(&g, "Div"), count(&g, "Mul")), (1, 12));
        let mut read = None;
        for node in g.nodes.iter().filter(|n| n.op_type == "Mul") {
            let (name, rank, elements) = weight_read(&g, &w, node, 1);
            assert_eq!(rank, 2);
            assert_eq!(elements, (0..8u8).map(f64::from).collect::<Vec<f64>>());
            assert_eq!(*read.get_or_insert(name), name);
        }
    }
}

/// The names of `values` of `graph`, sorted, as the original's `GetSortedNames`.
pub(super) fn sorted_names(graph: &Graph, values: &[u32]) -> Vec<String> {
    let mut names: Vec<String> =
        values.iter().map(|&v| value_name(graph, Some(v)).to_string()).collect();
    names.sort();
    names
}

/// How many nodes of `graph` have the name `name`.
fn named(graph: &Graph, name: &str) -> usize {
    graph.nodes.iter().filter(|n| n.name == name).count()
}

/// The names of the nodes of `graph` and of its subgraphs, sorted, as the original's `GetAllNodeNamesSorted`.
fn all_node_names(graph: &Graph) -> Vec<String> {
    fn walk(graph: &Graph, out: &mut Vec<String>) {
        for n in &graph.nodes {
            out.push(n.name.clone());
            n.subgraphs().for_each(|g| walk(g, out));
        }
    }
    let mut out = Vec::new();
    walk(graph, &mut out);
    out.sort();
    out
}

fn cse(graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    apply_transformers(&[&CommonSubexpressionElimination], graph, weights, 1)
        .expect("the transformer applies");
}

/// Two ConstantOfShape nodes of the same shape: merged when their values are the same tensor of one element, kept
/// for another value, another type, or a tensor of more elements (026 T374).
#[test]
fn cse_compares_tensor_attributes_of_one_element() {
    use crate::model::TensorValue;
    let tensor = |dtype: DataType, dims: &[usize], data: &[u8]| {
        AttrValue::Tensor(TensorValue::Inline { dtype, dims: dims.to_vec(), data: data.to_vec() })
    };
    let one = tensor(DataType::F32, &[1], &1f32.to_le_bytes());
    let cases = [
        (one.clone(), 1),
        (tensor(DataType::F32, &[1], &2f32.to_le_bytes()), 2),
        (tensor(DataType::I32, &[1], &1i32.to_le_bytes()), 2),
        (tensor(DataType::F32, &[2], &[1f32.to_le_bytes(), 1f32.to_le_bytes()].concat()), 2),
    ];
    for (other, left) in cases {
        let mut b = Builder::named("constant_of_shape");
        b.input("shape", ty(DataType::I64, &[2]));
        let first = b.node("first", "ConstantOfShape", &["shape"], &["a"]);
        b.attribute(first, "value", one.clone());
        let second = b.node("second", "ConstantOfShape", &["shape"], &["b"]);
        b.attribute(second, "value", other.clone());
        b.node("sum", "Sum", &["a", "b"], &["y"]);
        b.output("y");
        let (mut g, mut w) = (b.graph, b.weights);
        cse(&mut g, &mut w);
        assert_eq!(count(&g, "ConstantOfShape"), left, "{other:?}");
    }
}

#[test]
fn cse_graph_output() {
    let (mut g, mut w) = load_graph(graph_file!("cse_graph_output"));
    cse(&mut g, &mut w);
    assert_eq!(sorted_names(&g, &g.inputs), ["x"]);
    assert_eq!(sorted_names(&g, &g.outputs), ["res1", "res2"]);
    assert_eq!(count(&g, "Add"), 2);
}

#[test]
fn cse_optional_args() {
    let (mut g, mut w) = load_graph(graph_file!("cse_optional_args"));
    assert_eq!(count(&g, "Clip"), 5);
    cse(&mut g, &mut w);
    assert_eq!(sorted_names(&g, &g.inputs), ["x"]);
    assert_eq!(sorted_names(&g, &g.outputs), ["Result"]);
    assert_eq!(count(&g, "Clip"), 3);
    assert_eq!((named(&g, "clip_3"), named(&g, "clip_4")), (1, 1));
}

#[test]
fn cse_random() {
    // The executor's inference has no random operators: the graph keeps the types its file declares.
    let (mut g, mut w) = load_declared(graph_file!("cse_random"));
    assert_eq!(count(&g, "RandomUniform"), 4);
    cse(&mut g, &mut w);
    assert_eq!(sorted_names(&g, &g.inputs), ["x"]);
    assert_eq!(sorted_names(&g, &g.outputs), ["Result"]);
    assert_eq!(count(&g, "RandomUniform"), 4);
    for i in 1..=4 {
        assert_eq!(named(&g, &format!("random_uniform_{i}")), 1);
    }
}

#[test]
fn cse_subgraph() {
    let (mut g, mut w) = load_graph(graph_file!("cse_subgraph"));
    let before = [
        "if_0",
        "iffalse_intermediate_1",
        "iffalse_intermediate_2",
        "iffalse_res_1",
        "iffalse_res_2",
        "iffalse_res_3",
        "iftrue_intermediate_1",
        "iftrue_intermediate_2",
        "iftrue_res_1",
        "iftrue_res_2",
        "iftrue_res_3",
    ];
    assert_eq!(all_node_names(&g), before);
    cse(&mut g, &mut w);
    assert_eq!(sorted_names(&g, &g.inputs), ["b", "x"]);
    assert_eq!(sorted_names(&g, &g.outputs), ["Result1", "Result2", "Result3"]);
    let node = g.nodes.iter().find(|n| n.op_type == "If").expect("an If node");
    let branch = |name: &str| match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Graph(sub)) => sub,
        _ => panic!("no {name}"),
    };
    for (name, mul, sum) in [("then_branch", 1, 3), ("else_branch", 3, 1)] {
        let sub = branch(name);
        assert_eq!(sorted_names(sub, &sub.outputs), ["Result1", "Result2", "Result3"]);
        assert_eq!((count(sub, "Mul"), count(sub, "Sum")), (mul, sum), "{name}");
    }
}

#[test]
fn cse_merged_value_and_graph_output_are_outputs_of_same_node() {
    let (mut g, mut w) = load_graph(graph_file!("cse_only_one_graph_output"));
    cse(&mut g, &mut w);
    assert_eq!(sorted_names(&g, &g.inputs), ["x"]);
    assert_eq!(sorted_names(&g, &g.outputs), ["Add", "Split1Output2", "Split2Output2"]);
    assert_eq!(count(&g, "ReduceSum"), 1);
    assert_eq!(count(&g, "Add"), 1);
    // Nodes that write graph outputs are not merged.
    assert_eq!(count(&g, "Split"), 2);
}

// The original's `CseTests.StringTensorAttr` merges Constant nodes of string tensors: the executor's types leave
// strings out, and the loader turns each Constant node into a weight. `CseTests.MergeConstants` runs constant folding
// after the merge and is in the tests of constant folding.

#[test]
fn cse_simple_test() {
    let (mut g, mut w) = load_graph(graph_file!("cse1"));
    run(&[&CommonSubexpressionElimination], &mut g, &mut w);
    let inputs: Vec<&str> = g.inputs.iter().map(|&v| value_name(&g, Some(v))).collect();
    let outputs: Vec<&str> = g.outputs.iter().map(|&v| value_name(&g, Some(v))).collect();
    assert_eq!(inputs, ["x"]);
    assert_eq!(outputs, ["Result"]);
    assert_eq!(count(&g, "MatMul"), 1);
    assert_eq!(count(&g, "Add"), 2);
    assert_eq!(count(&g, "Relu"), 1);
}

/// The original's identity elimination keeps an Identity after its `YieldOp`, of its training graphs; the graph
/// runtime contract leaves that operator out and a graph with it is refused before the optimizer sees it.
#[test]
fn a_graph_with_a_yield_op_is_refused_before_the_optimizer() {
    let mut b = Builder::named("yield");
    b.input("x", ty(DataType::F32, &[2]));
    b.node_in(teseladb_names::ONNX_DOMAIN_CONTRIB, 1, "yield", "YieldOp", &["x"], &["y"]);
    b.node("identity", "Identity", &["y"], &["z"]);
    b.output("z");
    let model = Model {
        opsets: vec![
            Opset { domain: String::new(), version: 17 },
            Opset { domain: teseladb_names::ONNX_DOMAIN_CONTRIB.into(), version: 1 },
        ],
        graph: b.graph,
        functions: Vec::new(),
    };
    let refused = infer_model(&model, &b.weights).expect_err("refused");
    assert_eq!(refused.op_type, "YieldOp", "{refused:?}");
}
