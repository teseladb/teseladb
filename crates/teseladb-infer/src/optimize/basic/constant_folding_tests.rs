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

use std::cell::RefCell;

use super::constant_folding::{ConstantFolding, DEFAULT_MAX_OUTPUT_BYTES};
use super::elimination::CommonSubexpressionElimination;
use super::elimination_tests::{
    count, infer, load_declared, load_graph, sorted_names, value_name, weight_read,
};
use super::test_kernels::registry;
use crate::exec::budget::{Budget, BudgetExceeded, NoDeadline, NotCancelled};
use crate::exec::registry::KernelRegistry;
use crate::model::{AttrValue, Graph, Initializer, Model, Opset, TensorValue, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::weight_i64s;
use crate::optimize::rule::{GraphTransformer, apply_transformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::shape::infer::infer_model;
use crate::tensor::DataType;

mod cases;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// Steps of the transformer manager.
const STEPS: usize = 5;

fn run(transformers: &[&dyn GraphTransformer], graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    // Every copy of the graph with one change ([`crate::optimize::mutation_tests`]) is folded, or refused with an
    // error, into a graph that still passes its checks.
    crate::optimize::mutation_tests::sweep_mutations(graph, weights, &|g, w| {
        let _refused = apply_transformers(transformers, g, w, STEPS);
    });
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
    // An output of 4 MiB against limits of 1 and 8 MiB; under Miri, where that size ran for over 25 minutes, 256 KiB
    // against 64 and 512 KiB. The native run checks both.
    let cases: &[(i64, usize)] =
        if cfg!(miri) { &[(256, 64 << 10)] } else { &[(1024, 1 << 20), (256, 64 << 10)] };
    for &(side, limit) in cases {
        folds_an_expand_within_the_limit(side, limit);
    }
}

/// An Expand of `side × side` floats left alone under `limit` and folded under eight times that.
fn folds_an_expand_within_the_limit(side: i64, limit: usize) {
    let (mut g, mut w) = expand_graph(1.0, &[side, side]);
    fold_limited(limit, &mut g, &mut w);
    assert_eq!(count(&g, "Expand"), 1);
    let (mut g, mut w) = expand_graph(1.0, &[side, side]);
    fold_limited(8 * limit, &mut g, &mut w);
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
fn constant_folding_constant_of_shape_small_outputs() {
    for dims in [&[][..], &[0][..], &[2, 3][..]] {
        let b = constant_of_shape_graph(dims, DataType::F32, 0f32.to_le_bytes().to_vec());
        let (mut g, mut w) = infer(b, 14);
        fold_limited(1024, &mut g, &mut w);
        assert_eq!(count(&g, "ConstantOfShape"), 0, "{dims:?}");
        let weight = weight_of(&g, &w, "output").expect("the output is a weight");
        let want: Vec<usize> = dims.iter().map(|&d| usize::try_from(d).expect("a size")).collect();
        assert_eq!(weight.dims, want);
    }
}

/// The output keeps a stale shape of one element: the size comes from the shape input, whose product overflows.
#[test]
fn constant_folding_skips_overflowing_constant_of_shape() {
    let b = constant_of_shape_graph(&[i64::MAX, 2], DataType::F32, 0f32.to_le_bytes().to_vec());
    let (mut g, mut w) = infer(b, 14);
    let out = g.value_id("output").expect("the output");
    if let Some(t) = g.values[out as usize].ty.as_mut() {
        t.shape = Some(
            crate::tensor::SymbolicShape::new(vec![crate::tensor::Dim::Value(1)]).expect("a shape"),
        );
    }
    fold_limited(1024, &mut g, &mut w);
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

/// `q = a / d` of `i32` weights, `d` holding `divisor`.
fn constant_division(divisor: i32) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("division");
    b.weight("a", DataType::I32, &[2], i32_bytes(&[6, 9]));
    b.weight("d", DataType::I32, &[1], i32_bytes(&[divisor]));
    b.node("div", "Div", &["a", "d"], &["q"]);
    b.output("q");
    infer(b, 13)
}

fn i32_bytes(values: &[i32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// The kernel of a folded node is built with its constant inputs, as the original's execution frame of the optimizer
/// builds it with the constant initializers: an integer Div whose constant divisor holds a 0 refuses to be built, and
/// the node stays; with another divisor it folds.
#[test]
fn constant_folding_builds_the_kernel_with_its_constant_inputs() {
    let (mut g, mut w) = constant_division(0);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(count(&g, "Div"), 1, "a constant divisor of 0 is refused when the kernel is built");

    let (mut g, mut w) = constant_division(3);
    fold(&registry(), &mut g, &mut w);
    assert_eq!(count(&g, "Div"), 0);
    let q = weight_of(&g, &w, "q").expect("the folded output");
    assert_eq!(q.data.as_ref(), i32_bytes(&[2, 3]).as_slice());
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

/// A branch that applies `op` to the value `x` of a graph around it.
fn branch_of_x(name: &str, op: &str) -> Graph {
    let mut sub = Builder::named(name);
    sub.typed("x", ty(DataType::F32, &[1]));
    sub.node_in("", 13, &format!("{name}_op"), op, &["x"], &["r"]);
    sub.output("r");
    sub.graph
}

/// An `If` of a constant condition inside the branch of another `If` folds even when the branch it takes reads a
/// value of the main graph that the outer branch itself does not read (in the original, one of the inner `If`'s
/// implicit inputs): the moved node reads it by name from the outer branch.
#[test]
fn constant_folding_if_constant_inlining_reads_a_value_of_a_scope_further_out() {
    let mut b = Builder::named("main");
    b.input("x", ty(DataType::F32, &[1]));
    b.input("c", ty(DataType::Bool, &[1]));
    b.weight("flag", DataType::Bool, &[1], vec![1]);
    let outer = b.node_in("", 13, "outer", "If", &["c"], &["outer_out"]);
    let mut then_branch = Builder::named("outer_then");
    then_branch.typed("flag", ty(DataType::Bool, &[1]));
    let inner = then_branch.node_in("", 13, "inner", "If", &["flag"], &["inner_out"]);
    then_branch.attribute(inner, "then_branch", AttrValue::Graph(branch_of_x("inner_then", "Neg")));
    then_branch.attribute(inner, "else_branch", AttrValue::Graph(branch_of_x("inner_else", "Abs")));
    then_branch.output("inner_out");
    b.attribute(outer, "then_branch", AttrValue::Graph(then_branch.graph));
    b.attribute(outer, "else_branch", AttrValue::Graph(branch_of_x("outer_else", "Identity")));
    b.output("outer_out");
    let (mut g, mut w) = infer(b, 13);
    fold(&registry(), &mut g, &mut w);

    let outer = g.nodes.iter().find(|n| n.op_type == "If").expect("the outer If stays");
    let Some(AttrValue::Graph(taken)) = outer.attribute("then_branch").map(|a| &a.value) else {
        panic!("a then branch");
    };
    let ops: Vec<&str> = taken.nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(ops, ["Neg"]);
    assert_eq!(value_name(taken, taken.nodes[0].inputs[0]), "x");
    assert_eq!(value_name(taken, taken.nodes[0].outputs[0]), "inner_out");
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

/// A chain of four Adds of constants whose last result a Mul of a graph input reads.
fn add_chain() -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("chain");
    b.input("x", ty(DataType::F32, &[2]));
    b.f32_weight("a", &[2], &[1.0, 2.0]);
    b.f32_weight("one", &[1], &[1.0]);
    let mut previous = "a".to_string();
    for k in 1..=4 {
        let out = format!("c{k}");
        b.node(&format!("add{k}"), "Add", &[&previous, "one"], &[&out]);
        previous = out;
    }
    b.node("mul", "Mul", &["x", &previous], &["y"]);
    b.output("y");
    infer(b, 13)
}

/// The task's case: each folded node counts against the node budget of the job that folds it. When the budget runs
/// out, folding stops with the reason, the nodes folded so far stay folded and the graph is still valid.
#[test]
fn constant_folding_stops_when_the_node_budget_runs_out() {
    let (mut g, mut w) = add_chain();
    let kernels = registry();
    let budget = RefCell::new(Budget::new(&NoDeadline, &NotCancelled).with_node_budget(2));
    let folding = ConstantFolding::new(&kernels, false).with_budget(&budget);
    let error = apply_transformer(&folding, &mut g, &mut w).expect_err("the budget runs out");
    let reason = BudgetExceeded::Nodes { budget: 2 }.to_string();
    assert_eq!(error, OptimizeError::new("ConstantFolding", &reason));
    assert_eq!(budget.borrow().nodes_run(), 2);
    assert_eq!((count(&g, "Add"), count(&g, "Mul")), (2, 1));
    let opsets = vec![Opset { domain: String::new(), version: 13 }];
    let model = Model { opsets, graph: g.clone(), functions: Vec::new() };
    infer_model(&model, &w).expect("the folded graph is valid");
    let mul = g.nodes.iter().find(|n| n.op_type == "Mul").expect("the Mul");
    assert_eq!(value_name(&g, mul.inputs[1]), "c4");
    // With a budget left, the rest folds.
    let budget = RefCell::new(Budget::new(&NoDeadline, &NotCancelled).with_node_budget(2));
    let folding = ConstantFolding::new(&kernels, false).with_budget(&budget);
    apply_transformer(&folding, &mut g, &mut w).expect("the rest folds");
    assert_eq!((count(&g, "Add"), count(&g, "Mul")), (0, 1));
    let mul = g.nodes.iter().find(|n| n.op_type == "Mul").expect("the Mul");
    assert_eq!(weight_read(&g, &w, mul, 1), ("c4", 1, vec![5.0, 6.0]));
}

/// The task's case: inference is redone on the nodes after a fold, as the original's `UpdateShapeInference`. The
/// Clip has no propagation of shape data, so the Reshape of its result has no known sizes when the model is loaded;
/// once the Clip is folded, the Reshape's sizes are inferred, and the Shape of its output folds in the same pass.
#[test]
fn constant_folding_infers_again_after_a_fold() {
    let mut b = Builder::named("reinfer");
    b.input("x", ty(DataType::F32, &[6]));
    b.weight("raw", DataType::I64, &[2], i64_bytes(&[2, 3]));
    b.weight("low", DataType::I64, &[], i64_bytes(&[1]));
    b.node("clip", "Clip", &["raw", "low"], &["shape"]);
    b.node("reshape", "Reshape", &["x", "shape"], &["y"]);
    b.node("shape_of", "Shape", &["y"], &["dims"]);
    b.output("y");
    b.output("dims");
    let (mut g, mut w) = infer(b, 13);
    let y = g.value_id("y").expect("y");
    let dims = |g: &Graph| g.values[y as usize].ty.as_ref().and_then(|t| t.shape.clone());
    assert!(dims(&g).and_then(|s| s.fixed()).is_none(), "{:?}", dims(&g));
    let kernels = registry();
    apply_transformer(&ConstantFolding::new(&kernels, false), &mut g, &mut w).expect("it folds");
    assert_eq!((count(&g, "Clip"), count(&g, "Shape"), count(&g, "Reshape")), (0, 0, 1));
    let y = g.value_id("y").expect("y");
    let shape = g.values[y as usize].ty.as_ref().and_then(|t| t.shape.as_ref());
    assert_eq!(shape.and_then(|s| s.fixed()).map(|s| s.dims().to_vec()), Some(vec![2, 3]));
    assert_eq!(weight_of(&g, &w, "dims").and_then(weight_i64s), Some(vec![2, 3]));
}

/// The Shape of an Add that reads the same Relu twice folds; the removal of the nodes above it, which nothing else
/// reads, meets the Relu once for each input and removes it once.
#[test]
fn constant_folding_removes_a_node_read_twice_above_a_folded_shape() {
    let mut b = Builder::named("twice");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node("relu", "Relu", &["x"], &["r"]);
    b.node("add", "Add", &["r", "r"], &["sum"]);
    b.node("shape_of", "Shape", &["sum"], &["dims"]);
    b.output("dims");
    let (mut g, mut w) = infer(b, 13);
    let kernels = registry();
    fold(&kernels, &mut g, &mut w);
    assert!(g.nodes.is_empty(), "{:?}", g.nodes.iter().map(|n| &n.op_type).collect::<Vec<_>>());
    assert_eq!(weight_of(&g, &w, "dims").and_then(weight_i64s), Some(vec![2, 3]));
}

/// The inference redone after a fold disagrees with the declared rank of the Reshape's output (two sizes in its shape
/// input, three declared): as the original's `MergeShapeInfo` when the inference is not strict, the session option's
/// default, the declared shape gives way to the union of both, which of another rank has no shape, and folding goes on.
#[test]
fn constant_folding_merges_a_disagreeing_inference_leniently() {
    let (mut g, mut w) = load_graph(graph_file!("reshape_fusion_with_graph_inputs"));
    let result = g.value_id("Result").expect("the output");
    assert_eq!(
        g.values[result as usize].ty.as_ref().and_then(|t| t.shape.as_ref()).map(|s| s.rank()),
        Some(3)
    );
    let kernels = registry();
    apply_transformer(&ConstantFolding::new(&kernels, false), &mut g, &mut w)
        .expect("folding goes on");
    assert_eq!(count(&g, "Reshape"), 1);
    let result = g.value_id("Result").expect("the output");
    let ty = g.values[result as usize].ty.as_ref().expect("its type");
    assert_eq!((ty.dtype, ty.shape.as_ref()), (DataType::F32, None));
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

/// Two `EPContext` nodes of the same inputs stay both: the elimination leaves them out, as the original does, while it
/// merges two equal Relu nodes beside them.
#[test]
fn cse_leaves_ep_context_nodes() {
    let mut b = Builder::named("ep");
    b.input("x", ty(DataType::F32, &[2]));
    b.node_in(teseladb_names::ONNX_DOMAIN_CONTRIB, 1, "ep0", "EPContext", &["x"], &["e0"]);
    b.node_in(teseladb_names::ONNX_DOMAIN_CONTRIB, 1, "ep1", "EPContext", &["x"], &["e1"]);
    b.node("relu0", "Relu", &["x"], &["r0"]);
    b.node("relu1", "Relu", &["x"], &["r1"]);
    b.node("add", "Add", &["r0", "r1"], &["sum"]);
    for out in ["e0", "e1", "sum"] {
        b.output(out);
    }
    let (mut g, mut w) = (b.graph, b.weights);
    apply_transformer(&CommonSubexpressionElimination, &mut g, &mut w).expect("it applies");
    let ops: Vec<&str> = g.nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(ops, ["EPContext", "EPContext", "Relu", "Add"]);
}
