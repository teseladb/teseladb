// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of `ReshapeFusion` (026 T287, FR-126, FR-128), with its graphs of `test/testdata/transform`
//! and the graphs it builds. Each case checks the graph the fusion leaves and the shape the Reshape reads.
//!
//! Two cases of the original are not here: `ReshapeFusionOpsetTest` builds its graph with `ConcatTraining`, an
//! operator of training the executor does not have, and is taken with Concat in [`reshape_fusion_opset`];
//! `ReshapeFusionContiguousReshapesWithZeroDimExecution` runs the graph, which is the optimization pipeline's (T296),
//! and the graph it checks is the one of [`reshape_fusion_contiguous_reshapes_with_zero_dim`].

use super::elimination_tests::{count, infer, load_graph, value_name};
use super::fusion::ReshapeFusion;
use crate::model::check::{GraphLimits, check_model};
use crate::model::{AttrValue, Graph, Model, ValueType, Weight};
use crate::optimize::graph_edit::weight_i64s;
use crate::optimize::rule::apply_transformers;
use crate::optimize::tests::{Builder, ty};
use crate::tensor::{DataType, Dim, SymbolicShape};

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// Steps of the transformer manager.
const STEPS: usize = 5;

fn run(graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    apply_transformers(&[&ReshapeFusion], graph, weights, STEPS).expect("the fusion applies");
    let model = Model { opsets: Vec::new(), graph: graph.clone(), functions: Vec::new() };
    check_model(&model, weights.len(), &GraphLimits::default())
        .expect("the graph passes its checks");
}

/// The counts of Shape, Gather, Unsqueeze, Concat and Reshape nodes.
fn ops(g: &Graph) -> [usize; 5] {
    ["Shape", "Gather", "Unsqueeze", "Concat", "Reshape"].map(|op| count(g, op))
}

/// The constant shape the Reshape reads, when it reads one.
fn reshape_shape(g: &Graph, w: &[Weight<'_>]) -> Option<Vec<i64>> {
    let reshape = g.nodes.iter().find(|n| n.op_type == "Reshape").expect("the Reshape");
    let value = reshape.inputs[1].expect("a shape");
    let init = g.initializers.iter().find(|i| i.value == value)?;
    let weight = &w[init.tensor as usize];
    assert_eq!(weight.dtype, DataType::I64);
    weight_i64s(weight)
}

fn fused(bytes: &'static [u8], expected: &[i64]) {
    let (mut g, mut w) = load_graph(bytes);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
    assert_eq!(reshape_shape(&g, &w).as_deref(), Some(expected));
}

#[test]
fn reshape_fusion_test() {
    fused(graph_file!("reshape"), &[0, 0, 12, 64]);
}

#[test]
fn reshape_fusion_one_const_test() {
    fused(graph_file!("reshape_one_const"), &[0, 0, 768]);
}

#[test]
fn reshape_fusion_internal_node_is_output() {
    let (mut g, mut w) = load_graph(graph_file!("reshape_fusion_internal_node_is_graph_output"));
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [1, 1, 0, 0, 1]);
    assert_eq!(reshape_shape(&g, &w), Some(vec![0, 0, -1]));
}

/// A Shape read by two Gather nodes, and a third Gather that is a graph output.
#[test]
fn reshape_fusion_internal_reuse_test() {
    let (mut g, mut w) = load_graph(graph_file!("reshape_fusion_internal_nodes_reused"));
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [1, 1, 0, 0, 1]);
    assert_eq!(reshape_shape(&g, &w), Some(vec![0, 128, 0, 0, -1]));
    let name = |op: &str| g.nodes.iter().find(|n| n.op_type == op).map(|n| n.name.as_str());
    assert_eq!(name("Shape"), Some("shape2"));
    assert_eq!(name("Gather"), Some("gather3"));
}

/// The Shape reads another input than the Reshape, whose shape has nothing in common with it.
#[test]
fn reshape_fusion_graph_inputs_test() {
    let (mut g, mut w) = load_graph(graph_file!("reshape_fusion_with_graph_inputs"));
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [1, 1, 1, 1, 1]);
}

#[test]
fn reshape_fusion_multiple_values_in_initializer_subgraph_test() {
    fused(graph_file!("reshape_fusion_multiple_values_in_initializer_tensor_1"), &[1, 200, -1]);
}

#[test]
fn reshape_fusion_multiple_values_in_initializer_applies_test() {
    fused(graph_file!("reshape_fusion_multiple_values_in_initializer_tensor_2"), &[1, 200, 0]);
}

/// The Shape reads another input whose dimensions are named: the inference of the Gather gives one element.
#[test]
fn reshape_fusion_another_graph_input() {
    let (mut g, mut w) = load_graph(graph_file!("reshape_fusion_input_is_graph_input"));
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
}

