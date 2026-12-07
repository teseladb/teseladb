// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
// Origin: 1c6a90f17f37ab3e1157a3442a42570efda3d5e8fa622bd227e40146cf70fe11
// Origin: f6d7f028bd436fbf85bc538c14d0352f48a7550659099647b0f93b473d00b905
//! The original's tests of the encoder optimizers (026 T289, FR-126, FR-128), with its graphs of
//! `test/testdata/transform` where it reads one and its built graphs where it builds them. The cases that read a
//! graph are generated from the original's test file by the lane's translator. The original also runs some built
//! graphs before and after the optimizer and compares the results; that comparison is the optimization pipeline's
//! (T296), which has the operator kernels: here each case checks the graph the optimizer leaves, and that graph still
//! passes the check of structure of the load.

use super::{
    BiasGeluFusion, FastGeluFusion, GeluApproximation, GeluFusion, LayerNormFusion, Level,
    QuickGeluFusion, SimplifiedLayerNormFusion,
};
use crate::model::check::{GraphLimits, check_model};
use std::borrow::Cow;

use crate::model::{AttrValue, Graph, Model, Opset, ValueType, Weight, from_onnx};
use crate::onnx::{self, ElemType, Limits, MAX_STANDARD_OPSET, NoExternalFiles};
use crate::optimize::basic::elimination::CommonSubexpressionElimination;
use crate::optimize::rule::{GraphTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::shape::infer_model;
use crate::tensor::{DataType, Dim, SymbolicShape};

/// The steps of the original's transformer manager in these tests.
const STEPS: usize = 5;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/optimize/extended/testdata/",
            $name,
            ".onnx"
        ))
    };
}

mod activation;
mod attention;
mod embed_layer_norm;
mod gelu_approx;
mod layer_norm_built;
mod level_one;
mod malformed;
mod scale_softmax;
mod skip_layer_norm;
mod utils_cases;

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

/// The code of half precision in the `to` of a `Cast`.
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

/// A graph of the original's test data, loaded and with its types inferred, as the original's `Model::Load`; a graph
/// of half precision is turned into single precision first, as the importer does before it optimizes.
fn load_graph(bytes: &'static [u8]) -> (Graph, Vec<Weight<'static>>) {
    let mut model =
        onnx::read_model(bytes, &Limits::default(), &NoExternalFiles).expect("the model reads");
    single_precision(&mut model.graph);
    let loaded = from_onnx(model).expect("the model loads");
    let model = infer_model(&loaded.model, &loaded.weights).expect("the types are inferred");
    (model.graph, loaded.weights)
}

/// A built graph with its types inferred for the standard opset `opset`.
fn infer(b: Builder, opset: i64) -> (Graph, Vec<Weight<'static>>) {
    let model = Model {
        opsets: vec![
            Opset { domain: String::new(), version: opset },
            Opset { domain: teseladb_names::ONNX_DOMAIN_CONTRIB.to_string(), version: 1 },
        ],
        graph: b.graph,
        functions: Vec::new(),
    };
    let model = infer_model(&model, &b.weights).expect("the types are inferred");
    (model.graph, b.weights)
}

/// The original's own domain.
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// A shape of fixed and named sizes of an element type: a number is a fixed size, a name a named one.
fn sym(dtype: DataType, dims: &[&str]) -> ValueType {
    ValueType { dtype, ..symbolic(dims) }
}

/// The bytes of 64-bit integers.
fn i64s(values: &[i64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// The bytes of 32-bit integers.
fn i32s(values: &[i32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// The bytes of floats of single precision.
fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A built graph with its nodes in topological order, as the original's `Model::Load` sorts a graph file's nodes.
fn sorted(mut b: Builder) -> Builder {
    b.graph = crate::optimize::graph_edit::Editor::new(b.graph).into_graph();
    b
}

/// The key of an operator of the original's own domain in [`count`], as the original's `CountOpsInGraph` writes it.
fn contrib(op: &str) -> String {
    format!("{}.{op}", teseladb_names::ONNX_DOMAIN_CONTRIB)
}

/// How many nodes of an operator the graph has, those of its subgraphs included, as the original's
/// `CountOpsInGraph`: an operator of a domain other than the standard one is counted as `domain.op`.
fn count(graph: &Graph, key: &str) -> usize {
    graph
        .nodes
        .iter()
        .map(|n| {
            let name = if n.domain.is_empty() || n.domain == teseladb_names::ONNX_DOMAIN_STANDARD {
                n.op_type.clone()
            } else {
                format!("{}.{}", n.domain, n.op_type)
            };
            usize::from(name == key) + n.subgraphs().map(|g| count(g, key)).sum::<usize>()
        })
        .sum()
}

/// Runs the transformers of each level in turn, as the original's manager applies its levels, and checks the graph.
/// Every one-change copy of the graph runs them first and must still pass the graph's checks (FR-126, T374).
fn run_levels(
    graph: &mut Graph,
    weights: &mut Vec<Weight<'_>>,
    levels: &[&[&dyn GraphTransformer]],
) {
    crate::optimize::mutation_tests::sweep_mutations(graph, weights, &|g, w| {
        for transformers in levels {
            apply_transformers(transformers, g, w, STEPS).expect("the transformers apply");
        }
    });
    for transformers in levels {
        apply_transformers(transformers, graph, weights, STEPS).expect("the transformers apply");
    }
    let model = Model { opsets: Vec::new(), graph: graph.clone(), functions: Vec::new() };
    check_model(&model, weights.len(), &GraphLimits::default())
        .expect("the graph passes its checks");
}

#[test]
fn gelu_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/gelu"));
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2)]]);
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Erf"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("Gelu")), 1);
}

