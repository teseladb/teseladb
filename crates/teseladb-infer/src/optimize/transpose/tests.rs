// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's tests of the transpose optimizer (026 T291, FR-126, FR-128): transposes that cancel, that move down
//! through the operators the optimizer has a handler for, and that are absorbed into an operator. The cases of built
//! graphs are generated from the original's test file by the lane's translator, one file per family of operators.
//!
//! The original builds each graph with its test model builder, optimizes it at the level of the optimizer for each
//! opset of the case, and checks the cost of the transposes left (one for each dimension that is not 1, five for a
//! transpose of unknown shape) or the operators left. It also runs the graph before and after on the inputs it feeds
//! and compares the results within the case's tolerance; that comparison is in the pipeline's tests
//! (`teseladb-infer-ops/tests/pipeline/transpose.rs`), which has the operator kernels and includes these same case
//! files with a `TestBuilder` and a `check` of the same signatures. Here every optimized graph also passes the check
//! of structure of the load and the inference of types again (a value the optimizer moved keeps the type and shape it
//! has), and every input of a case has a feed that fits the shape it declares.

use super::TransposeOptimizer;
use crate::model::check::{GraphLimits, check_model};
use crate::model::{AttrValue, Graph, Model, Opset, ValueType, Weight};
use crate::optimize::rule::{GraphTransformer, apply_transformers};
use crate::optimize::tests::Builder;
use crate::shape::infer_model;
use crate::tensor::{DataType, Dim, SymbolicShape};

mod arg_softmax;
mod broadcast;
mod by_hand;
mod cancel;
mod core_chains;
mod core_direct;
mod cpu;
mod graph_files;
mod handlers_direct;
mod handlers_more_cases;
mod helpers;
mod optimize_direct;
mod quantize;
mod reduce;
mod reshape;
mod reshape_direct;
mod reuse;
mod shape;
mod slice_gather_tile;
mod split_concat_pad;
mod squeeze;
mod util_direct;

use helpers::*;

/// The steps of the original's transformer manager.
const STEPS: usize = 5;

/// A missing optional input, as the original's empty `NodeArg`.
const EMPTY: u32 = u32::MAX;

/// The original's own domain.
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// The tensor an input of a case is fed: its shape and its values, or the range of its random values.
struct Feed {
    input: u32,
    dims: Vec<usize>,
    values: Option<usize>,
}

/// Builds the graph of a case as the original's test model builder: values named in order of creation.
pub(super) struct TestBuilder {
    b: Builder,
    opset: i64,
    next: usize,
    feeds: Vec<Feed>,
}

impl TestBuilder {
    fn new(opset: i64) -> TestBuilder {
        TestBuilder { b: Builder::named("graph"), opset, next: 0, feeds: Vec::new() }
    }

    /// The standard opset of the model.
    fn opset(&self) -> i64 {
        self.opset
    }

    fn fresh(&mut self, base: &str) -> String {
        self.next += 1;
        format!("{base}_{}", self.next)
    }

    /// A graph input of an element type and a shape: `None` for an unknown rank, -1 for an unknown dimension.
    fn input(&mut self, dtype: DataType, dims: Option<&[i64]>) -> u32 {
        let name = self.fresh("input");
        let shape = dims.map(|d| {
            let dims =
                d.iter().map(|&x| usize::try_from(x).map_or(Dim::Unknown, Dim::Value)).collect();
            SymbolicShape::new(dims).expect("a shape")
        });
        self.b.input(&name, ValueType { dtype, shape })
    }

    /// An input fed with random values from `low` to `high`, of the shape `dims`.
    fn feed_range(&mut self, input: u32, dims: &[usize], low: f64, high: f64) {
        assert!(low <= high, "a range of values");
        self.feeds.push(Feed { input, dims: dims.to_vec(), values: None });
    }

    /// An input fed with `values`, of the shape `dims`.
    fn feed_values(&mut self, input: u32, dims: &[usize], values: &[f64]) {
        self.feeds.push(Feed { input, dims: dims.to_vec(), values: Some(values.len()) });
    }

    /// The tolerances of the comparison of results, which only the pipeline's tests run.
    fn tolerance(&mut self, atol: f64, rtol: f64) {
        assert!(atol >= 0.0 && rtol >= 0.0, "tolerances");
    }

    /// The case only initializes its session, as the original's: the pipeline's tests then run neither graph. Here
    /// nothing runs in any case.
    fn initialize_only(&mut self) {}

