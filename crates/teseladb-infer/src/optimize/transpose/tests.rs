// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's tests of the transpose optimizer (026 T291, FR-126, FR-128): transposes that cancel, that move down
//! through the operators the optimizer has a handler for, and that are absorbed into an operator. The cases of built
//! graphs are generated from the original's test file by the lane's translator, one file per family of operators.
//!
//! The original builds each graph with its test model builder, optimizes it at the level of the optimizer for each
//! opset of the case, and checks the cost of the transposes left (one for each dimension that is not 1, five for a
//! transpose of unknown shape) or the operators left. It also runs the graph before and after and compares the results;
//! that comparison is the optimization pipeline's (T296), which has the operator kernels. Here every optimized graph
//! also passes the check of structure of the load and the inference of types again: a value the optimizer moved keeps
//! the type and shape it has.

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
mod quantize;
mod reduce;
mod reshape;
mod shape;
mod slice_gather_tile;
mod split_concat_pad;
mod squeeze;

/// The steps of the original's transformer manager.
const STEPS: usize = 5;

/// A missing optional input, as the original's empty `NodeArg`.
const EMPTY: u32 = u32::MAX;

/// The original's own domain.
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// Builds the graph of a case as the original's test model builder: values named in order of creation.
pub(super) struct TestBuilder {
    b: Builder,
    opset: i64,
    next: usize,
}

impl TestBuilder {
    fn new(opset: i64) -> TestBuilder {
        TestBuilder { b: Builder::named("graph"), opset, next: 0 }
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
    let opset = b.opset;
    let mut weights: Vec<Weight<'static>> = b.b.weights;
    let mut graph = inferred(b.b.graph, &weights, opset);
    optimize(&mut graph, &mut weights);
    check_graph(&graph, &weights, opset);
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

/// The cost of the transposes of a graph and its subgraphs, as the original's `EstimateTransposeCost`: one for each
/// dimension of the output that is not 1, five for an output of unknown shape.
fn transpose_cost(graph: &Graph) -> usize {
    graph
        .nodes
        .iter()
        .map(|n| {
            let own = if n.op_type == "Transpose" {
                let ty = n
                    .outputs
                    .first()
                    .copied()
                    .flatten()
                    .and_then(|v| graph.value(v))
                    .and_then(|v| v.ty.as_ref());
                match ty.and_then(|t| t.shape.as_ref()) {
                    None => 5,
                    Some(shape) => shape.dims().iter().filter(|d| **d != Dim::Value(1)).count(),
                }
            } else {
                0
            };
            own + n.subgraphs().map(transpose_cost).sum::<usize>()
        })
        .sum()
}

/// How many nodes of an operator of the standard domain the graph has, those of its subgraphs included.
fn count(graph: &Graph, op: &str) -> usize {
    graph
        .nodes
        .iter()
        .map(|n| {
            let standard = n.domain.is_empty() || n.domain == teseladb_names::ONNX_DOMAIN_STANDARD;
            usize::from(standard && n.op_type == op)
                + n.subgraphs().map(|g| count(g, op)).sum::<usize>()
        })
        .sum()
}

/// The `perm` of a node.
fn perm_of(node: &crate::model::Node) -> Vec<i64> {
    node.attribute("perm").and_then(|a| a.as_ints()).expect("a perm").to_vec()
}

/// The `perm` of every transpose of the graph, sorted.
fn sorted_perms(graph: &Graph) -> Vec<Vec<i64>> {
    let mut perms: Vec<Vec<i64>> =
        graph.nodes.iter().filter(|n| n.op_type == "Transpose").map(perm_of).collect();
    perms.sort();
    perms
}

/// What the optimizer does with a transpose read by a reshape, in the original's `TestTransposeReshape`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reshaped {
    /// Both stay.
    Unchanged,
    /// They become one transpose.
    Merge,
    /// Both go.
    Cancel,
}

/// Mul -> Transpose(perms) -> Reshape(shape) -> Identity, with the Mul's output a graph output so the transpose does
/// not read a graph input, as the original's helpers build it.
fn reshape_graph(
    opset: i64,
    input_shape: &[usize],
    perms: &[i64],
    shape: &[i64],
    allow_zero: bool,
) -> TestBuilder {
    let mut b = TestBuilder::new(opset);
    let dims: Vec<i64> = input_shape.iter().map(|&d| i64::try_from(d).expect("a size")).collect();
    let input = b.input(DataType::F32, Some(&dims));
    let mul_arg = b.input(DataType::F32, Some(&[1]));
    let shape_value = b.init_i64(&[shape.len()], shape);
    let mul_out = b.output();
    let transpose_out = b.intermediate();
    let reshape_out = b.intermediate();
    let identity_out = b.output();
    b.node("Mul", &[input, mul_arg], &[mul_out]);
    let transpose = b.node("Transpose", &[mul_out], &[transpose_out]);
    b.ints(transpose, "perm", perms);
    let reshape = b.node("Reshape", &[transpose_out, shape_value], &[reshape_out]);
    if allow_zero {
        b.int(reshape, "allowzero", 1);
    }
    b.node("Identity", &[reshape_out], &[identity_out]);
    b
}

fn only_transpose(graph: &Graph) -> &crate::model::Node {
    graph.nodes.iter().find(|n| n.op_type == "Transpose").expect("a transpose")
}

/// The original's `TestTransposeReshape`.
fn transpose_reshape(
    input_shape: &[usize],
    perms: &[i64],
    shape: &[i64],
    expected: Reshaped,
    merged_perms: &[i64],
    allow_zero: bool,
) {
    for opset in [15, 23] {
        let b = reshape_graph(opset, input_shape, perms, shape, allow_zero);
        check(b, |g| match expected {
            Reshaped::Cancel => {
                assert_eq!(count(g, "Transpose"), 0);
                assert_eq!(count(g, "Reshape"), 0);
            }
            Reshaped::Merge => {
                assert_eq!(count(g, "Transpose"), 1);
                assert_eq!(count(g, "Reshape"), 0);
                assert_eq!(perm_of(only_transpose(g)), merged_perms);
            }
            Reshaped::Unchanged => {
                assert_eq!(count(g, "Transpose"), 1);
                assert_eq!(count(g, "Reshape"), 1);
            }
        });
    }
}

/// The original's `TestTransposeReshapeSplit`.
fn transpose_reshape_split(
    input_shape: &[usize],
    perms: &[i64],
    shape: &[i64],
    expected_new_perms: &[i64],
) {
    for opset in [15, 23] {
        let b = reshape_graph(opset, input_shape, perms, shape, false);
        check(b, |g| {
            assert_eq!(count(g, "Transpose"), 1);
            assert_eq!(count(g, "Reshape"), 1);
            assert_eq!(perm_of(only_transpose(g)), expected_new_perms);
        });
    }
}

/// The original's `TestTransposeReshapeSplitUnchanged`.
fn transpose_reshape_split_unchanged(input_shape: &[usize], perms: &[i64], shape: &[i64]) {
    for opset in [15, 23] {
        let b = reshape_graph(opset, input_shape, perms, shape, false);
        check(b, |g| {
            assert_eq!(count(g, "Transpose"), 1);
            assert_eq!(count(g, "Reshape"), 1);
            let transpose = only_transpose(g);
            let reshape = g.nodes.iter().find(|n| n.op_type == "Reshape").expect("a reshape");
            assert_eq!(reshape.inputs[0], transpose.outputs[0]);
        });
    }
}