#[test]
fn gelu_fusion_test_opset20() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/gelu_opset20"));
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2)]]);
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Erf"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, "Gelu"), 1);
}

#[test]
fn gelu_fusion_test_switch_order_format2() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/gelu_format2_0"));
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2)]]);
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Erf"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("Gelu")), 1);
}

#[test]
fn gelu_fusion_test_format2() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/gelu_format2_1"));
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2)]]);
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Erf"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("Gelu")), 1);
}

#[test]
fn gelu_fusion_test_format2_graph_input() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/gelu_format2_1_use_graph_input"));
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2)]]);
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Erf"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("Gelu")), 1);
}

#[test]
fn gelu_fusion_test_format2_graph_output() {
    let (mut g, mut w) =
        load_graph(graph_file!("fusion/gelu_format2_0_with_bias_use_graph_output"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2), &BiasGeluFusion]],
    );
    assert_eq!(count(&g, &contrib("Gelu")), 0);
    assert_eq!(count(&g, &contrib("BiasGelu")), 0);
}

#[test]
fn bias_gelu_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/bias_gelu_fusion"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2), &BiasGeluFusion]],
    );
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Erf"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("Gelu")), 0);
    assert_eq!(count(&g, &contrib("BiasGelu")), 1);
}

#[test]
fn bias_onnx_gelu_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/bias_onnx_gelu_fusion"));
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L2), &BiasGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Gelu"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 0);
    assert_eq!(count(&g, &contrib("BiasGelu")), 1);
}

#[test]
fn bias_onnx_fast_gelu_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/bias_onnx_fast_gelu_fusion"));
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L2), &BiasGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Gelu"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
    assert_eq!(count(&g, &contrib("BiasGelu")), 0);
}