/// The Concat reads a weight that is also a graph input, which a caller may replace.
#[test]
fn reshape_fusion_overridable_initializer() {
    let (mut g, mut w) = load_graph(graph_file!("reshape_fusion_overridable_initializer"));
    let before = ops(&g);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), before);
}

#[test]
fn reshape_fusion_concat_subgraph_multiple_outputs() {
    let (mut g, mut w) = load_graph(graph_file!("reshape_fusion_concat_subgraph_multiple_outputs"));
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [3, 1, 1, 0, 1]);
    assert_eq!(count(&g, "Slice"), 1);
    assert_eq!(reshape_shape(&g, &w), Some(vec![0, 0, -1]));
}

fn fused_subgraph(bytes: &'static [u8], removed: &[&str]) {
    let (mut g, mut w) = load_graph(bytes);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
    for op in removed {
        assert_eq!(count(&g, op), 0, "{op}");
    }
    assert_eq!(reshape_shape(&g, &w), Some(vec![0, 0, -1]));
}

#[test]
fn reshape_fusion_concat_subgraph() {
    fused_subgraph(graph_file!("reshape_fusion_concat_subgraph"), &["Slice"]);
}

#[test]
fn reshape_fusion_with_slice1() {
    fused_subgraph(graph_file!("reshape_fusion_with_slice1"), &["Slice"]);
}

#[test]
fn reshape_fusion_concat_subgraph_with_div() {
    fused_subgraph(graph_file!("reshape_fusion_concat_subgraph_div"), &["Slice", "Div", "Squeeze"]);
}

#[test]
fn reshape_fusion_concat_subgraph_with_mul() {
    fused_subgraph(graph_file!("reshape_fusion_concat_subgraph_mul"), &["Slice", "Mul", "Squeeze"]);
}

/// The third input of the Concat is padded to two elements: the fusion does not apply.
#[test]
fn reshape_fusion_concat_subgraph_not_triggered() {
    let (mut g, mut w) = load_graph(graph_file!("reshape_fusion_concat_subgraph_not_triggered"));
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [3, 2, 2, 1, 1]);
    assert_eq!(count(&g, "Slice"), 1);
    assert_eq!(count(&g, "Pad"), 1);
    assert_eq!(reshape_shape(&g, &w), None);
}

#[test]
fn reshape_fusion_distil_bert_test() {
    fused(graph_file!("reshape_fusion_distillbert"), &[0, -1, 2, 4]);
}

fn shape_weight(b: &mut Builder, name: &str, values: &[i64]) {
    let data = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    b.weight(name, DataType::I64, &[values.len()], data);
}

/// Two Reshapes whose second keeps zeros (`allowzero`): merged, the zeros would copy dimensions of the input.
#[test]
fn reshape_fusion_contiguous_reshapes_with_zero_dim() {
    const OPSET: i64 = 21;
    let mut b = Builder::named("zero_dim");
    b.input("X", ty(DataType::F32, &[0, 6, 2]));
    shape_weight(&mut b, "shape1", &[3, 2, -1]);
    shape_weight(&mut b, "shape2", &[0, 0, 3]);
    b.node_in("", OPSET, "reshape1", "Reshape", &["X", "shape1"], &["mid"]);
    let r2 = b.node_in("", OPSET, "reshape2", "Reshape", &["mid", "shape2"], &["Y"]);
    b.attribute(r2, "allowzero", AttrValue::Int(1));
    b.output("Y");
    let (mut g, mut w) = infer(b, OPSET);
    assert_eq!(count(&g, "Reshape"), 2);
    run(&mut g, &mut w);
    assert_eq!(count(&g, "Reshape"), 2);
    let y = g.value(g.outputs[0]).and_then(|v| v.ty.clone()).expect("a type of Y");
    let expected = [0, 0, 3].map(Dim::Value);
    assert_eq!(y.shape.expect("a shape").dims(), expected);
}

/// A Reshape of an empty input and an Unsqueeze after it: the merged shape would have a 0, which copies a dimension of
/// the input, so the two stay.
#[test]
fn reshape_fusion_contiguous_reshapes_to_an_empty_shape() {
    const OPSET: i64 = 21;
    let mut b = Builder::named("empty_shape");
    b.input("X", ty(DataType::F32, &[0, 6, 2]));
    shape_weight(&mut b, "shape1", &[0, 12]);
    shape_weight(&mut b, "axes", &[0]);
    b.node_in("", OPSET, "reshape1", "Reshape", &["X", "shape1"], &["mid"]);
    b.node_in("", OPSET, "unsqueeze", "Unsqueeze", &["mid", "axes"], &["Y"]);
    b.output("Y");
    let (mut g, mut w) = infer(b, OPSET);
    run(&mut g, &mut w);
    assert_eq!((count(&g, "Reshape"), count(&g, "Unsqueeze")), (1, 1));
    assert_eq!(reshape_shape(&g, &w), Some(vec![0, 12]));
}

