//! The comparison of results of the transpose optimizer's cases (026 T295, FR-126): the case files of
//! `teseladb-infer/src/optimize/transpose/tests/` included as they are, with a `TestBuilder` and a `check` of the same
//! signatures as there. As the original's `TransformerTester`, `check` runs each built graph as built (level 0) and
//! optimized by the pipeline up to level 1, where the transpose optimizer runs, checks the optimized graph with the
//! case's checks and compares the outputs of both runs within the case's tolerance (none unless the case gives one).

use teseladb_infer::model::{AttrValue, Graph};
use teseladb_infer::optimize::pipeline::TransformerLevel;
use teseladb_infer::tensor::{DataType, Dim, SymbolicShape};

use super::builder::{GraphBuilder, Tester};

#[path = "../../../teseladb-infer/src/optimize/transpose/tests/arg_softmax.rs"]
mod arg_softmax;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/broadcast.rs"]
mod broadcast;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/by_hand.rs"]
mod by_hand;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/cancel.rs"]
mod cancel;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/helpers.rs"]
mod helpers;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/quantize.rs"]
mod quantize;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/reduce.rs"]
mod reduce;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/reshape.rs"]
mod reshape;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/shape.rs"]
mod shape;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/slice_gather_tile.rs"]
mod slice_gather_tile;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/split_concat_pad.rs"]
mod split_concat_pad;
#[path = "../../../teseladb-infer/src/optimize/transpose/tests/squeeze.rs"]
mod squeeze;

use helpers::*;

/// A missing optional input, as the original's empty `NodeArg`.
const EMPTY: u32 = u32::MAX;

/// The original's own domain.
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// The graph of a case, built on the pipeline tests' builder, its values known by the index of their creation.
pub(super) struct TestBuilder {
    b: GraphBuilder,
    opset: i64,
    /// The name of each value, by the index of its creation, and the element type of each input.
    names: Vec<String>,
    input_types: Vec<(u32, DataType)>,
    atol: f64,
    rtol: f64,
    runs: bool,
}

/// `count` values of `dtype` in the original's ranges of random values: from `low` to just below `high` for a floating
/// type, from `low` to `high - 1` for the others (so that a boolean fed from 0 to 1 is false, as the original's), spread
/// evenly and in no monotonic order, so that a reduction or a softmax sees no sorted input.
fn spread(dtype: DataType, count: usize, low: f64, high: f64) -> Vec<f64> {
    let n = count as f64;
    let mut values: Vec<f64> = (0..count)
        .map(|k| {
            let k = k as f64;
            if matches!(dtype, DataType::F32 | DataType::F64) {
                low + (high - low) * (k + 0.5) / n
            } else {
                low + ((high - low).max(1.0) * k / n).floor()
            }
        })
        .collect();
    values.reverse();
    values.rotate_left(count / 3);
    values
}

impl TestBuilder {
    fn new(opset: i64) -> TestBuilder {
        TestBuilder {
            b: GraphBuilder::new(opset),
            opset,
            names: Vec::new(),
            input_types: Vec::new(),
            atol: 0.0,
            rtol: 0.0,
            runs: true,
        }
    }

    /// The standard opset of the model.
    fn opset(&self) -> i64 {
        self.opset
    }

    fn id(&mut self, name: String) -> u32 {
        self.names.push(name);
        u32::try_from(self.names.len() - 1).expect("an index")
    }

    fn name(&self, id: u32) -> &str {
        if id == EMPTY { "" } else { &self.names[id as usize] }
    }

    /// A graph input of an element type and a shape: `None` for an unknown rank, -1 for an unknown dimension.
    fn input(&mut self, dtype: DataType, dims: Option<&[i64]>) -> u32 {
        let shape = dims.map(|d| {
            let dims =
                d.iter().map(|&x| usize::try_from(x).map_or(Dim::Unknown, Dim::Value)).collect();
            SymbolicShape::new(dims).expect("a shape")
        });
        let name = self.b.input_declared(dtype, shape);
        let id = self.id(name);
        self.input_types.push((id, dtype));
        id
    }

    /// An input fed with values from `low` to `high`, of the shape `dims`.
    fn feed_range(&mut self, input: u32, dims: &[usize], low: f64, high: f64) {
        let dtype = self.input_types.iter().find(|t| t.0 == input).expect("an input").1;
        let values = spread(dtype, dims.iter().product(), low, high);
        self.feed_values(input, dims, &values);
    }

    /// An input fed with `values`, of the shape `dims`.
    fn feed_values(&mut self, input: u32, dims: &[usize], values: &[f64]) {
        let name = self.names[input as usize].clone();
        self.b.feed(&name, dims, values);
    }

    /// The tolerances of the comparison of results, the original's per-sample ones.
    fn tolerance(&mut self, atol: f64, rtol: f64) {
        self.atol = atol;
        self.rtol = rtol;
    }

    /// The case only initializes its session, as the original's: the optimized graph is checked and prepared, and
    /// nothing runs.
    fn initialize_only(&mut self) {
        self.runs = false;
    }

    /// A value between two nodes.
    fn intermediate(&mut self) -> u32 {
        let name = self.b.intermediate();
        self.id(name)
    }

    /// A graph output.
    fn output(&mut self) -> u32 {
        let name = self.b.output();
        self.id(name)
    }

    fn init(&mut self, dtype: DataType, dims: &[usize], data: Vec<u8>) -> u32 {
        let name = self.b.initializer_bytes(dtype, dims, data);
        self.id(name)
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

    /// A weight of single precision whose elements are a sequence, where the original draws them at random: the
    /// same sequence as the optimizer's own tests.
    fn init_sequence(&mut self, dtype: DataType, dims: &[usize]) -> u32 {
        assert_eq!(dtype, DataType::F32, "a weight of single precision");
        let n: usize = dims.iter().product();
        let values: Vec<f32> =
            (0..n).map(|i| f32::from(u16::try_from(i % 97).unwrap_or(0)) / 97.0).collect();
        self.init_f32(dims, &values)
    }

    /// A node of the standard domain.
    fn node(&mut self, op: &str, inputs: &[u32], outputs: &[u32]) -> usize {
        self.node_in("", op, inputs, outputs)
    }

    /// A node of a domain.
    fn node_in(&mut self, domain: &str, op: &str, inputs: &[u32], outputs: &[u32]) -> usize {
        let ins: Vec<String> = inputs.iter().map(|&v| self.name(v).to_string()).collect();
        let outs: Vec<String> = outputs.iter().map(|&v| self.name(v).to_string()).collect();
        let ins: Vec<&str> = ins.iter().map(String::as_str).collect();
        let outs: Vec<&str> = outs.iter().map(String::as_str).collect();
        self.b.node_in(domain, op, &ins, &outs)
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

/// The original's `TransformerTester` from level 0 to level 1: the case's checks on the graph optimized up to level 1
/// and its outputs equal to those of the graph as built, within the case's tolerance.
fn check(b: TestBuilder, check: impl Fn(&Graph)) {
    let tester = Tester::new(b.opset, TransformerLevel::Level1).tolerance(b.atol, b.rtol);
    let tester = if b.runs { tester } else { tester.initialize_only() };
    tester.run_built(&b.b, check);
}