#[test]
fn gelu_approximation_gelu() {
    let (mut g, mut w) = approximation_graph("gelu");
    run_levels(&mut g, &mut w, &[&[&GeluApproximation]]);
    assert_eq!(count(&g, &contrib("Gelu")), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn gelu_approximation_gelu_add_bias() {
    let (mut g, mut w) = approximation_graph("gelu_add_bias");
    run_levels(&mut g, &mut w, &[&[&GeluApproximation]]);
    assert_eq!(count(&g, &contrib("BiasGelu")), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn gelu_approximation_gelu_add_mat_mul() {
    let (mut g, mut w) = approximation_graph("gelu_add_matmul");
    run_levels(&mut g, &mut w, &[&[&GeluApproximation]]);
    assert_eq!(count(&g, &contrib("BiasGelu")), 0);
    assert_eq!(count(&g, "MatMul"), 1);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn fast_gelu_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu"));
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion]]);
    assert_eq!(count(&g, "Identity"), 2);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

/// The first node of `op` with an input that is a single-precision weight of `value`.
fn node_with_constant(g: &Graph, w: &[Weight<'_>], op: &str, value: f32) -> usize {
    let is_value = |v: Option<u32>| {
        g.initializers.iter().any(|i| {
            Some(i.value) == v
                && w[i.tensor as usize].dtype == DataType::F32
                && w[i.tensor as usize]
                    .data
                    .get(..4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    == Some(value)
        })
    };
    g.nodes
        .iter()
        .position(|n| n.op_type == op && n.inputs.iter().any(|&v| is_value(v)))
        .expect("the node")
}

/// The node that reads the single output of node `index`.
fn reader_of(g: &Graph, index: usize) -> usize {
    let out = g.nodes[index].outputs[0];
    g.nodes.iter().position(|n| n.inputs.contains(&out)).expect("a reader")
}

/// Runs FastGeluFusion on a graph made malformed by hand, without the check of structure of the load.
fn fast_gelu_count_after(mut g: Graph, mut w: Vec<Weight<'static>>) -> usize {
    apply_transformers(&[&FastGeluFusion], &mut g, &mut w, STEPS).expect("the fusion applies");
    count(&g, &contrib("FastGelu"))
}

/// The value of `sqrt(2 / pi)` the graphs of the original hold.
const SQRT_TWO_BY_PI: f32 = 0.797_884_6;

#[test]
fn fast_gelu_fusion_skips_malformed_scale_mul() {
    let (mut g, w) = load_graph(graph_file!("fusion/fast_gelu"));
    let scale_mul = node_with_constant(&g, &w, "Mul", SQRT_TWO_BY_PI);
    g.nodes[scale_mul].inputs.pop();
    assert_eq!(fast_gelu_count_after(g, w), 0);
}

#[test]
fn fast_gelu_fusion_skips_malformed_first_formula_intermediate_mul() {
    let (mut g, w) = load_graph(graph_file!("fusion/fast_gelu"));
    let coefficient_mul = node_with_constant(&g, &w, "Mul", 0.044_715);
    let intermediate_mul = reader_of(&g, coefficient_mul);
    g.nodes[intermediate_mul].inputs.pop();
    assert_eq!(fast_gelu_count_after(g, w), 0);
}

#[test]
fn fast_gelu_fusion_skips_malformed_second_formula_intermediate_mul() {
    let (mut g, w) = load_graph(graph_file!("fusion/fast_gelu2"));
    let pow = g.nodes.iter().position(|n| n.op_type == "Pow").expect("the Pow");
    let intermediate_mul = reader_of(&g, pow);
    g.nodes[intermediate_mul].inputs.pop();
    assert_eq!(fast_gelu_count_after(g, w), 0);
}

/// The node of `sqrt(2 / pi)` of the first formula must be a Mul: the original checked the next node's type in its
/// place until the change that brought the tests above.
#[test]
fn fast_gelu_fusion_skips_a_scale_node_that_is_not_mul() {
    let (mut g, w) = load_graph(graph_file!("fusion/fast_gelu"));
    let scale_mul = node_with_constant(&g, &w, "Mul", SQRT_TWO_BY_PI);
    g.nodes[scale_mul].op_type = "Div".to_string();
    assert_eq!(fast_gelu_count_after(g, w), 0);
}

#[test]
fn fast_gelu_use_graph_input_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu_use_graph_input"));
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn fast_gelu_with_bias_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu_with_bias"));
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion, &BiasGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn fast_gelu_with_bias_use_graph_input_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu_with_bias_use_graph_input"));
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion, &BiasGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn fast_gelu_fusion_test2() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu2"));
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn fast_gelu_use_graph_input_fusion_test2() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu2_use_graph_input"));
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn fast_gelu_with_bias_fusion_test2() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu2_with_bias"));
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion, &BiasGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

#[test]
fn fast_gelu_with_bias_use_graph_input_fusion_test2() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu2_with_bias_use_graph_input"));
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion, &BiasGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

/// A shape of fixed and named sizes: a number is a fixed size, a name a named one.
fn symbolic(dims: &[&str]) -> ValueType {
    let dims = dims
        .iter()
        .map(|d| d.parse().map_or_else(|_| Dim::Param((*d).to_string()), Dim::Value))
        .collect();
    ValueType { dtype: DataType::F32, shape: Some(SymbolicShape::new(dims).expect("a shape")) }
}

/// The graphs of the original's `test/testdata/transform/approximation`, built as its generator script
/// `gelu_approximation_gen.py` writes them (a model of the default opset of its time, 13 here).
fn approximation_graph(name: &str) -> (Graph, Vec<Weight<'static>>) {
    let contrib = teseladb_names::ONNX_DOMAIN_CONTRIB;
    let hidden = ["batch", "seq_len", "3072"];
    let mut b = Builder::named(name);
    match name {
        "gelu" => {
            b.input("A", symbolic(&hidden));
            b.node_in(contrib, 1, "Gelu_1", "Gelu", &["A"], &["C"]);
            b.output("C");
        }
        "gelu_add_bias" => {
            b.input("A", symbolic(&hidden));
            b.input("B", symbolic(&["3072"]));
            b.node_in(contrib, 1, "AddGeluFusion_1", "BiasGelu", &["A", "B"], &["C"]);
            b.output("C");
        }
        _ => {
            b.input("A", symbolic(&["batch", "seq_len", "x"]));
            b.input("B", symbolic(&["128", "3072"]));
            b.input("D", symbolic(&["3072"]));
            b.node("MatMul_1", "MatMul", &["A", "B"], &["C"]);
            b.node_in(contrib, 1, "AddGeluFusion_1", "BiasGelu", &["C", "D"], &["E"]);
            b.output("E");
        }
    }
    infer(b, 13)
}

#[test]
fn fast_gelu_fusion_with_casts_test3() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/fast_gelu3_with_casts"));
    // Two casts of the same input are one after the common subexpression elimination.
    run_levels(&mut g, &mut w, &[&[&CommonSubexpressionElimination]]);
    assert_eq!(count(&g, "Cast"), 2);
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion]]);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, "Cast"), 1);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}

/// Where the original's `QuickGelu` cases send the outputs of the pattern.
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuickGeluExtra {
    /// No other reader.
    None,
    /// An `Identity` also reads the output of the `Sigmoid`.
    SigmoidRead,
    /// An `Identity` also reads the output of the first `Mul`.
    MulRead,
    /// The output of the `Sigmoid` is a graph output.
    SigmoidOutput,
}

/// The original's `QuickGelu` graph: `x * Sigmoid(alpha * x)`, the constant first or last. Its half-precision cases
/// are built in single precision, which the importer turns half precision into.
fn quick_gelu_graph(alpha: f32, alpha_first: bool, extra: QuickGeluExtra) -> Builder {
    let mut b = Builder::named("quick_gelu");
    b.input("x", ty(DataType::F32, &[2, 3, 3, 3]));
    b.f32_weight("alpha", &[], &[alpha]);
    let mul0_inputs: &[&str] = if alpha_first { &["alpha", "x"] } else { &["x", "alpha"] };
    b.node("mul0", "Mul", mul0_inputs, &["mul_out_0"]);
    b.node("sigmoid", "Sigmoid", &["mul_out_0"], &["sigmoid_out"]);
    let mul1_inputs: &[&str] =
        if alpha_first { &["x", "sigmoid_out"] } else { &["sigmoid_out", "x"] };
    b.node("mul1", "Mul", mul1_inputs, &["mul_out_1"]);
    match extra {
        QuickGeluExtra::None => {}
        QuickGeluExtra::SigmoidRead => {
            b.node("identity", "Identity", &["sigmoid_out"], &["identity_out"]);
        }
        QuickGeluExtra::MulRead => {
            b.node("identity", "Identity", &["mul_out_0"], &["identity_out"]);
        }
        QuickGeluExtra::SigmoidOutput => b.output("sigmoid_out"),
    }
    b.output("mul_out_1");
    if extra == QuickGeluExtra::SigmoidRead || extra == QuickGeluExtra::MulRead {
        b.output("identity_out");
    }
    b
}