/// Two Reshapes whose first takes its shape from a Where, which is also a graph output: the Where stays.
#[test]
fn reshape_fusion_contiguous_reshapes_keep_a_shape_producer_that_is_an_output() {
    let (mut g, mut w) = reshapes_with_node_produced_shape(false);
    let where_out = g.nodes.iter().find(|n| n.op_type == "Where").expect("the Where").outputs[0];
    g.outputs.push(where_out.expect("its output"));
    run(&mut g, &mut w);
    assert_eq!((count(&g, "Reshape"), count(&g, "Where")), (1, 1));
}

/// Two Reshapes whose first takes its shape from a Where; with `shared`, an Identity reads the Where too.
fn reshapes_with_node_produced_shape(shared: bool) -> (Graph, Vec<Weight<'static>>) {
    const OPSET: i64 = 18;
    let mut b = Builder::named("node_produced_shape");
    b.input("input", ty(DataType::F32, &[2, 3]));
    b.input("cond", ty(DataType::Bool, &[2]));
    shape_weight(&mut b, "target_shape", &[2, 3]);
    shape_weight(&mut b, "final_shape", &[6]);
    b.node_in(
        "",
        OPSET,
        "where",
        "Where",
        &["cond", "target_shape", "target_shape"],
        &["where_out"],
    );
    if shared {
        b.node_in("", OPSET, "identity", "Identity", &["where_out"], &["shape_output"]);
        b.output("shape_output");
    }
    b.node_in("", OPSET, "reshape1", "Reshape", &["input", "where_out"], &["r1"]);
    b.node_in("", OPSET, "reshape2", "Reshape", &["r1", "final_shape"], &["output"]);
    b.output("output");
    infer(b, OPSET)
}

/// The original's `ReshapeFusionContiguousReshapesWithNodeProducedShape` and
/// `ReshapeFusionContiguousReshapesWithSharedShapeProducer`: the Where that only the first Reshape read goes with it;
/// one the Identity also reads stays.
#[test]
fn reshape_fusion_contiguous_reshapes_with_node_produced_shape() {
    let (mut g, mut w) = reshapes_with_node_produced_shape(false);
    assert_eq!((count(&g, "Reshape"), count(&g, "Where")), (2, 1));
    run(&mut g, &mut w);
    assert_eq!((count(&g, "Reshape"), count(&g, "Where")), (1, 0));
    assert_eq!(reshape_shape(&g, &w), Some(vec![6]));
    let (mut g, mut w) = reshapes_with_node_produced_shape(true);
    run(&mut g, &mut w);
    assert_eq!((count(&g, "Reshape"), count(&g, "Where"), count(&g, "Identity")), (1, 1, 1));
}