    /// A value between two nodes.
    fn intermediate(&mut self) -> u32 {
        let name = self.fresh("intermediate");
        self.b.value(&name)
    }

    /// A graph output.
    fn output(&mut self) -> u32 {
        let name = self.fresh("output");
        let id = self.b.value(&name);
        self.b.graph.outputs.push(id);
        id
    }

    fn init(&mut self, dtype: DataType, dims: &[usize], data: Vec<u8>) -> u32 {
        let name = self.fresh("initializer");
        self.b.weight(&name, dtype, dims, data)
    }

    fn init_i64(&mut self, dims: &[usize], values: &[i64]) -> u32 {
        self.init(DataType::I64, dims, values.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    fn init_i32(&mut self, dims: &[usize], values: &[i32]) -> u32 {
        self.init(DataType::I32, dims, values.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    fn init_f32(&mut self, dims: &[usize], values: &[f32]) -> u32 {
        self.init(DataType::F32, dims, values.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    fn init_u8(&mut self, dims: &[usize], values: &[u8]) -> u32 {
        self.init(DataType::U8, dims, values.to_vec())
    }

    /// A weight of single precision whose elements are a sequence, where the original draws them at random.
    fn init_sequence(&mut self, dtype: DataType, dims: &[usize]) -> u32 {
        assert_eq!(dtype, DataType::F32, "a weight of single precision");
        let n: usize = dims.iter().product();
        let values: Vec<f32> =
            (0..n).map(|i| f32::from(u16::try_from(i % 97).unwrap_or(0)) / 97.0).collect();
        self.init_f32(dims, &values)
    }

    fn node_with(&mut self, domain: &str, op: &str, inputs: &[u32], outputs: &[u32]) -> usize {
        let version = if domain.is_empty() { self.opset } else { 1 };
        let name = self.fresh("node");
        let names = |ids: &[u32], b: &Builder| -> Vec<String> {
            ids.iter()
                .map(|&v| {
                    if v == EMPTY { String::new() } else { b.graph.values[v as usize].name.clone() }
                })
                .collect()
        };
        let ins = names(inputs, &self.b);
        let outs = names(outputs, &self.b);
        let ins: Vec<&str> = ins.iter().map(String::as_str).collect();
        let outs: Vec<&str> = outs.iter().map(String::as_str).collect();
        self.b.node_in(domain, version, &name, op, &ins, &outs)
    }

    /// A node of the standard domain.
    fn node(&mut self, op: &str, inputs: &[u32], outputs: &[u32]) -> usize {
        self.node_with("", op, inputs, outputs)
    }

    /// A node of a domain.
    fn node_in(&mut self, domain: &str, op: &str, inputs: &[u32], outputs: &[u32]) -> usize {
        self.node_with(domain, op, inputs, outputs)
    }

    fn ints(&mut self, node: usize, name: &str, values: &[i64]) {
        self.b.attribute(node, name, AttrValue::Ints(values.to_vec()));
    }

    fn int(&mut self, node: usize, name: &str, value: i64) {
        self.b.attribute(node, name, AttrValue::Int(value));
    }

    fn float(&mut self, node: usize, name: &str, value: f32) {
        self.b.attribute(node, name, AttrValue::Float(value));
    }

    fn string(&mut self, node: usize, name: &str, value: &str) {
        self.b.attribute(node, name, AttrValue::String(value.as_bytes().to_vec()));
    }

    /// Each graph input has one feed, of a shape its declared shape admits and with as many values as elements.
    fn check_feeds(&self) {
        for &input in &self.b.graph.inputs {
            let value = &self.b.graph.values[input as usize];
            let feeds: Vec<&Feed> = self.feeds.iter().filter(|f| f.input == input).collect();
            assert_eq!(feeds.len(), 1, "input '{}' has one feed", value.name);
            let feed = feeds[0];
            let declared = value.ty.as_ref().and_then(|t| t.shape.as_ref());
            if let Some(shape) = declared {
                assert_eq!(shape.dims().len(), feed.dims.len(), "the rank of '{}'", value.name);
                for (d, &n) in shape.dims().iter().zip(&feed.dims) {
                    assert!(
                        *d == Dim::Value(n) || *d == Dim::Unknown,
                        "the shape of '{}'",
                        value.name
                    );
                }
            }
            if let Some(count) = feed.values {
                assert_eq!(
                    count,
                    feed.dims.iter().product::<usize>(),
                    "the values of '{}'",
                    value.name
                );
            }
        }
    }
}

fn opsets(opset: i64) -> Vec<Opset> {
    vec![
        Opset { domain: String::new(), version: opset },
        Opset { domain: CONTRIB.to_string(), version: 1 },
    ]
}

/// The graph of a model with its types inferred.
fn inferred(graph: Graph, weights: &[Weight<'_>], opset: i64) -> Graph {
    let model = Model { opsets: opsets(opset), graph, functions: Vec::new() };
    infer_model(&model, weights).expect("the types are inferred").graph
}

/// Builds the graph, optimizes it with the transpose optimizer and checks it with `check`, as the original's
/// `TransformerTester` at the level of the optimizer.
fn check(b: TestBuilder, check: impl Fn(&Graph)) {
    b.check_feeds();
    let opset = b.opset;
    let mut weights: Vec<Weight<'static>> = b.b.weights;
    let mut graph = inferred(b.b.graph, &weights, opset);
    let (graph0, weights0) = (graph.clone(), weights.clone());
    optimize(&mut graph, &mut weights);
    check_graph(&graph, &weights, opset);
    check(&graph);
    // Every copy of the case with one change ([`crate::optimize::mutation_tests`]) is optimized, or refused with an
    // error, into a graph that still passes its checks.
    crate::optimize::mutation_tests::sweep_mutations(&graph0, &weights0, &|g, w| {
        let optimizer = TransposeOptimizer::basic();
        let _refused = apply_transformers(&[&optimizer], g, w, STEPS);
    });
}

/// As [`check`], with the weight `weight` turned into `count` zeros of 8-bit integers once the types are inferred, as
/// the original's `ReplaceInitializerWithInt8`; the graph is then checked by `check` alone, since such a weight no
/// longer passes the inference of the node that reads it.
fn check_with_int8_weight(b: TestBuilder, weight: u32, count: usize, check: impl Fn(&Graph)) {
    b.check_feeds();
    let opset = b.opset;
    let mut weights: Vec<Weight<'static>> = b.b.weights;
    let mut graph = inferred(b.b.graph, &weights, opset);
    let tensor = graph.initializers.iter().find(|i| i.value == weight).expect("the weight").tensor;
    let w = &mut weights[tensor as usize];
    w.dtype = DataType::I8;
    w.data = std::borrow::Cow::Owned(vec![0; count]);
    if let Some(ty) = graph.values[weight as usize].ty.as_mut() {
        ty.dtype = DataType::I8;
    }
    optimize(&mut graph, &mut weights);
    check(&graph);
}

/// Runs the transpose optimizer on a graph.
fn optimize(graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    let optimizer = TransposeOptimizer::basic();
    let transformers: [&dyn GraphTransformer; 1] = [&optimizer];
    apply_transformers(&transformers, graph, weights, STEPS).expect("the optimizer applies");
}

/// The optimized graph passes the check of structure of the load and its types infer again.
fn check_graph(graph: &Graph, weights: &[Weight<'_>], opset: i64) {
    let model = Model { opsets: opsets(opset), graph: graph.clone(), functions: Vec::new() };
    check_model(&model, weights.len(), &GraphLimits::default())
        .expect("the graph passes its checks");
    inferred(graph.clone(), weights, opset);
}

// -------------------------------------------------------------------------------------------------------------------
// Cases the original checks on the optimized graph only (`TestGraphTransformer`), whose graph does not run: they
// stay out of the files the pipeline tests share, which run each graph.

/// The original's `TestSliceUnexpectedAxesTypeNoOpt`: the axes become a weight of 8-bit integers after the inference.
#[test]
fn slice_unexpected_axes_type_no_opt() {
    let mut b = TestBuilder::new(18);
    let input = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
    b.feed_range(input, &[2, 4, 6, 5], 0.0, 1.0);
    let starts = b.init_i64(&[1], &[1]);
    let ends = b.init_i64(&[1], &[-1]);
    let axes = b.init_i64(&[1], &[2]);
    let transpose_out = b.intermediate();
    let slice_out = b.intermediate();
    let output = b.output();
    let transpose = b.node("Transpose", &[input], &[transpose_out]);
    b.ints(transpose, "perm", &[0, 3, 1, 2]);
    b.node("Slice", &[transpose_out, starts, ends, axes], &[slice_out]);
    let output_transpose = b.node("Transpose", &[slice_out], &[output]);
    b.ints(output_transpose, "perm", &[0, 2, 3, 1]);
    check_with_int8_weight(b, axes, 1, |g| {
        assert_eq!(count(g, "Transpose"), 2);
    });
}

/// The original's `TestSliceDefaultAxesStartsLengthExceedsRankNoOpt`: 3 starts for a Transpose of rank 2.
#[test]
fn slice_default_axes_starts_length_exceeds_rank_no_opt() {
    let mut b = TestBuilder::new(18);
    let input0_arg = b.input(DataType::F32, None);
    b.feed_range(input0_arg, &[2, 4], 0.0, 1.0);
    let input1_arg = b.input(DataType::I64, Some(&[3]));
    b.feed_values(input1_arg, &[3], &[0.0, 0.0, 0.0]);
    let input2_arg = b.input(DataType::I64, Some(&[3]));
    b.feed_values(input2_arg, &[3], &[1.0, 1.0, 1.0]);
    let transpose_1_out_0 = b.intermediate();
    let slice_1_out_0 = b.intermediate();
    let transpose_2_out_0 = b.output();
    let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
    b.ints(transpose_1, "perm", &[1, 0]);
    b.node("Slice", &[transpose_1_out_0, input1_arg, input2_arg], &[slice_1_out_0]);
    let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
    b.ints(transpose_2, "perm", &[1, 0]);
    check(b, |g| {
        assert_eq!(count(g, "Transpose"), 2);
    });
}

/// The original's `TestTileRepeatsRankMismatchNoOpt` with constant repeats of `repeats` values for a Transpose of rank
/// 4 and an input of no shape: the handler leaves both Transposes.
fn tile_repeats_rank_mismatch(repeats: &[i64]) {
    let mut b = TestBuilder::new(18);
    let input0_arg = b.input(DataType::F32, None);
    b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
    let const_1 = b.init_i64(&[repeats.len()], repeats);
    let transpose_1_out_0 = b.intermediate();
    let tile_1_out_0 = b.intermediate();
    let transpose_2_out_0 = b.output();
    let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
    b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
    b.node("Tile", &[transpose_1_out_0, const_1], &[tile_1_out_0]);
    let transpose_2 = b.node("Transpose", &[tile_1_out_0], &[transpose_2_out_0]);
    b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
    check(b, |g| {
        assert_eq!((count(g, "Transpose"), count(g, "Tile")), (2, 1), "repeats {repeats:?}");
    });
}

/// The original's `TestTileRepeatsRankMismatchNoOpt`: 2 repeats.
#[test]
fn tile_repeats_rank_mismatch_no_opt() {
    tile_repeats_rank_mismatch(&[1, 2]);
}

/// Its other half: 5 repeats, more than the rank, which the handler would cut to 4 and so change the result.
#[test]
fn tile_repeats_longer_than_rank_no_opt() {
    tile_repeats_rank_mismatch(&[1, 2, 1, 3, 1]);
}

/// The original's `TestReshapeUnexpectedShapeTypeNoOpt`: the shape becomes a weight of 8-bit integers after the
/// inference; the Reshape stays after the Transpose.
#[test]
fn reshape_unexpected_shape_type_no_opt() {
    let mut b = TestBuilder::new(18);
    let input = b.input(DataType::F32, Some(&[1, 12, 20, 24]));
    b.feed_range(input, &[1, 12, 20, 24], 0.0, 1.0);
    let shape = b.init_i64(&[5], &[1, 3, 8, 12, 20]);
    let transpose_out = b.intermediate();
    let reshape_out = b.intermediate();
    let output = b.output();
    let transpose = b.node("Transpose", &[input], &[transpose_out]);
    b.ints(transpose, "perm", &[0, 3, 1, 2]);
    b.node("Reshape", &[transpose_out, shape], &[reshape_out]);
    b.node("Identity", &[reshape_out], &[output]);
    check_with_int8_weight(b, shape, 5, |g| {
        assert_eq!((count(g, "Transpose"), count(g, "Reshape")), (1, 1));
        let transpose = g.nodes.iter().find(|n| n.op_type == "Transpose").expect("the Transpose");
        let reshape = g.nodes.iter().find(|n| n.op_type == "Reshape").expect("the Reshape");
        assert_eq!(reshape.inputs[0], transpose.outputs[0]);
    });
}

/// The original's `PerAxisQAxisExceedsTransposePermNoOpt`: a QuantizeLinear of axis 4 after a Transpose of perm
/// `[1, 0]` whose output is declared of rank 5; the optimizer leaves the Transpose before the Q.
#[test]
fn per_axis_q_axis_exceeds_transpose_perm_no_opt() {
    let mut b = TestBuilder::new(18);
    let input = b.input(DataType::F32, None);
    b.feed_range(input, &[1, 1], 0.0, 1.0);
    let identity_out = b.intermediate();
    let transpose_out = b.intermediate();
    b.b.graph.values[transpose_out as usize].ty = Some(ValueType {
        dtype: DataType::F32,
        shape: Some(SymbolicShape::new(vec![Dim::Unknown; 5]).expect("a shape")),
    });
    let output = b.output();
    let dq_input = b.input(DataType::U8, Some(&[1]));
    b.feed_values(dq_input, &[1], &[1.0]);
    let dq_output = b.output();
    b.node("Identity", &[input], &[identity_out]);
    let transpose = b.node("Transpose", &[identity_out], &[transpose_out]);
    b.ints(transpose, "perm", &[1, 0]);
    let q_scale = b.init_f32(&[3], &[0.05; 3]);
    let q_zero_point = b.init_u8(&[3], &[0; 3]);
    let quantize = b.node("QuantizeLinear", &[transpose_out, q_scale, q_zero_point], &[output]);
    b.int(quantize, "axis", 4);
    let dq_scale = b.init_f32(&[], &[0.05]);
    let dq_zero_point = b.init_u8(&[], &[0]);
    b.node("DequantizeLinear", &[dq_input, dq_scale, dq_zero_point], &[dq_output]);
    check(b, |g| {
        assert_eq!(count(g, "Transpose"), 1);
        assert_eq!(count(g, "QuantizeLinear"), 1);
        assert_eq!(count(g, "DequantizeLinear"), 1);
        let q = g.nodes.iter().find(|n| n.op_type == "QuantizeLinear").expect("the Q");
        let producer = g.nodes.iter().find(|n| n.outputs.contains(&q.inputs[0]));
        assert_eq!(producer.map(|n| n.op_type.as_str()), Some("Transpose"));
    });
}

/// `x -> Transpose(perm) -> Relu -> Transpose(perm) -> y` of an input of `[2, 3, 4]`, its types inferred.
fn two_transposes(perm: &[i64]) -> (Graph, Vec<Weight<'static>>) {
    let mut b = TestBuilder::new(18);
    let x = b.input(DataType::F32, Some(&[2, 3, 4]));
    let (t1, r) = (b.intermediate(), b.intermediate());
    let y = b.output();
    let first = b.node("Transpose", &[x], &[t1]);
    b.ints(first, "perm", perm);
    b.node("Relu", &[t1], &[r]);
    let second = b.node("Transpose", &[r], &[y]);
    b.ints(second, "perm", perm);
    let weights = b.b.weights;
    (inferred(b.b.graph, &weights, 18), weights)
}

/// A Transpose of no input (malformed) is left as it is; the optimizer read its first input unchecked.
#[test]
fn transpose_of_no_input_is_left_alone() {
    let (mut g, mut w) = two_transposes(&[1, 2, 0]);
    g.nodes[0].inputs.clear();
    let before = g.nodes.clone();
    optimize(&mut g, &mut w);
    assert_eq!(g.nodes, before);
}

/// A shape of another rank than the permutation that moves it is stale: it becomes unknown, where the optimizer
/// indexed out of the shape.
#[test]
fn a_stale_shape_of_another_rank_becomes_unknown() {
    let (g, mut w) = two_transposes(&[1, 2, 0]);
    let relu_out = g.nodes[1].outputs[0].expect("the Relu writes");
    let mut editor = crate::optimize::graph_edit::Editor::new(g);
    let mut api = super::api::Api::new(&mut editor, &mut w, 18);
    api.permute_dims(relu_out, &[1, 0]);
    assert_eq!(api.shape(relu_out), None);
    let (g, mut w) = two_transposes(&[1, 2, 0]);
    let mut editor = crate::optimize::graph_edit::Editor::new(g);
    let mut api = super::api::Api::new(&mut editor, &mut w, 18);
    api.permute_dims(relu_out, &[2, 0, 1]);
    assert_eq!(api.shape(relu_out), Some(vec![2, 3, 4]));
}