fn check_quick_gelu(alpha: f32, alpha_first: bool, extra: QuickGeluExtra) {
    let (mut g, mut w) = infer(quick_gelu_graph(alpha, alpha_first, extra), 14);
    assert_eq!(count(&g, "Mul"), 2);
    assert_eq!(count(&g, "Sigmoid"), 1);
    run_levels(&mut g, &mut w, &[&[&QuickGeluFusion]]);
    if extra == QuickGeluExtra::None {
        assert_eq!(count(&g, "Mul"), 0);
        assert_eq!(count(&g, "Sigmoid"), 0);
        assert_eq!(count(&g, &contrib("QuickGelu")), 1);
        let node = g.nodes.iter().find(|n| n.op_type == "QuickGelu").expect("a QuickGelu");
        let value = node.attribute("alpha").map(|a| a.value.clone());
        assert_eq!(value, Some(AttrValue::Float(alpha)));
    } else {
        assert_eq!(count(&g, "Mul"), 2);
        assert_eq!(count(&g, "Sigmoid"), 1);
        assert_eq!(count(&g, &contrib("QuickGelu")), 0);
    }
}

#[test]
fn quick_gelu() {
    check_quick_gelu(1.702, false, QuickGeluExtra::None);
    check_quick_gelu(-1.0, true, QuickGeluExtra::None);
    check_quick_gelu(1.702, true, QuickGeluExtra::SigmoidRead);
    check_quick_gelu(-1.0, true, QuickGeluExtra::MulRead);
    check_quick_gelu(1.702, true, QuickGeluExtra::SigmoidOutput);
}

/// The input of the current-opset cases.
fn current_opset_input(b: &mut Builder) {
    b.input("input", ty(DataType::F32, &[2, 3, 64]));
}

fn standard(b: &mut Builder, name: &str, op: &str, inputs: &[&str], outputs: &[&str]) {
    b.node_in("", MAX_STANDARD_OPSET, name, op, inputs, outputs);
}

#[test]
fn gelu_fusion_current_opset_test() {
    let mut b = Builder::named("gelu");
    current_opset_input(&mut b);
    b.f32_weight("sqrt2", &[], &[std::f32::consts::SQRT_2]);
    b.f32_weight("one", &[], &[1.0]);
    b.f32_weight("half", &[], &[0.5]);
    standard(&mut b, "div", "Div", &["input", "sqrt2"], &["div_out"]);
    standard(&mut b, "erf", "Erf", &["div_out"], &["erf_out"]);
    standard(&mut b, "add", "Add", &["erf_out", "one"], &["add_out"]);
    standard(&mut b, "mul1", "Mul", &["input", "add_out"], &["mul1_out"]);
    standard(&mut b, "mul2", "Mul", &["mul1_out", "half"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, MAX_STANDARD_OPSET);
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L1)]]);
    assert_eq!(count(&g, "Gelu") + count(&g, &contrib("Gelu")), 1);
    for op in ["Div", "Erf", "Add", "Mul"] {
        assert_eq!(count(&g, op), 0, "{op}");
    }
}