#[test]
fn reshape_fusion_contiguous_reshape() {
    const OPSET: i64 = 18;
    let mut b = Builder::named("contiguous");
    b.input("input", ty(DataType::F32, &[8, 16, 32]));
    shape_weight(&mut b, "shape1", &[2, 4, 16, 32]);
    shape_weight(&mut b, "shape2", &[2, 64, 32]);
    shape_weight(&mut b, "axes", &[1]);
    b.node_in("", OPSET, "reshape1", "Reshape", &["input", "shape1"], &["r1"]);
    b.node_in("", OPSET, "reshape2", "Reshape", &["r1", "shape2"], &["r2"]);
    b.node_in("", OPSET, "unsqueeze", "Unsqueeze", &["r2", "axes"], &["u"]);
    b.node_in("", OPSET, "identity", "Identity", &["u"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, OPSET);
    assert_eq!((count(&g, "Reshape"), count(&g, "Unsqueeze")), (2, 1));
    run(&mut g, &mut w);
    assert_eq!((count(&g, "Reshape"), count(&g, "Unsqueeze")), (1, 0));
    assert_eq!(reshape_shape(&g, &w), Some(vec![2, 1, 64, 32]));
    let reshape = g.nodes.iter().find(|n| n.op_type == "Reshape").expect("the Reshape");
    assert_eq!(value_name(&g, reshape.inputs[0]), "input");
    assert_eq!(value_name(&g, reshape.outputs[0]), "u");
}

/// `Add -> Shape -> Gather(0), Gather(1) -> Unsqueeze -> Concat(.., 16, 64) -> Reshape(Add)`, as the original's
/// `ReshapeFusionOpsetTest` with a Concat; `shape_range` gives the Shape a `start` and `end`.
fn opset_case(opset: i64, shape_range: Option<(i64, i64)>) -> (Graph, Vec<Weight<'static>>) {
    const BATCH: usize = 64;
    const SEQUENCE: usize = 1024;
    const HIDDEN: usize = 1024;
    let mut b = Builder::named("reshape_opset");
    b.input("input0", ty(DataType::F32, &[BATCH, SEQUENCE, HIDDEN]));
    b.input("input1", ty(DataType::F32, &[HIDDEN]));
    b.weight("scalar_0", DataType::I64, &[], 0i64.to_le_bytes().to_vec());
    b.weight("scalar_1", DataType::I64, &[], 1i64.to_le_bytes().to_vec());
    shape_weight(&mut b, "one_0", &[0]);
    shape_weight(&mut b, "one_16", &[16]);
    shape_weight(&mut b, "one_64", &[64]);
    b.node_in("", opset, "add", "Add", &["input0", "input1"], &["add_out"]);
    let shape = b.node_in("", opset, "shape", "Shape", &["add_out"], &["shape_out"]);
    match shape_range {
        Some((start, end)) => {
            b.attribute(shape, "start", AttrValue::Int(start));
            b.attribute(shape, "end", AttrValue::Int(end));
        }
        None if opset >= 15 => b.attribute(shape, "start", AttrValue::Int(0)),
        None => {}
    }
    b.node_in("", opset, "gather0", "Gather", &["shape_out", "scalar_0"], &["g0"]);
    b.node_in("", opset, "gather1", "Gather", &["shape_out", "scalar_1"], &["g1"]);
    for (g, u) in [("g0", "u0"), ("g1", "u1")] {
        if opset >= 13 {
            b.node_in("", opset, u, "Unsqueeze", &[g, "one_0"], &[u]);
        } else {
            let n = b.node_in("", opset, u, "Unsqueeze", &[g], &[u]);
            b.attribute(n, "axes", AttrValue::Ints(vec![0]));
        }
    }
    let concat =
        b.node_in("", opset, "concat", "Concat", &["u0", "u1", "one_16", "one_64"], &["c"]);
    b.attribute(concat, "axis", AttrValue::Int(0));
    b.node_in("", opset, "reshape", "Reshape", &["add_out", "c"], &["out"]);
    b.output("out");
    if shape_range.is_some() {
        // The Gather of index 1 reads a shape of one element, which the inference refuses; the original runs this
        // case with the inference not strict. The graph keeps the types of its inputs.
        return (b.graph, b.weights);
    }
    infer(b, opset)
}

#[test]
fn reshape_fusion_opset() {
    let mut opsets = vec![11, 12, 13, 14, 15, 18, 19, 21, 23, 24, 25];
    opsets.retain(|&o| o <= crate::onnx::MAX_STANDARD_OPSET);
    if !opsets.contains(&crate::onnx::MAX_STANDARD_OPSET) {
        opsets.push(crate::onnx::MAX_STANDARD_OPSET);
    }
    for opset in opsets {
        let (mut g, mut w) = opset_case(opset, None);
        assert_eq!(ops(&g), [1, 2, 2, 1, 1], "opset {opset}");
        run(&mut g, &mut w);
        assert_eq!(ops(&g), [0, 0, 0, 0, 1], "opset {opset}");
        assert_eq!(count(&g, "Add"), 1);
        assert_eq!(reshape_shape(&g, &w), Some(vec![0, 0, 16, 64]), "opset {opset}");
        if opset >= 15 {
            // A Shape of part of the dimensions does not fuse.
            let (mut g, mut w) = opset_case(opset, Some((1, 2)));
            run(&mut g, &mut w);
            assert_eq!(ops(&g), [1, 2, 2, 1, 1], "opset {opset}");
        }
    }
}

fn symbolic(dims: &[Dim]) -> ValueType {
    ValueType {
        dtype: DataType::F32,
        shape: Some(SymbolicShape::new(dims.to_vec()).expect("a shape")),
    }
}

fn param(name: &str) -> Dim {
    Dim::Param(name.to_string())
}

/// `Shape(shape_of) -> Gather(0) -> Unsqueeze -> Concat(unsqueeze, rest...) -> Reshape(root)`, at opset 14.
fn shape_of_other(
    mut b: Builder,
    shape_of: &str,
    root: &str,
    rest: &[(&str, i64)],
) -> (Graph, Vec<Weight<'static>>) {
    const OPSET: i64 = 14;
    b.weight("scalar_0", DataType::I64, &[], 0i64.to_le_bytes().to_vec());
    shape_weight(&mut b, "axes", &[0]);
    let mut concat_inputs = vec!["u"];
    for (name, value) in rest {
        shape_weight(&mut b, name, &[*value]);
        concat_inputs.push(name);
    }
    b.node_in("", OPSET, "shape", "Shape", &[shape_of], &["s"]);
    b.node_in("", OPSET, "gather", "Gather", &["s", "scalar_0"], &["g"]);
    b.node_in("", OPSET, "unsqueeze", "Unsqueeze", &["g", "axes"], &["u"]);
    let concat = b.node_in("", OPSET, "concat", "Concat", &concat_inputs, &["c"]);
    b.attribute(concat, "axis", AttrValue::Int(0));
    b.node_in("", OPSET, "reshape", "Reshape", &[root, "c"], &["out"]);
    b.output("out");
    infer(b, OPSET)
}

/// The Shape reads a value whose dimensions have the names of the Reshape's input.
#[test]
fn reshape_fusion_dim_param_match() {
    let mut b = Builder::named("dim_param");
    let dims = [param("batch_size"), param("sequence_length")];
    b.input("input_ids", symbolic(&dims));
    b.input("position_ids", symbolic(&dims));
    let (mut g, mut w) = shape_of_other(b, "input_ids", "position_ids", &[("minus_one", -1)]);
    assert_eq!(ops(&g), [1, 1, 1, 1, 1]);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
}

/// The Shape reads a value of another shape whose gathered dimension has the name of the Reshape's input's.
#[test]
fn reshape_fusion_cross_tensor_dim_match() {
    const PRE: usize = 768;
    const POST: usize = 2304;
    let mut b = Builder::named("cross_tensor");
    b.input("pre_proj", symbolic(&[param("batch_size"), param("seq_len"), Dim::Value(PRE)]));
    b.input("post_proj", symbolic(&[param("batch_size"), param("seq_len"), Dim::Value(POST)]));
    let rest = [("minus_one", -1), ("three", 3), ("heads", 256)];
    let (mut g, mut w) = shape_of_other(b, "pre_proj", "post_proj", &rest);
    assert_eq!(ops(&g), [1, 1, 1, 1, 1]);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
}

/// The Shape reads the input of the GlobalAveragePool whose output the Reshape reads, and takes the batch.
#[test]
fn reshape_fusion_global_average_pool_passthrough() {
    let mut b = Builder::named("pool");
    b.input("input", ty(DataType::F32, &[1, 1280, 7, 7]));
    b.node_in("", 14, "pool", "GlobalAveragePool", &["input"], &["pool_out"]);
    let (mut g, mut w) = shape_of_other(b, "input", "pool_out", &[("minus_one", -1)]);
    assert_eq!(ops(&g), [1, 1, 1, 1, 1]);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
    assert_eq!(count(&g, "GlobalAveragePool"), 1);
}

/// A GlobalAveragePool of another input than the one the Shape reads, of other dimensions: no fusion.
#[test]
fn reshape_fusion_global_average_pool_of_another_input() {
    let mut b = Builder::named("pool_other");
    b.input("input", ty(DataType::F32, &[2, 1280, 7, 7]));
    b.input("other", ty(DataType::F32, &[4, 5, 7, 7]));
    b.node_in("", 14, "pool", "GlobalAveragePool", &["input"], &["pool_out"]);
    let (mut g, mut w) = shape_of_other(b, "other", "pool_out", &[("minus_one", -1)]);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [1, 1, 1, 1, 1]);
}

