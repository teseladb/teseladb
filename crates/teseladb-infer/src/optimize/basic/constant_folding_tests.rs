// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
// Origin: a408383f7da0a84ad99073d3121698e263df48a660a32d65eee0518be911d601
//! The original's tests of constant folding (026 T285, FR-126, FR-128), with its graphs of `test/testdata/transform`
//! where it reads one and its built graphs where it builds them, and `CseTests.MergeConstants`. The nodes run on the
//! kernels of [`super::test_kernels`]. Left out: the cases of execution providers other than the CPU
//! (`NodesOnDifferentEP`, `UnsupportedFloat16TopK`), those of types the executor has not (float16 TopK, int4
//! `SubByteOutputSizeIsPacked`, the string `StringInitializer`), the graph of a Resize, an operator the executor
//! leaves out (`ForOpsWithMissingOptionalInputs`, here with a Clip), the graphs of quantize and dequantize pairs the
//! inventory leaves out (their behaviour is checked here with built graphs), and the inlining cases that run a whole
//! session over local functions (`IfConstantInlining*`), which are the optimization pipeline's (T296): a built `If` of
//! a constant condition checks the inlining here.

use super::constant_folding::{ConstantFolding, DEFAULT_MAX_OUTPUT_BYTES};
use super::elimination::CommonSubexpressionElimination;
use super::elimination_tests::{
    count, infer, load_declared, load_graph, sorted_names, value_name, weight_read,
};
use super::test_kernels::registry;
use crate::exec::registry::KernelRegistry;
use crate::model::{AttrValue, Graph, Initializer, TensorValue, Weight};
use crate::optimize::graph_edit::weight_i64s;
use crate::optimize::rule::{GraphTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// Steps of the transformer manager.
const STEPS: usize = 5;

fn run(transformers: &[&dyn GraphTransformer], graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    apply_transformers(transformers, graph, weights, STEPS).expect("the transformers apply");
}

fn fold(kernels: &KernelRegistry, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    run(&[&ConstantFolding::new(kernels, false)], graph, weights);
}

fn fold_limited(limit: usize, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false).with_max_output_bytes(limit);
    run(&[&folding], graph, weights);
}

