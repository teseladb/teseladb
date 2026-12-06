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
mod graph_files;
mod helpers;
mod quantize;
mod reduce;
mod reshape;
mod shape;
mod slice_gather_tile;
mod split_concat_pad;
mod squeeze;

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
    optimize(&mut graph, &mut weights);
    check_graph(&graph, &weights, opset);
    check(&graph);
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