/// The pieces of the DistilBert pattern: `x -> Identity -> v`, a Shape of `v` (of no known shape) whose dimension 0
/// goes to the Concat, and `Reshape(Add(MatMul(matmul_input, w), bias), concat)`.
struct Linear {
    matmul_input: &'static str,
    w_dims: &'static [usize],
    bias: Option<&'static [usize]>,
    reshape_reads_add: bool,
}

const LINEAR: Linear =
    Linear { matmul_input: "v", w_dims: &[4, 4], bias: Some(&[4]), reshape_reads_add: true };

fn linear_case(c: &Linear) -> (Graph, Vec<Weight<'static>>) {
    const OPSET: i64 = 14;
    let mut b = Builder::named("linear");
    b.input("x", ty(DataType::F32, &[2, 3, 4]));
    b.node_in("", OPSET, "before", "Identity", &["x"], &["v"]);
    b.node_in("", OPSET, "other", "Identity", &["x"], &["v2"]);
    let w_count: usize = c.w_dims.iter().product();
    b.f32_weight("w", c.w_dims, &vec![0.5; w_count]);
    match c.bias {
        Some(dims) => {
            let n: usize = dims.iter().product();
            b.f32_weight("bias", dims, &vec![0.25; n]);
        }
        None => {
            b.input("bias", ty(DataType::F32, &[4]));
        }
    }
    b.node_in("", OPSET, "matmul", "MatMul", &[c.matmul_input, "w"], &["mm"]);
    b.node_in("", OPSET, "add", "Add", &["mm", "bias"], &["a"]);
    let (g0, w0) = shape_of_other(
        b,
        "v",
        if c.reshape_reads_add { "a" } else { "mm" },
        &[("minus_one", -1), ("four", 4)],
    );
    // The Shape's input has no known shape: only the pattern says which dimension it takes.
    let mut g = g0;
    let v = g.value_id("v").expect("v");
    g.values[v as usize].ty = None;
    (g, w0)
}

#[test]
fn reshape_fusion_distil_bert_linear_subgraph() {
    let (mut g, mut w) = linear_case(&LINEAR);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
    assert_eq!(reshape_shape(&g, &w), Some(vec![0, -1, 4]));
    // A MatMul of a graph input is taken as the original takes it.
    let (mut g, mut w) = linear_case(&Linear { matmul_input: "x", ..LINEAR });
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
}