fn i64_bytes(values: &[i64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// The weight that value `name` of `graph` is, with its elements.
fn weight_of<'w, 'd>(
    graph: &Graph,
    weights: &'w [Weight<'d>],
    name: &str,
) -> Option<&'w Weight<'d>> {
    let value = graph.value_id(name)?;
    let init = graph.initializers.iter().find(|i| i.value == value)?;
    weights.get(init.tensor as usize)
}

#[test]
fn constant_folding() {
    let (mut g, mut w) = load_graph(graph_file!("fuse-conv-bn-mul-add-unsqueeze"));
    assert_eq!(count(&g, "Unsqueeze"), 2);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(count(&g, "Unsqueeze"), 0);
}

#[test]
fn constant_folding_copies_aliased_tensor_buffer() {
    let mut b = Builder::named("aliased");
    let values: Vec<f32> = (1..=64u8).map(f32::from).collect();
    b.f32_weight("input", &[64], &values);
    b.node("identity", "Identity", &["input"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, 14);
    assert_eq!(count(&g, "Identity"), 1);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(g.outputs.len(), 1);
    assert_eq!(g.initializers.len(), 1);
    let out = value_name(&g, Some(g.outputs[0])).to_string();
    let weight = weight_of(&g, &w, &out).expect("the output is a weight");
    let read: Vec<f32> =
        weight.data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
    assert_eq!(read, values);
}

#[test]
fn constant_folding_transpose_empty_initializer() {
    let (mut g, mut w) = load_graph(graph_file!("constant_folding_transpose_empty_initializer"));
    assert_eq!(count(&g, "Transpose"), 1);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(count(&g, "Transpose"), 0);
}

/// A subgraph that adds `parent_constant` of the graph around it and a weight of its own, as the original's
/// `ConstantFoldingSubgraph` builds it, or a value `outer` of the graph around it that is not a constant.
fn add_subgraph(main: &mut Builder, outer: &str) -> Graph {
    let mut sub = Builder::named("branch");
    sub.f32_weight("local_constant", &[1], &[1.0]);
    sub.typed(outer, ty(DataType::F32, &[1]));
    sub.node("add", "Add", &[outer, "local_constant"], &["add_out"]);
    sub.node("identity", "Identity", &["add_out"], &["subgraph_out"]);
    sub.output("subgraph_out");
    for n in &mut sub.graph.nodes {
        n.version = 12;
    }
    let offset = u32::try_from(main.weights.len()).expect("an index");
    sub.graph.initializers = sub
        .graph
        .initializers
        .iter()
        .map(|i| Initializer { tensor: i.tensor + offset, ..*i })
        .collect();
    main.weights.extend(sub.weights);
    sub.graph
}

/// The graph of an `If` whose branches add `parent_constant` and a weight of their own, the condition a graph input.
fn if_graph(outer: &str) -> Builder {
    let mut b = Builder::named("main");
    b.f32_weight("parent_constant", &[1], &[1.0]);
    b.input("x", ty(DataType::F32, &[1]));
    b.input("if_in", ty(DataType::Bool, &[1]));
    let node = b.node_in("", 12, "if", "If", &["if_in"], &["if_out"]);
    let then_branch = add_subgraph(&mut b, outer);
    let else_branch = add_subgraph(&mut b, outer);
    b.attribute(node, "then_branch", AttrValue::Graph(then_branch));
    b.attribute(node, "else_branch", AttrValue::Graph(else_branch));
    b.output("if_out");
    b
}

#[test]
fn constant_folding_subgraph() {
    let (mut g, mut w) = infer(if_graph("parent_constant"), 12);
    assert_eq!(count(&g, "Add"), 2);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(count(&g, "Add"), 0);
}

/// The task's case: a subgraph that reads a value of the graph around it that is not a constant is not folded.
#[test]
fn constant_folding_subgraph_reading_a_value_that_is_not_constant() {
    let (mut g, mut w) = infer(if_graph("x"), 12);
    assert_eq!(count(&g, "Add"), 2);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(count(&g, "Add"), 2);
}

#[test]
fn constant_folding_with_shape_to_initializer() {
    let (mut g, mut w) = load_graph(graph_file!("constant_folding_with_shape_to_initializer"));
    assert_eq!((count(&g, "Shape"), count(&g, "MatMul"), count(&g, "Unsqueeze")), (2, 2, 3));
    let kernels = registry();
    let folding =
        ConstantFolding::new(&kernels, false).with_excluded_initializers(&["matmul_weight"]);
    run(&[&folding], &mut g, &mut w);
    assert_eq!((count(&g, "Shape"), count(&g, "MatMul"), count(&g, "Unsqueeze")), (0, 2, 0));
}

#[test]
fn constant_folding_with_scalar_shape_to_initializer() {
    let (mut g, mut w) =
        load_graph(graph_file!("constant_folding_with_scalar_shape_to_initializer"));
    assert_eq!((count(&g, "Shape"), count(&g, "ConstantOfShape"), count(&g, "Add")), (1, 1, 1));
    fold(&registry(), &mut g, &mut w);
    assert_eq!((count(&g, "Shape"), count(&g, "ConstantOfShape"), count(&g, "Add")), (0, 0, 1));
}

/// The original's `ConstantFoldingForOpsWithMissingOptionalInputs` folds a Resize without its optional inputs, an
/// operator the executor leaves out: a Clip of a constant without its optional minimum is folded here, and the
/// Reshape of a graph input after it is not.
#[test]
fn constant_folding_for_ops_with_missing_optional_inputs() {
    let mut b = Builder::named("clip");
    b.input("x", ty(DataType::F32, &[2, 2]));
    b.f32_weight("data", &[4], &[-3.0, 1.0, 5.0, 9.0]);
    b.f32_weight("max", &[], &[4.0]);
    b.node("clip", "Clip", &["data", "", "max"], &["clipped"]);
    b.weight("shape", DataType::I64, &[2], i64_bytes(&[2, 2]));
    b.node("reshape", "Reshape", &["clipped", "shape"], &["reshaped"]);
    b.node("add", "Add", &["x", "reshaped"], &["y"]);
    b.node("reshape_x", "Reshape", &["y", "shape"], &["out"]);
    b.output("out");
    let (mut g, mut w) = infer(b, 13);
    fold(&registry(), &mut g, &mut w);
    assert_eq!((count(&g, "Clip"), count(&g, "Reshape"), count(&g, "Add")), (0, 1, 1));
    let add = g.nodes.iter().find(|n| n.op_type == "Add").expect("the Add");
    assert_eq!(weight_read(&g, &w, add, 1), ("reshaped", 2, vec![-3.0, 1.0, 4.0, 4.0]));
}

#[test]
fn constant_folding_for_ops_with_missing_optional_outputs() {
    let mut b = Builder::named("unique");
    b.weight("input", DataType::I64, &[6], i64_bytes(&[5, 5, 5, 10, 10, 20]));
    b.node_in("", 14, "unique", "Unique", &["input"], &["values", "", "", "counts"]);
    b.output("values");
    b.output("counts");
    let (mut g, mut w) = infer(b, 14);
    assert_eq!(count(&g, "Unique"), 1);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(count(&g, "Unique"), 0);
    assert_eq!(g.outputs.len(), 2);
    let read =
        |name: &str| weight_of(&g, &w, name).and_then(weight_i64s).expect("a weight of int64");
    assert_eq!(read("values"), [5, 10, 20]);
    assert_eq!(read("counts"), [3, 2, 1]);
}

#[test]
fn constant_folding_remove_dangling_input_nodes_to_constant_folded_node() {
    // The executor's inference has no random operators: the graph keeps the types its file declares, and the output of
    // the RandomUniform and of the Add after it take the shape of its `shape` attribute, as the original infers them.
    let (mut g, mut w) = load_declared(graph_file!("constant_folding_remove_dangling_inputs"));
    let random = g.nodes.iter().find(|n| n.op_type == "RandomUniform").expect("the RandomUniform");
    let Some(AttrValue::Ints(dims)) = random.attribute("shape").map(|a| a.value.clone()) else {
        panic!("a shape attribute")
    };
    let dims: Vec<usize> = dims.iter().map(|&d| usize::try_from(d).expect("a size")).collect();
    let random_out = random.outputs[0].expect("an output");
    let add = g.nodes.iter().find(|n| n.op_type == "Add").expect("the Add");
    let add_out = add.outputs[0].expect("an output");
    for v in [random_out, add_out] {
        g.values[v as usize].ty = Some(ty(DataType::F32, &dims));
    }
    assert_eq!((count(&g, "Shape"), count(&g, "Add"), count(&g, "RandomUniform")), (1, 1, 1));
    fold(&registry(), &mut g, &mut w);
    assert_eq!((count(&g, "Shape"), count(&g, "Add"), count(&g, "RandomUniform")), (0, 0, 0));
}

#[test]
fn constant_folding_a_shape_node_deep_in_the_graph() {
    let (mut g, mut w) = load_graph(graph_file!("shape-add"));
    assert_eq!(count(&g, "Shape"), 4);
    fold(&registry(), &mut g, &mut w);
    // The Shape node deep in the graph is folded with its ancestors, and then the Identity that reads it.
    assert!(g.nodes.is_empty(), "{:?}", g.nodes.iter().map(|n| &n.op_type).collect::<Vec<_>>());
}

/// An Expand of a scalar to `dims`, as the original's tests of the limit build it.
fn expand_graph(value: f32, dims: &[i64]) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("expand");
    b.f32_weight("input", &[1], &[value]);
    b.weight("shape", DataType::I64, &[dims.len()], i64_bytes(dims));
    b.node_in("", 14, "expand", "Expand", &["input", "shape"], &["output"]);
    b.output("output");
    infer(b, 14)
}

#[test]
fn constant_folding_output_size_limit() {
    let (mut g, mut w) = expand_graph(1.0, &[1024, 1024]);
    fold_limited(1 << 20, &mut g, &mut w);
    assert_eq!(count(&g, "Expand"), 1);
    let (mut g, mut w) = expand_graph(1.0, &[1024, 1024]);
    fold_limited(8 << 20, &mut g, &mut w);
    assert_eq!(count(&g, "Expand"), 0);
}

/// A ConstantOfShape of `dims` whose value is the element `value` of `dtype`.
fn constant_of_shape_graph(dims: &[i64], dtype: DataType, value: Vec<u8>) -> Builder {
    let mut b = Builder::named("constant_of_shape");
    b.weight("shape", DataType::I64, &[dims.len()], i64_bytes(dims));
    let node = b.node_in("", 14, "cos", "ConstantOfShape", &["shape"], &["output"]);
    b.attribute(
        node,
        "value",
        AttrValue::Tensor(TensorValue::Inline { dtype, dims: vec![1], data: value }),
    );
    b.output("output");
    b
}

#[test]
fn constant_folding_configured_limit_blocks_large_constant_of_shape() {
    let b = constant_of_shape_graph(&[16384, 16384], DataType::F32, 0f32.to_le_bytes().to_vec());
    let (mut g, mut w) = infer(b, 14);
    fold_limited(512 << 20, &mut g, &mut w);
    assert_eq!(count(&g, "ConstantOfShape"), 1);
}

const LARGE_DIM: i64 = 100 * 1024 * 1024;

#[test]
fn constant_folding_constant_of_shape_uses_input_initializer_for_size_check() {
    let b = constant_of_shape_graph(&[LARGE_DIM], DataType::I64, 0i64.to_le_bytes().to_vec());
    let (mut g, mut w) = infer(b, 14);
    fold_limited(256 << 20, &mut g, &mut w);
    assert_eq!(count(&g, "ConstantOfShape"), 1);
}

#[test]
fn constant_folding_constant_of_shape_blocked_when_output_shape_missing() {
    let b = constant_of_shape_graph(&[LARGE_DIM], DataType::I64, 0i64.to_le_bytes().to_vec());
    let (mut g, mut w) = infer(b, 14);
    let out = g.value_id("output").expect("the output");
    if let Some(t) = g.values[out as usize].ty.as_mut() {
        t.shape = None;
    }
    fold_limited(256 << 20, &mut g, &mut w);
    assert_eq!(count(&g, "ConstantOfShape"), 1);
}

#[test]
fn constant_folding_small_output_allowed() {
    let (mut g, mut w) = expand_graph(42.0, &[4, 4]);
    fold_limited(DEFAULT_MAX_OUTPUT_BYTES, &mut g, &mut w);
    assert_eq!(count(&g, "Expand"), 0);
    let weight = weight_of(&g, &w, "output").expect("the output is a weight");
    assert_eq!(weight.dims, [4, 4]);
}

#[test]
fn constant_folding_expand_overflow_dims_skipped() {
    let large = 1i64 << 32;
    let (mut g, mut w) = expand_graph(1.0, &[large, large]);
    fold_limited(DEFAULT_MAX_OUTPUT_BYTES, &mut g, &mut w);
    assert_eq!(count(&g, "Expand"), 1);
}

/// The task's case: a node of constant inputs is replaced by its result, a weight named after its output.
#[test]
fn constant_folding_replaces_a_node_by_its_result() {
    let mut b = Builder::named("add");
    b.input("x", ty(DataType::F32, &[2]));
    b.f32_weight("a", &[2], &[1.0, 2.0]);
    b.f32_weight("b", &[1], &[10.0]);
    b.node("add", "Add", &["a", "b"], &["sum"]);
    b.node("mul", "Mul", &["x", "sum"], &["y"]);
    b.output("y");
    let (mut g, mut w) = infer(b, 13);
    fold(&registry(), &mut g, &mut w);
    assert_eq!((count(&g, "Add"), count(&g, "Mul")), (0, 1));
    let mul = g.nodes.iter().find(|n| n.op_type == "Mul").expect("the Mul");
    assert_eq!(weight_read(&g, &w, mul, 1), ("sum", 1, vec![11.0, 12.0]));
}

/// A node with no kernel is left as it is.
#[test]
fn constant_folding_skips_a_node_without_kernel() {
    let mut b = Builder::named("abs");
    b.f32_weight("a", &[2], &[-1.0, 2.0]);
    b.node("abs", "Abs", &["a"], &["y"]);
    b.output("y");
    let (mut g, mut w) = infer(b, 13);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(count(&g, "Abs"), 1);
}

/// An `If` whose condition is a constant is replaced by the nodes of the branch it takes.
#[test]
fn constant_folding_if_constant_inlining() {
    for (condition, kept) in [(true, "then"), (false, "else")] {
        let mut b = Builder::named("main");
        b.input("x", ty(DataType::F32, &[1]));
        b.weight("cond", DataType::Bool, &[1], vec![u8::from(condition)]);
        let node = b.node_in("", 13, "if", "If", &["cond"], &["if_out"]);
        for branch in ["then", "else"] {
            let mut sub = Builder::named(branch);
            sub.typed("x", ty(DataType::F32, &[1]));
            sub.node(&format!("{branch}_neg"), "Neg", &["x"], &["neg"]);
            sub.node(&format!("{branch}_abs"), "Abs", &["neg"], &["out"]);
            sub.output("out");
            b.attribute(node, &format!("{branch}_branch"), AttrValue::Graph(sub.graph));
        }
        b.output("if_out");
        let (mut g, mut w) = infer(b, 13);
        fold(&registry(), &mut g, &mut w);
        assert_eq!(count(&g, "If"), 0);
        let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, [format!("{kept}_neg"), format!("{kept}_abs")]);
        assert_eq!(sorted_names(&g, &g.outputs), ["if_out"]);
        let abs = &g.nodes[1];
        assert_eq!(value_name(&g, abs.outputs[0]), "if_out");
        assert_eq!(value_name(&g, g.nodes[0].inputs[0]), "x");
    }
}