#[test]
fn fast_gelu_fusion_current_opset_test() {
    let mut b = Builder::named("fast_gelu");
    current_opset_input(&mut b);
    b.f32_weight("coeff", &[], &[0.044_715]);
    b.f32_weight("sqrt2pi", &[], &[0.797_884_5]);
    b.f32_weight("one", &[], &[1.0]);
    b.f32_weight("half", &[], &[0.5]);
    b.f32_weight("three", &[], &[3.0]);
    standard(&mut b, "pow", "Pow", &["input", "three"], &["pow_out"]);
    standard(&mut b, "mul1", "Mul", &["pow_out", "coeff"], &["mul1_out"]);
    standard(&mut b, "add1", "Add", &["input", "mul1_out"], &["add1_out"]);
    standard(&mut b, "mul2", "Mul", &["add1_out", "sqrt2pi"], &["mul2_out"]);
    standard(&mut b, "tanh", "Tanh", &["mul2_out"], &["tanh_out"]);
    standard(&mut b, "add2", "Add", &["tanh_out", "one"], &["add2_out"]);
    standard(&mut b, "mul_half", "Mul", &["input", "half"], &["mul_half_out"]);
    standard(&mut b, "mul_final", "Mul", &["mul_half_out", "add2_out"], &["mul_final_out"]);
    standard(&mut b, "identity", "Identity", &["mul_final_out"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, MAX_STANDARD_OPSET);
    run_levels(&mut g, &mut w, &[&[&FastGeluFusion]]);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
    assert_eq!(count(&g, "Tanh"), 0);
    assert_eq!(count(&g, "Pow"), 0);
}

#[test]
fn bias_gelu_fusion_current_opset_test() {
    let mut b = Builder::named("bias_gelu");
    current_opset_input(&mut b);
    let bias: Vec<f32> = (0..64u8).map(|i| f32::from(i) / 64.0 - 0.5).collect();
    b.f32_weight("bias", &[64], &bias);
    standard(&mut b, "add", "Add", &["input", "bias"], &["add_out"]);
    standard(&mut b, "gelu", "Gelu", &["add_out"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, MAX_STANDARD_OPSET);
    run_levels(&mut g, &mut w, &[&[&BiasGeluFusion]]);
    assert_eq!(count(&g, &contrib("BiasGelu")), 1);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Gelu"), 0);
}

#[test]
fn quick_gelu_fusion_current_opset_test() {
    let mut b = Builder::named("quick_gelu");
    current_opset_input(&mut b);
    b.f32_weight("alpha", &[], &[1.702]);
    standard(&mut b, "mul1", "Mul", &["input", "alpha"], &["mul1_out"]);
    standard(&mut b, "sigmoid", "Sigmoid", &["mul1_out"], &["sigmoid_out"]);
    standard(&mut b, "mul2", "Mul", &["input", "sigmoid_out"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, MAX_STANDARD_OPSET);
    run_levels(&mut g, &mut w, &[&[&QuickGeluFusion]]);
    assert_eq!(count(&g, &contrib("QuickGelu")), 1);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, "Sigmoid"), 0);
}

/// The original's `GraphTransformationTests.FusionPreservesPublicAndSharedValues`: each graph has a value that is a
/// graph output or that another node reads inside a pattern a fusion would take; the whole pipeline (with the Q/DQ
/// cleanup where the original turns it on) leaves a graph that passes the check of structure of the load.
#[test]
fn fusion_preserves_public_and_shared_values() {
    use crate::optimize::basic::test_kernels::registry;
    use crate::optimize::pipeline::{PipelineOptions, optimize};
    let models: [(&str, &'static [u8], bool); 7] = [
        ("matmul_transpose_public_cast", graph_file!("fusion/matmul_transpose_public_cast"), false),
        ("gather_to_slice_public_range", graph_file!("fusion/gather_to_slice_public_range"), false),
        ("fast_gelu_public_entry", graph_file!("fusion/fast_gelu_public_entry"), false),
        (
            "attention_public_past_key_transpose",
            graph_file!("fusion/attention_public_past_key_transpose"),
            false,
        ),
        (
            "attention_public_qk_intermediate",
            graph_file!("fusion/attention_public_qk_intermediate"),
            false,
        ),
        ("qdq_public_first_node", graph_file!("fusion/qdq_public_first_node"), true),
        ("qdq_shared_source_value", graph_file!("fusion/qdq_shared_source_value"), true),
    ];
    // Some files import domains out of the port (FR-090) that none of their nodes uses: they load without them.
    let load = |bytes: &'static [u8]| {
        let limits = Limits::default();
        let mut model = onnx::proto::parse_model(bytes, &limits, &NoExternalFiles).expect("parses");
        model.opset_import.retain(|o| {
            let domain = onnx::normalize_domain(o.domain);
            domain == teseladb_names::ONNX_DOMAIN_DEFAULT
                || teseladb_names::ONNX_DOMAINS.contains(&domain)
        });
        single_precision(&mut model.graph);
        onnx::check_model(&model).expect("the file passes its checks");
        let loaded = from_onnx(model).expect("the model loads");
        let model = infer_model(&loaded.model, &loaded.weights).expect("the types are inferred");
        (model.graph, loaded.weights)
    };
    let kernels = registry();
    for (name, bytes, enable_quant_qdq_cleanup) in models {
        let (mut g, mut w) = load(bytes);
        let outputs: Vec<String> =
            g.outputs.iter().map(|&o| g.values[o as usize].name.clone()).collect();
        let options = PipelineOptions { enable_quant_qdq_cleanup, ..PipelineOptions::default() };
        optimize(&mut g, &mut w, &options, &kernels).expect("the pipeline runs");
        let model = Model { opsets: Vec::new(), graph: g.clone(), functions: Vec::new() };
        if let Err(e) = check_model(&model, w.len(), &GraphLimits::default()) {
            panic!("{name}: the graph fails its checks: {e:?}");
        }
        for output in &outputs {
            let id = g.value_id(output).expect("the output value");
            let produced = g.nodes.iter().any(|n| n.outputs.contains(&Some(id)))
                || g.inputs.contains(&id)
                || g.initializers.iter().any(|i| i.value == id);
            assert!(produced && g.outputs.contains(&id), "{name}: output {output} is lost");
        }
        // Every value a node reads is still written by a node, a graph input or a weight.
        for node in &g.nodes {
            for &v in node.inputs.iter().flatten() {
                let written = g.nodes.iter().any(|n| n.outputs.contains(&Some(v)))
                    || g.inputs.contains(&v)
                    || g.initializers.iter().any(|i| i.value == v);
                assert!(written, "{name}: {} reads an unwritten value", node.name);
            }
        }
    }
}

/// The original's `BuildCpuErfGeluPattern<T>`: `x * (Erf(x / sqrt 2) + 1) * 0.5` of `dtype`.
fn erf_gelu_of(dtype: DataType, opset: i64) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("erf_gelu");
    b.input("input", ty(dtype, &[1, 4]));
    for (name, value) in [("sqrt_two", 1.414_209_961_891_174_3_f64), ("one", 1.0), ("half", 0.5)] {
        let bytes = if dtype == DataType::F64 {
            value.to_le_bytes().to_vec()
        } else {
            (value as f32).to_le_bytes().to_vec()
        };
        b.weight(name, dtype, &[], bytes);
    }
    b.node_in("", opset, "div", "Div", &["input", "sqrt_two"], &["div_out"]);
    b.node_in("", opset, "erf", "Erf", &["div_out"], &["erf_out"]);
    b.node_in("", opset, "add", "Add", &["erf_out", "one"], &["add_out"]);
    b.node_in("", opset, "mul", "Mul", &["input", "add_out"], &["mul_out"]);
    b.node_in("", opset, "final_mul", "Mul", &["mul_out", "half"], &["output"]);
    b.output("output");
    infer(b, opset)
}