/// How the Slice of [`squeezed_slice`] gets its starts and ends.
#[derive(Clone, Copy, Debug)]
enum SliceBounds {
    /// Attributes, at opset 9.
    Attributes(i64, i64),
    /// Constant inputs at opset 14, with the axes and steps written by Identity nodes: three input edges.
    InputsWithEdges(i64, i64),
    /// Constant inputs at opset 14 and nothing else: the original reads the attributes then, which it has none of.
    Inputs(i64, i64),
}

/// `X (no shape) -> Shape -> Slice -> Squeeze -> [Div] -> Unsqueeze(0) -> Concat(.., [4]) -> Reshape(X)`: the
/// inference cannot give the Squeeze one element, so the fusion matches the Slice of one element itself. The Shape
/// reads `Y` instead of X with `other_root`.
fn squeezed_slice(
    bounds: SliceBounds,
    div: bool,
    other_root: bool,
) -> (Graph, Vec<Weight<'static>>) {
    let opset = if matches!(bounds, SliceBounds::Attributes(..)) { 9 } else { 14 };
    let mut b = Builder::named("squeezed_slice");
    let unknown = ValueType { dtype: DataType::F32, shape: None };
    b.input("X", unknown.clone());
    b.input("Y", unknown);
    shape_weight(&mut b, "four", &[4]);
    b.node_in("", opset, "shape", "Shape", &[if other_root { "Y" } else { "X" }], &["s"]);
    match bounds {
        SliceBounds::Attributes(start, end) => {
            let slice = b.node_in("", opset, "slice", "Slice", &["s"], &["sl"]);
            b.attribute(slice, "starts", AttrValue::Ints(vec![start]));
            b.attribute(slice, "ends", AttrValue::Ints(vec![end]));
        }
        SliceBounds::InputsWithEdges(start, end) => {
            shape_weight(&mut b, "starts", &[start]);
            shape_weight(&mut b, "ends", &[end]);
            shape_weight(&mut b, "axes_w", &[0]);
            shape_weight(&mut b, "steps_w", &[1]);
            b.node_in("", opset, "axes_id", "Identity", &["axes_w"], &["axes"]);
            b.node_in("", opset, "steps_id", "Identity", &["steps_w"], &["steps"]);
            let inputs = ["s", "starts", "ends", "axes", "steps"];
            b.node_in("", opset, "slice", "Slice", &inputs, &["sl"]);
        }
        SliceBounds::Inputs(start, end) => {
            shape_weight(&mut b, "starts", &[start]);
            shape_weight(&mut b, "ends", &[end]);
            b.node_in("", opset, "slice", "Slice", &["s", "starts", "ends"], &["sl"]);
        }
    }
    b.node_in("", opset, "squeeze", "Squeeze", &["sl"], &["sq"]);
    let unsqueezed = if div {
        b.weight("two", DataType::I64, &[], 2i64.to_le_bytes().to_vec());
        b.node_in("", opset, "div", "Div", &["sq", "two"], &["d"]);
        "d"
    } else {
        "sq"
    };
    if opset < 13 {
        let u = b.node_in("", opset, "unsqueeze", "Unsqueeze", &[unsqueezed], &["u"]);
        b.attribute(u, "axes", AttrValue::Ints(vec![0]));
    } else {
        shape_weight(&mut b, "axes0", &[0]);
        b.node_in("", opset, "unsqueeze", "Unsqueeze", &[unsqueezed, "axes0"], &["u"]);
    }
    let concat = b.node_in("", opset, "concat", "Concat", &["u", "four"], &["c"]);
    b.attribute(concat, "axis", AttrValue::Int(0));
    b.node_in("", opset, "reshape", "Reshape", &["X", "c"], &["out"]);
    b.output("out");
    infer(b, opset)
}

/// The original's `Match_One_Element_Output_Subgraph_2`: the inference leaves the Squeeze of an input of unknown rank
/// without a shape, and the Slice of one element (the last one, or one of starts and ends next to each other) is
/// matched by its bounds.
#[test]
fn reshape_fusion_squeezed_slice_of_one_element() {
    const END: i64 = i32::MAX as i64;
    for (bounds, div) in [
        (SliceBounds::Attributes(-1, END), false),
        (SliceBounds::Attributes(-1, END), true),
        (SliceBounds::Attributes(2, 1), false),
        (SliceBounds::InputsWithEdges(1, 2), false),
        (SliceBounds::InputsWithEdges(1, 2), true),
    ] {
        let (mut g, mut w) = squeezed_slice(bounds, div, false);
        let sq = g.value_id("sq").expect("sq");
        assert!(g.values[sq as usize].ty.as_ref().is_none_or(|t| t.shape.is_none()), "{bounds:?}");
        run(&mut g, &mut w);
        assert_eq!(count(&g, "Concat"), 0, "{bounds:?} {div}");
        assert_eq!(reshape_shape(&g, &w), Some(vec![-1, 4]), "{bounds:?} {div}");
    }
}