/// A DequantizeLinear of a constant feeding a Transpose, and the QuantizeLinear after it when `then_quantize`.
fn dequantize_graph(then_quantize: bool) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("qdq");
    b.weight("q", DataType::U8, &[1, 2], vec![3, 5]);
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zero", 1);
    b.node("dq", "DequantizeLinear", &["q", "scale", "zero"], &["dq_out"]);
    b.node("transpose", "Transpose", &["dq_out"], &["u_out"]);
    if then_quantize {
        b.node("quantize", "QuantizeLinear", &["u_out", "scale", "zero"], &["q_out"]);
        b.output("q_out");
    } else {
        b.output("u_out");
    }
    infer(b, 13)
}

#[test]
fn constant_folding_skip_dequantize_linear() {
    let kernels = registry();
    let (mut g, mut w) = dequantize_graph(false);
    run(&[&ConstantFolding::new(&kernels, true)], &mut g, &mut w);
    assert_eq!((count(&g, "DequantizeLinear"), count(&g, "Transpose")), (1, 1));
    let (mut g, mut w) = dequantize_graph(false);
    run(&[&ConstantFolding::new(&kernels, false)], &mut g, &mut w);
    assert_eq!((count(&g, "DequantizeLinear"), count(&g, "Transpose")), (0, 0));
}

/// The original's `ConstantFoldingQDQNodeUnit` on a built graph: a whole unit of dequantize, node and quantize of
/// constants is folded even when dequantize nodes are kept.
#[test]
fn constant_folding_qdq_node_unit() {
    let kernels = registry();
    let (mut g, mut w) = dequantize_graph(true);
    run(&[&ConstantFolding::new(&kernels, true)], &mut g, &mut w);
    let ops = (count(&g, "DequantizeLinear"), count(&g, "Unsqueeze"), count(&g, "QuantizeLinear"));
    assert_eq!(ops, (0, 0, 0));
}

#[test]
fn cse_merge_constants() {
    let (mut g, mut w) = load_graph(graph_file!("cse_merge_constants"));
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    apply_transformers(&[&CommonSubexpressionElimination, &folding], &mut g, &mut w, 1)
        .expect("the transformers apply");
    assert_eq!(g.initializers.len(), 1);
    let ops: Vec<&str> = g.nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(ops, ["Add", "Add"]);
}