/// The Gelu nodes of the original's domain and of the standard one, and the Div nodes.
fn gelu_counts(g: &Graph) -> (usize, usize, usize) {
    (count(g, &contrib("Gelu")), count(g, "Gelu"), count(g, "Div"))
}

// GeluFusionDtypeTest.CpuFloatContribGeluIsFused and CpuDoubleContribGeluIsNotFused (the executor has no half
// precision element type, so CpuFloat16ContribGeluIsNotFused has no case here).
#[test]
fn gelu_fusion_dtype_cpu_contrib_gelu() {
    let (mut g, mut w) = erf_gelu_of(DataType::F32, 17);
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L2)]]);
    assert_eq!(gelu_counts(&g), (1, 0, 0));
    let (mut g, mut w) = erf_gelu_of(DataType::F64, 17);
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L2)]]);
    assert_eq!(gelu_counts(&g), (0, 0, 1));
}

/// The original's `UnassignedDoubleOnnxGeluIsFused` keeps a node of no provider yet eligible at level 1 for providers
/// with more types. The port has one provider, the CPU, known at every level, whose standard Gelu takes single
/// precision only: a double pattern stays.
#[test]
fn gelu_fusion_dtype_level_1_double_onnx_gelu_is_not_fused() {
    let (mut g, mut w) = erf_gelu_of(DataType::F64, 20);
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L1)]]);
    assert_eq!(gelu_counts(&g), (0, 0, 1));
    let (mut g, mut w) = erf_gelu_of(DataType::F32, 20);
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L1)]]);
    assert_eq!(gelu_counts(&g), (0, 1, 0));
}

/// The original's `BuildQuickGeluGraph<T>`: `x * Sigmoid(1.702 * x)` of `dtype`.
fn quick_gelu_of(dtype: DataType) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("quick_gelu");
    b.input("input", ty(dtype, &[2, 3]));
    let alpha = if dtype == DataType::F64 {
        1.702f64.to_le_bytes().to_vec()
    } else {
        1.702f32.to_le_bytes().to_vec()
    };
    b.weight("alpha", dtype, &[], alpha);
    b.node("mul1", "Mul", &["input", "alpha"], &["scaled"]);
    b.node("sigmoid", "Sigmoid", &["scaled"], &["sigmoid_out"]);
    b.node("mul2", "Mul", &["input", "sigmoid_out"], &["output"]);
    b.output("output");
    infer(b, 13)
}

// QuickGeluFusionTest.CpuFloatIsFused
#[test]
fn quick_gelu_fusion_cpu_float_is_fused() {
    let (mut g, mut w) = quick_gelu_of(DataType::F32);
    run_levels(&mut g, &mut w, &[&[&QuickGeluFusion]]);
    assert_eq!((count(&g, &contrib("QuickGelu")), count(&g, "Sigmoid")), (1, 0));
}

// QuickGeluFusionTest.CpuDoubleIsNotFused: the kernel takes single precision only.
#[test]
fn quick_gelu_fusion_cpu_double_is_not_fused() {
    let (mut g, mut w) = quick_gelu_of(DataType::F64);
    run_levels(&mut g, &mut w, &[&[&QuickGeluFusion]]);
    assert_eq!((count(&g, &contrib("QuickGelu")), count(&g, "Sigmoid")), (0, 1));
}

// QuickGeluFusionTest.CpuNodeWithEmptyOptionalInputDoesNotCrash, with a Clip whose min is an empty input in place of
// the original's Resize, which is out of the port.
#[test]
fn quick_gelu_fusion_cpu_node_with_empty_optional_input_does_not_crash() {
    let mut b = Builder::named("clip");
    b.input("input", ty(DataType::F32, &[1, 1, 2, 2]));
    b.f32_weight("max", &[], &[3.0]);
    b.node("clip", "Clip", &["input", "", "max"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, 13);
    run_levels(&mut g, &mut w, &[&[&QuickGeluFusion]]);
    assert_eq!((count(&g, "Clip"), count(&g, &contrib("QuickGelu"))), (1, 0));
}

#[test]
fn gelu_approximation_is_not_in_the_default_levels() {
    // The original's `GeluApproximation_SessionOptionConfig`: the approximation runs only when the session asks for
    // it. Without it, a Gelu of the original's domain stays.
    let (mut g, mut w) = approximation_graph("gelu");
    run_levels(&mut g, &mut w, &[&[]]);
    assert_eq!(count(&g, &contrib("Gelu")), 1);
    run_levels(&mut g, &mut w, &[&[&GeluApproximation]]);
    assert_eq!(count(&g, &contrib("Gelu")), 0);
    assert_eq!(count(&g, &contrib("FastGelu")), 1);
}
#[test]
fn layer_norm_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]],
    );
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Sub"), 0);
    assert_eq!(count(&g, "ReduceMean"), 0);
    assert_eq!(count(&g, "Pow"), 0);
    assert_eq!(count(&g, "Sqrt"), 0);
    assert_eq!(count(&g, "LayerNormalization"), 1);
    check_fused_nodes(&g, "LayerNormalization", 3, true, true);
}