#[test]
fn reshape_fusion_squeezed_slice_refusals() {
    for (bounds, other_root) in [
        (SliceBounds::Attributes(0, 2), false),
        (SliceBounds::Attributes(-2, i64::from(i32::MAX)), false),
        (SliceBounds::Attributes(-1, 5), false),
        (SliceBounds::Attributes(-1, i64::from(i32::MAX)), true),
        (SliceBounds::InputsWithEdges(0, 3), false),
        (SliceBounds::Inputs(1, 2), false),
    ] {
        let (mut g, mut w) = squeezed_slice(bounds, false, other_root);
        run(&mut g, &mut w);
        assert_eq!(count(&g, "Concat"), 1, "{bounds:?} {other_root}");
    }
    // Starts and ends of two elements.
    let (mut g, mut w) = squeezed_slice(SliceBounds::Attributes(-1, 1), false, false);
    let slice = g.nodes.iter_mut().find(|n| n.op_type == "Slice").expect("the Slice");
    for attribute in &mut slice.attributes {
        attribute.value = AttrValue::Ints(vec![0, 1]);
    }
    run(&mut g, &mut w);
    assert_eq!(count(&g, "Concat"), 1);
}

/// The graph of [`shape_of_other`] with the type of the Unsqueeze's output taken away, as a graph whose inference did
/// not reach it: a Gather of one index of a Shape of another value is then taken as the dimension that is left.
#[test]
fn reshape_fusion_gather_of_one_index_without_the_type_of_the_unsqueeze() {
    let mut b = Builder::named("untyped_unsqueeze");
    b.input("input", ty(DataType::F32, &[2, 3]));
    b.input("other", ty(DataType::F32, &[4, 5, 6]));
    let (mut g, mut w) = shape_of_other(b, "other", "input", &[("three", 3)]);
    let u = g.value_id("u").expect("u");
    g.values[u as usize].ty = None;
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 0, 0, 1]);
    assert_eq!(reshape_shape(&g, &w), Some(vec![-1, 3]));
}

/// `Unsqueeze(n, axes) -> Concat(u, [4]) -> Reshape(X)` with `n` a scalar input and no type of `u`: an Unsqueeze on
/// axis 0 of one element is the dimension that is left; on axis 1 it is not.
#[test]
fn reshape_fusion_unsqueeze_of_one_element_without_its_type() {
    for (axis, fused) in [(0, true), (1, false)] {
        const OPSET: i64 = 14;
        let mut b = Builder::named("untyped_unsqueeze_of_scalar");
        b.input("X", ty(DataType::F32, &[2, 4]));
        b.input("n", ty(DataType::I64, &[]));
        shape_weight(&mut b, "axes", &[axis]);
        shape_weight(&mut b, "four", &[4]);
        b.node_in("", OPSET, "unsqueeze", "Unsqueeze", &["n", "axes"], &["u"]);
        let concat = b.node_in("", OPSET, "concat", "Concat", &["u", "four"], &["c"]);
        b.attribute(concat, "axis", AttrValue::Int(0));
        b.node_in("", OPSET, "reshape", "Reshape", &["X", "c"], &["out"]);
        b.output("out");
        let (mut g, mut w) = (b.graph, b.weights);
        run(&mut g, &mut w);
        assert_eq!(count(&g, "Concat") == 0, fused, "axis {axis}");
    }
}

/// The built graphs of the linear pattern and of the opset case through the mutations of
/// [`crate::optimize::mutation_tests`].
#[test]
fn reshape_fusion_built_graphs_refuse_or_keep_valid_every_malformed_graph() {
    use crate::optimize::mutation_tests::{check_mutations, fewer_nodes};
    let fuse = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        // A copy the fusion refuses with an error is refused as well.
        let _refused = apply_transformers(&[&ReshapeFusion], g, w, STEPS);
    };
    let builds: [&dyn Fn() -> (Graph, Vec<Weight<'static>>); 2] =
        [&|| linear_case(&LINEAR), &|| opset_case(14, None)];
    for build in builds {
        let outcome = check_mutations(build, &fuse, &fewer_nodes, true);
        assert!(outcome.refused > 0, "{outcome:?}");
    }
}

#[test]
fn reshape_fusion_distil_bert_linear_subgraph_refusals() {
    for c in [
        Linear { matmul_input: "v2", ..LINEAR },
        Linear { reshape_reads_add: false, ..LINEAR },
        Linear { bias: None, ..LINEAR },
        Linear { bias: Some(&[1, 4]), ..LINEAR },
        Linear { w_dims: &[4, 1], ..LINEAR },
    ] {
        let (mut g, mut w) = linear_case(&c);
        run(&mut g, &mut w);
        assert_eq!(ops(&g), [1, 1, 1, 1, 1], "{}", c.matmul_input);
    }
}

/// A gathered dimension of [`gathered`]: the Shape reads `S` of `shape_of`, the Reshape reads `R` of `root`, or the
/// output of a GlobalAveragePool of `S` (of type `root`) with `pool`.
struct Gathered<'a> {
    shape_of: &'a [usize],
    root: &'a [usize],
    pool: bool,
    /// A constant first input of the Concat of this one value.
    prefix: Option<i64>,
    /// The indices of the Gather: a scalar of one value, or a vector of these.
    indices: &'a [i64],
}

/// `Shape(S) -> Gather -> Unsqueeze(0) -> Concat([prefix,] u) -> Reshape(root)`, built without inferred types; the
/// Concat count and the shape the Reshape reads once fused.
fn gathered(c: &Gathered<'_>) -> (usize, Option<Vec<i64>>) {
    const OPSET: i64 = 14;
    let mut b = Builder::named("gathered");
    b.input("S", ty(DataType::F32, c.shape_of));
    let root = if c.pool {
        b.typed("pool_out", ty(DataType::F32, c.root));
        b.node_in("", OPSET, "pool", "GlobalAveragePool", &["S"], &["pool_out"]);
        "pool_out"
    } else {
        b.input("R", ty(DataType::F32, c.root));
        "R"
    };
    match c.indices {
        [one] => b.weight("indices", DataType::I64, &[], one.to_le_bytes().to_vec()),
        many => {
            shape_weight(&mut b, "indices", many);
            0
        }
    };
    shape_weight(&mut b, "axes", &[0]);
    b.node_in("", OPSET, "shape", "Shape", &["S"], &["s"]);
    b.node_in("", OPSET, "gather", "Gather", &["s", "indices"], &["g"]);
    b.node_in("", OPSET, "unsqueeze", "Unsqueeze", &["g", "axes"], &["u"]);
    let mut concat_inputs = vec!["u"];
    if let Some(p) = c.prefix {
        shape_weight(&mut b, "prefix", &[p]);
        concat_inputs.insert(0, "prefix");
    }
    let concat = b.node_in("", OPSET, "concat", "Concat", &concat_inputs, &["c"]);
    b.attribute(concat, "axis", AttrValue::Int(0));
    b.node_in("", OPSET, "reshape", "Reshape", &[root, "c"], &["out"]);
    b.output("out");
    let (mut g, mut w) = (b.graph, b.weights);
    run(&mut g, &mut w);
    (count(&g, "Concat"), reshape_shape(&g, &w))
}

/// The gathered dimension is copied (0) when the Shape's input has it too, and is the one left (-1) otherwise: a
/// GlobalAveragePool whose input keeps the channels, a Shape of a scalar, or of a value of more dimensions than the
/// Reshape's input. A Gather of two indices is no dimension.
#[test]
fn reshape_fusion_gathered_dimension_of_another_value() {
    let pool = Gathered {
        shape_of: &[1, 1280, 7, 7],
        root: &[1, 1280, 1, 1],
        pool: true,
        prefix: Some(1),
        indices: &[1],
    };
    assert_eq!(gathered(&pool), (0, Some(vec![1, 0])));
    let scalar =
        Gathered { shape_of: &[], root: &[2, 3], pool: false, prefix: None, indices: &[0] };
    assert_eq!(gathered(&scalar), (0, Some(vec![-1])));
    let longer =
        Gathered { shape_of: &[2, 3, 4], root: &[5], pool: false, prefix: Some(1), indices: &[1] };
    assert_eq!(gathered(&longer), (0, Some(vec![1, -1])));
    let two = Gathered { indices: &[0, 1], ..longer };
    assert_eq!(gathered(&two).0, 1);
}

/// `Unsqueeze(Div(n, 2), 0) -> Concat(u, [4]) -> Reshape(X)` with `n` a scalar and no types after it: the Div of one
/// element is the dimension that is left.
#[test]
fn reshape_fusion_unsqueeze_of_a_div_of_one_element() {
    const OPSET: i64 = 14;
    let mut b = Builder::named("div_of_scalar");
    b.input("X", ty(DataType::F32, &[2, 4]));
    b.input("n", ty(DataType::I64, &[]));
    b.weight("two", DataType::I64, &[], 2i64.to_le_bytes().to_vec());
    shape_weight(&mut b, "axes", &[0]);
    shape_weight(&mut b, "four", &[4]);
    b.node_in("", OPSET, "div", "Div", &["n", "two"], &["d"]);
    b.node_in("", OPSET, "unsqueeze", "Unsqueeze", &["d", "axes"], &["u"]);
    let concat = b.node_in("", OPSET, "concat", "Concat", &["u", "four"], &["c"]);
    b.attribute(concat, "axis", AttrValue::Int(0));
    b.node_in("", OPSET, "reshape", "Reshape", &["X", "c"], &["out"]);
    b.output("out");
    let (mut g, mut w) = (b.graph, b.weights);
    run(&mut g, &mut w);
    assert_eq!(count(&g, "Concat"), 0);
    assert_eq!(reshape_shape(&g, &w), Some(vec![-1, 4]));
}