#[test]
fn two_layer_norm_share_same_input() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm_shared_input"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]],
    );
    assert_eq!(count(&g, "LayerNormalization"), 2);
    assert_eq!(operators(&g), 1);
}

#[test]
fn layer_norm_with_cast_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm_with_cast"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]],
    );
    assert_eq!(count(&g, "Cast"), 1);
    assert_eq!(count(&g, "LayerNormalization"), 0);
}

#[test]
fn layer_norm_with_cast_fusion_test_2() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm_with_cast_2"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]],
    );
    assert_eq!(count(&g, "Cast"), 0);
    assert_eq!(count(&g, "LayerNormalization"), 1);
}

#[test]
fn layer_norm_with_cast_fusion_test_3() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm_with_cast_3"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]],
    );
    assert_eq!(count(&g, "Cast"), 0);
    assert_eq!(count(&g, "LayerNormalization"), 1);
}

#[test]
fn layer_norm_with_cast_fusion_test_4() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm_with_cast_4"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]],
    );
    assert_eq!(count(&g, "Cast"), 0);
    assert_eq!(count(&g, "LayerNormalization"), 1);
}

#[test]
fn layer_norm_with_sub_dup_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm_sub_dup"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]],
    );
    assert_eq!(count(&g, "LayerNormalization"), 0);
    assert!(count(&g, "Div") > 0);
    assert!(count(&g, "Add") > 0);
    assert!(count(&g, "Sub") > 0);
    assert!(count(&g, "ReduceMean") > 0);
    assert!(count(&g, "Pow") > 0);
    assert!(count(&g, "Sqrt") > 0);
}

#[test]
fn simplified_layer_norm_fusion_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm_t5"));
    run_levels(&mut g, &mut w, &[&[&SimplifiedLayerNormFusion]]);
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "ReduceMean"), 0);
    assert_eq!(count(&g, "Pow"), 0);
    assert_eq!(count(&g, "Sqrt"), 0);
    assert_eq!(count(&g, "SimplifiedLayerNormalization"), 1);
    check_fused_nodes(&g, "SimplifiedLayerNormalization", 2, false, true);
}

#[test]
fn layer_norm_scale_bias_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/layer_norm_fusion_scale_bias"));
    run_levels(
        &mut g,
        &mut w,
        &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]],
    );
    assert_eq!(count(&g, "ReduceMean"), 0);
    assert_eq!(count(&g, "Sub"), 0);
    assert_eq!(count(&g, "Cast"), 0);
    assert_eq!(count(&g, "Pow"), 0);
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Sqrt"), 0);
    assert_eq!(count(&g, "Div"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count(&g, "LayerNormalization"), 1);
    check_fused_nodes(&g, "LayerNormalization", 3, false, false);
}

/// How many operators the graph has, as the size of the original's `CountOpsInGraph`.
fn operators(graph: &Graph) -> usize {
    let mut ops: Vec<&str> = graph.nodes.iter().map(|n| n.op_type.as_str()).collect();
    ops.sort_unstable();
    ops.dedup();
    ops.len()
}

/// The dimensions of a value of the graph.
fn dims_of(graph: &Graph, value: Option<u32>) -> Vec<Dim> {
    value
        .and_then(|v| graph.value(v))
        .and_then(|v| v.ty.as_ref())
        .and_then(|t| t.shape.as_ref())
        .map(|s| s.dims().to_vec())
        .expect("a value of a known shape")
}

/// The original's loop over the nodes after a layer normalization fusion: each fused node has `inputs` inputs and a
/// scale of one dimension, a bias of the same one when `bias`, and, when `only`, no other node is left.
fn check_fused_nodes(graph: &Graph, op: &str, inputs: usize, bias: bool, only: bool) {
    for node in &graph.nodes {
        if node.op_type != op {
            assert!(!only, "unexpected node {}", node.name);
            continue;
        }
        assert_eq!(node.inputs.len(), inputs, "the inputs of {op}");
        let scale = dims_of(graph, node.inputs[1]);
        assert_eq!(scale.len(), 1, "the scale of {op} has one dimension");
        if bias {
            let bias = dims_of(graph, node.inputs[2]);
            assert_eq!(bias.len(), 1, "the bias of {op} has one dimension");
            assert_eq!(scale[0], bias[0]);
        }
    }
}

/// The original's `BuildLayerNorm`: the layer normalization of a `[2, 3, 3, 3]` input over `reduce1_axes` and
/// `reduce2_axes`, with a `Cast` after the `Sub` and one after the `Div`. Its input of half precision is built in
/// single precision, which the importer turns half precision into, and so are its casts.
fn build_layer_norm(opset: i64, reduce1_axes: &[i64], reduce2_axes: &[i64]) -> Builder {
    const INPUT_SHAPE: [usize; 4] = [2, 3, 3, 3];
    let mut b = Builder::named("layer_norm");
    b.input("data", ty(DataType::F32, &INPUT_SHAPE));
    b.f32_weight("pow_exponent", &[], &[2.0]);
    b.f32_weight("epsilon", &[], &[1e-5]);
    let mut axes: Vec<usize> = reduce1_axes
        .iter()
        .map(|&a| usize::try_from(if a < 0 { a + 4 } else { a }).expect("an axis"))
        .collect();
    axes.sort_unstable();
    let normalized: Vec<usize> = axes.iter().map(|&a| INPUT_SHAPE[a]).collect();
    let size = normalized.iter().product();
    b.f32_weight("weight", &normalized, &vec![1.0; size]);
    b.f32_weight("bias", &normalized, &vec![0.0; size]);
    let node = |b: &mut Builder, name: &str, op: &str, inputs: &[&str], outputs: &[&str]| {
        b.node_in("", opset, name, op, inputs, outputs)
    };
    let reduce = |b: &mut Builder, name: &str, input: &str, axes: &[i64], output: &str| {
        if opset >= 18 {
            let axes_name = format!("{name}_axes");
            let data = axes.iter().flat_map(|a| a.to_le_bytes()).collect();
            b.weight(&axes_name, DataType::I64, &[axes.len()], data);
            node(b, name, "ReduceMean", &[input, &axes_name], &[output]);
        } else {
            let n = node(b, name, "ReduceMean", &[input], &[output]);
            b.attribute(n, "axes", AttrValue::Ints(axes.to_vec()));
        }
    };
    let to_float = i64::from(DataType::F32.format_code());
    reduce(&mut b, "reduce_mean_1", "data", reduce1_axes, "reduce_mean_out_1");
    node(&mut b, "sub", "Sub", &["data", "reduce_mean_out_1"], &["sub_out"]);
    let cast1 = node(&mut b, "cast_1", "Cast", &["sub_out"], &["cast_out_1"]);
    b.attribute(cast1, "to", AttrValue::Int(to_float));
    node(&mut b, "pow", "Pow", &["cast_out_1", "pow_exponent"], &["pow_out"]);
    reduce(&mut b, "reduce_mean_2", "pow_out", reduce2_axes, "reduce_mean_out_2");
    node(&mut b, "add_1", "Add", &["reduce_mean_out_2", "epsilon"], &["add_out_1"]);
    node(&mut b, "sqrt", "Sqrt", &["add_out_1"], &["sqrt_out"]);
    node(&mut b, "div", "Div", &["cast_out_1", "sqrt_out"], &["div_out"]);
    let cast2 = node(&mut b, "cast_2", "Cast", &["div_out"], &["cast_out_2"]);
    b.attribute(cast2, "to", AttrValue::Int(to_float));
    node(&mut b, "mul", "Mul", &["cast_out_2", "weight"], &["mul_out"]);
    node(&mut b, "add_2", "Add", &["mul_out", "bias"], &["add_out_2"]);
    b.output("add_out_2");
    b
}

/// The counts of the original's `LayerNormWithCastFusionTest_5` to `_9`: the whole subgraph, or the one fused node.
fn check_layer_norm_counts(graph: &Graph, fused: bool) {
    let n = usize::from(fused);
    for (op, before) in [
        ("ReduceMean", 2),
        ("Sub", 1),
        ("Cast", 2),
        ("Pow", 1),
        ("Add", 2),
        ("Sqrt", 1),
        ("Div", 1),
        ("Mul", 1),
    ] {
        assert_eq!(count(graph, op), before * (1 - n), "{op}");
    }
    assert_eq!(count(graph, "LayerNormalization"), n);
}

/// The original runs the case at opset 18 with the fusion of level 1 and at opset 14 with that of level 2.
fn check_build_layer_norm(reduce1_axes: &[i64], reduce2_axes: &[i64], fused: bool) {
    for (opset, level) in [(18, Level::L1), (14, Level::L2)] {
        let (mut g, mut w) = infer(build_layer_norm(opset, reduce1_axes, reduce2_axes), opset);
        check_layer_norm_counts(&g, false);
        run_levels(&mut g, &mut w, &[&[&LayerNormFusion::new(level)]]);
        check_layer_norm_counts(&g, fused);
    }
}

#[test]
fn layer_norm_with_cast_fusion_test_5() {
    check_build_layer_norm(&[-1], &[-1], true);
}

#[test]
fn layer_norm_with_cast_fusion_test_6() {
    check_build_layer_norm(&[-2], &[-1], false);
}

#[test]
fn layer_norm_with_cast_fusion_test_7() {
    // Scale and bias of two dimensions are fused only in a build for training.
    check_build_layer_norm(&[-2, -1], &[-1, -2], false);
}

#[test]
fn layer_norm_with_cast_fusion_test_8() {
    check_build_layer_norm(&[-3, -2, -1], &[-1, -2], false);
}

#[test]
fn layer_norm_with_cast_fusion_test_9() {
    check_build_layer_norm(&[2, -1], &[-1, -2], false);
}
