// Origin: 89b5b142a6dc96522648acc7324f3cd2e7323f053348ed45474707e6b73f1c48
// Origin: ab48be544db442ce2aa789690c65d4244785f0782975311a5cd522f851c6096d
// Origin: c353e032cb593926e531151b8773f4725d8c7260887ecb6a0507fd8de3f7feca
//! `If`, `Loop` and `Scan` (026 FR-117, FR-122, FR-128, T277), with the original's tests of
//! `test/providers/cpu/controlflow` (`if_test.cc`, `loop_test.cc`, `scan_test.cc`) that hold for the CPU and for tensors:
//! the same graphs, inputs and expected outputs. A value of a test graph always has its element type here, as the
//! inference of types writes it into the model file (FR-119); the original's variants with and without types in the
//! subgraph become variants with and without shapes. The tests of strings, sequences, optional values, other execution
//! providers and models read from the original's test data stay out (FR-117).
//!
//! Then the bounds of the job that holds them: an endless `Loop` stops at the budget of nodes and at the cancellation,
//! a `Loop` whose state grows past the memory of its thread fails with the memory back to idle, subgraphs read values
//! of the graphs that hold them at every depth, and a model with subgraphs at the depth limit runs while one past it
//! is refused.
//!
//! The kernels of the nodes around the control flow stand for those of `teseladb-infer-ops`, under the names of the
//! standard operators the original's tests use.

use std::borrow::Cow;
use std::cell::Cell;

use super::register;
use crate::exec::arena::Arena;
use crate::exec::budget::{Budget, BudgetExceeded, Cancellation, NoDeadline, NotCancelled};
use crate::exec::executor::{Job, RunError, SequentialExecutor};
use crate::exec::frame::copy_tensor;
use crate::exec::kernel::{KernelContext, KernelError, KernelInfo, OpKernel, Sequential};
use crate::exec::registry::{KernelCreateFn, KernelDef, KernelRegistry};
use crate::model::check::{GraphLimits, check_model};
use crate::model::{
    AttrValue, Attribute, Graph, GraphError, Initializer, Model, Node, Opset, Value, ValueType,
    Weight,
};
use crate::plan::cpu_adjust::CpuTarget;
use crate::plan::memory_plan::PlanCache;
use crate::plan::prepare::prepare;
use crate::tensor::{DataType, Dim, JobMemory, SymbolicShape, Tensor, TensorError, TensorShape};

mod executor_cases;
mod loop_cases;
mod scan_cases;

/// The last opset the test models import.
const LAST_TEST_OPSET: i64 = 17;
/// Memory of a thread that holds every test job.
const THREAD_MEMORY: usize = 1 << 20;
/// The `to` of a Cast to `f32` and to `i64`.
const CAST_TO_FLOAT: i64 = 1;
const CAST_TO_INT64: i64 = 7;
/// The values of the original's Loop tests.
const OUTER_NODE_ADD_VALUE_LOOP: f32 = 3.0;
const SUM_MAX: f32 = 8.0;
/// The value of the original's Scan tests.
const OUTER_NODE_ADD_VALUE_SCAN: f32 = 42.0;

// -------------------------------------------------------------------------------------------------------------------
// Test kernels.

fn kernel_shape(dims: &[usize]) -> Result<TensorShape, KernelError> {
    TensorShape::new(dims).map_err(|e| KernelError::Tensor(TensorError::from(e)))
}

/// The output shape of an elementwise node over `a` and `b`: equal shapes, or one of a single element.
fn broadcast(a: &Tensor<'_>, b: &Tensor<'_>) -> Result<TensorShape, KernelError> {
    if a.shape() == b.shape() || b.len() == 1 {
        Ok(*a.shape())
    } else if a.len() == 1 {
        Ok(*b.shape())
    } else {
        Err(KernelError::Invalid("shapes that do not broadcast".into()))
    }
}

fn element(x: &[f32], i: usize) -> f32 {
    if x.len() == 1 { x[0] } else { x[i] }
}

/// `a + b` of `f32`.
struct Add;

impl OpKernel for Add {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let (a, b) = (ctx.required_input(0)?, ctx.required_input(1)?);
        let shape = broadcast(a, b)?;
        let (a, b) = (a.as_slice::<f32>()?, b.as_slice::<f32>()?);
        let y = ctx.required_output(0, shape)?.as_mut_slice::<f32>()?;
        for (i, o) in y.iter_mut().enumerate() {
            *o = element(a, i) + element(b, i);
        }
        Ok(())
    }
}

/// `a < b` of `f32`.
struct Less;

impl OpKernel for Less {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let (a, b) = (ctx.required_input(0)?, ctx.required_input(1)?);
        let shape = broadcast(a, b)?;
        let (a, b) = (a.as_slice::<f32>()?, b.as_slice::<f32>()?);
        let y = ctx.required_output(0, shape)?.as_mut_slice::<bool>()?;
        for (i, o) in y.iter_mut().enumerate() {
            *o = element(a, i) < element(b, i);
        }
        Ok(())
    }
}

/// The input as it is, of any element type.
struct Identity;

impl OpKernel for Identity {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let y = copy_tensor(x, ctx.memory())?;
        ctx.set_output(0, y)
    }
}

/// `i64` to `f32` and `f32` to `i64`, as attribute `to` says.
struct Cast {
    to: i64,
}

impl OpKernel for Cast {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let s = *x.shape();
        match (x.dtype(), self.to) {
            (DataType::I64, CAST_TO_FLOAT) => {
                let x = x.as_slice::<i64>()?;
                let y = ctx.required_output(0, s)?.as_mut_slice::<f32>()?;
                for (o, v) in y.iter_mut().zip(x) {
                    *o = *v as f32;
                }
            }
            (DataType::F32, CAST_TO_INT64) => {
                let x = x.as_slice::<f32>()?;
                let y = ctx.required_output(0, s)?.as_mut_slice::<i64>()?;
                for (o, v) in y.iter_mut().zip(x) {
                    *o = *v as i64;
                }
            }
            _ => return Err(KernelError::Invalid("cast".into())),
        }
        Ok(())
    }
}

/// A dimension of 1 at each of `axes` of an `f32` input.
struct Unsqueeze {
    axes: Vec<usize>,
}

impl OpKernel for Unsqueeze {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let mut dims = x.shape().dims().to_vec();
        for &a in &self.axes {
            dims.insert(a, 1);
        }
        let x = x.as_slice::<f32>()?;
        ctx.required_output(0, kernel_shape(&dims)?)?.as_mut_slice::<f32>()?.copy_from_slice(x);
        Ok(())
    }
}

/// `f32` inputs one after the other along axis 0.
struct Concat;

impl OpKernel for Concat {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let inputs: Vec<&Tensor<'_>> =
            (0..ctx.input_count()).map(|i| ctx.required_input(i)).collect::<Result<_, _>>()?;
        let mut dims = inputs[0].shape().dims().to_vec();
        dims[0] = inputs.iter().map(|t| t.shape().dims()[0]).sum();
        let mut data = Vec::new();
        for t in &inputs {
            data.extend_from_slice(t.as_slice::<f32>()?);
        }
        ctx.required_output(0, kernel_shape(&dims)?)?.as_mut_slice::<f32>()?.copy_from_slice(&data);
        Ok(())
    }
}

/// An `f32` input cut along axis 0 into the parts of attribute `split`, or into equal parts.
struct Split {
    split: Vec<usize>,
}

impl OpKernel for Split {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let rows = x.shape().dims()[0];
        let row = x.len() / rows.max(1);
        let parts: Vec<usize> = if self.split.is_empty() {
            vec![rows / ctx.output_count(); ctx.output_count()]
        } else {
            self.split.clone()
        };
        let x = x.as_slice::<f32>()?;
        let mut start = 0;
        for (i, &p) in parts.iter().enumerate() {
            let mut dims = vec![p];
            dims.extend_from_slice(&ctx.required_input(0)?.shape().dims()[1..]);
            let y = ctx.required_output(i, kernel_shape(&dims)?)?.as_mut_slice::<f32>()?;
            y.copy_from_slice(&x[start * row..(start + p) * row]);
            start += p;
        }
        Ok(())
    }
}

fn create_add(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Add))
}

fn create_less(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Less))
}

fn create_identity(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Identity))
}

fn create_cast(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Cast { to: info.attr_int("to")? }))
}

fn create_unsqueeze(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let axes = info.attr_ints("axes")?.iter().map(|&a| a as usize).collect();
    Ok(Box::new(Unsqueeze { axes }))
}

fn create_concat(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Concat))
}

fn create_split(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let split = match info.attribute("split") {
        Some(_) => info.attr_ints("split")?.iter().map(|&s| s as usize).collect(),
        None => Vec::new(),
    };
    Ok(Box::new(Split { split }))
}

/// The test kernels and the control flow ones.
fn registry() -> KernelRegistry {
    let mut r = KernelRegistry::new();
    let defs: [(&str, KernelCreateFn); 7] = [
        ("Add", create_add),
        ("Less", create_less),
        ("Identity", create_identity),
        ("Cast", create_cast),
        ("Unsqueeze", create_unsqueeze),
        ("Concat", create_concat),
        ("Split", create_split),
    ];
    for (op, create) in defs {
        // Every schema version of the operator up to the last opset of the tests.
        r.register(KernelDef::builder(op).since_versions(1, LAST_TEST_OPSET).build(), create)
            .expect("registered");
    }
    register(&mut r).expect("the control flow kernels are registered");
    r
}

// -------------------------------------------------------------------------------------------------------------------
// Test graphs.

fn fixed(dims: &[usize]) -> Option<Vec<Dim>> {
    Some(dims.iter().map(|&d| Dim::Value(d)).collect())
}

/// A shape of `rank` dimensions of unknown size.
fn rank(rank: usize) -> Option<Vec<Dim>> {
    Some(vec![Dim::Unknown; rank])
}

/// A graph under construction: its values by name, its nodes in order.
struct Body {
    name: String,
    opset: i64,
    values: Vec<Value>,
    inputs: Vec<u32>,
    outputs: Vec<u32>,
    initializers: Vec<Initializer>,
    nodes: Vec<Node>,
}

impl Body {
    fn new(name: &str, opset: i64) -> Body {
        Body {
            name: name.into(),
            opset,
            values: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            initializers: Vec::new(),
            nodes: Vec::new(),
        }
    }

    /// Declares value `name` of `dtype` and `dims` (`None`: not even the rank known).
    fn val(&mut self, name: &str, dtype: DataType, dims: Option<Vec<Dim>>) -> &mut Body {
        let shape = dims.map(|d| SymbolicShape::new(d).expect("a shape"));
        self.values.push(Value { name: name.into(), ty: Some(ValueType { dtype, shape }) });
        self
    }

    fn id(&self, name: &str) -> u32 {
        self.values.iter().position(|v| v.name == name).expect("a declared value") as u32
    }

    fn inputs(&mut self, names: &[&str]) -> &mut Body {
        self.inputs = names.iter().map(|n| self.id(n)).collect();
        self
    }

    fn outputs(&mut self, names: &[&str]) -> &mut Body {
        self.outputs = names.iter().map(|n| self.id(n)).collect();
        self
    }

    /// Value `name` is the weight of index `tensor` of the table.
    fn weight(&mut self, name: &str, tensor: u32) -> &mut Body {
        let value = self.id(name);
        self.initializers.push(Initializer { value, tensor });
        self
    }

    /// A node; an empty name among the inputs is a missing optional input.
    fn node(
        &mut self,
        name: &str,
        op: &str,
        inputs: &[&str],
        outputs: &[&str],
        attributes: Vec<Attribute>,
    ) -> &mut Body {
        let node = Node {
            name: name.into(),
            domain: String::new(),
            op_type: op.into(),
            overload: String::new(),
            version: self.opset,
            inputs: inputs.iter().map(|n| (!n.is_empty()).then(|| self.id(n))).collect(),
            outputs: outputs.iter().map(|n| Some(self.id(n))).collect(),
            attributes,
        };
        self.nodes.push(node);
        self
    }

    fn graph(&mut self) -> Graph {
        Graph {
            name: self.name.clone(),
            values: std::mem::take(&mut self.values),
            inputs: std::mem::take(&mut self.inputs),
            outputs: std::mem::take(&mut self.outputs),
            initializers: std::mem::take(&mut self.initializers),
            nodes: std::mem::take(&mut self.nodes),
        }
    }

    fn model(&mut self) -> Model {
        Model {
            opsets: vec![Opset { domain: String::new(), version: self.opset }],
            graph: self.graph(),
            functions: Vec::new(),
        }
    }
}

fn attr(name: &str, value: AttrValue) -> Attribute {
    Attribute { name: name.into(), value }
}

fn int(name: &str, v: i64) -> Attribute {
    attr(name, AttrValue::Int(v))
}

fn ints(name: &str, v: &[i64]) -> Attribute {
    attr(name, AttrValue::Ints(v.to_vec()))
}

fn graph_attr(name: &str, g: Graph) -> Attribute {
    attr(name, AttrValue::Graph(g))
}

/// A weight of `f32` for the table of tensors of the model.
fn weight_f32(name: &str, dims: &[usize], values: &[f32]) -> Weight<'static> {
    let data: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    Weight { name: name.into(), dtype: DataType::F32, dims: dims.to_vec(), data: Cow::Owned(data) }
}

// -------------------------------------------------------------------------------------------------------------------
// Running a model.

fn input_f32(dims: &[usize], values: &[f32]) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(TensorShape::new(dims).expect("a shape"), values.to_vec(), &mut memory)
        .expect("an input")
}

fn input_i64(dims: &[usize], values: &[i64]) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(TensorShape::new(dims).expect("a shape"), values.to_vec(), &mut memory)
        .expect("an input")
}

fn input_bool(dims: &[usize], values: &[bool]) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(TensorShape::new(dims).expect("a shape"), values.to_vec(), &mut memory)
        .expect("an input")
}

/// An output read back: its type, its shape and its elements as `f64`.
#[derive(Clone, Debug, PartialEq)]
struct Out {
    dtype: DataType,
    dims: Vec<usize>,
    values: Vec<f64>,
}

fn out_f32(dims: &[usize], values: &[f32]) -> Out {
    Out {
        dtype: DataType::F32,
        dims: dims.to_vec(),
        values: values.iter().map(|&v| v.into()).collect(),
    }
}

fn out_i64(dims: &[usize], values: &[i64]) -> Out {
    Out {
        dtype: DataType::I64,
        dims: dims.to_vec(),
        values: values.iter().map(|&v| v as f64).collect(),
    }
}

fn read(t: &Tensor<'_>) -> Out {
    let values = match t.dtype() {
        DataType::F32 => t.as_slice::<f32>().expect("f32").iter().map(|&v| v.into()).collect(),
        DataType::I64 => t.as_slice::<i64>().expect("i64").iter().map(|&v| v as f64).collect(),
        DataType::Bool => {
            t.as_slice::<bool>().expect("bool").iter().map(|&v| f64::from(u8::from(v))).collect()
        }
        other => panic!("an output of {other}"),
    };
    Out { dtype: t.dtype(), dims: t.shape().dims().to_vec(), values }
}

/// What a test job gets: the memory of its thread, its budget of nodes and its cancellation.
struct Run<'c> {
    memory: usize,
    nodes: Option<u64>,
    cancellation: &'c dyn Cancellation,
}

impl Default for Run<'_> {
    fn default() -> Self {
        Run { memory: THREAD_MEMORY, nodes: None, cancellation: &NotCancelled }
    }
}

/// Prepares `model` with `weights` and runs it once on `inputs`. A model refused when prepared and a job that fails give
/// their message; either way the memory of the thread is back to idle afterwards.
fn run_with(
    model: Model,
    weights: &[Weight<'_>],
    inputs: &[Tensor<'_>],
    run: &Run<'_>,
) -> Result<Vec<Out>, RunFailure> {
    let cpu = CpuTarget::new("neon", "dot", false);
    let prepared = prepare(model, weights, &registry(), cpu, usize::MAX)
        .map_err(|e| RunFailure::Prepare(e.to_string()))?;
    let executor = SequentialExecutor::new(&prepared);
    let mut arena = Arena::new(run.memory);
    let mut plans = PlanCache::new();
    let budget = Budget::new(&NoDeadline, run.cancellation);
    let mut budget = match run.nodes {
        Some(n) => budget.with_node_budget(n),
        None => budget,
    };
    let result = executor.execute(Job {
        inputs,
        arena: &mut arena,
        plans: &mut plans,
        budget: &mut budget,
        parallel: &Sequential,
        l2_cache_size: 0,
    });
    let outputs = result.map(|outputs| {
        let read: Vec<Out> = outputs.iter().map(read).collect();
        for t in outputs {
            t.release(arena.memory());
        }
        read
    });
    assert_eq!(arena.memory().used(), 0, "the memory of the thread is back to idle");
    outputs.map_err(RunFailure::Run)
}

/// Why a test model did not run.
#[derive(Debug)]
enum RunFailure {
    /// It was refused when prepared.
    Prepare(String),
    /// The job failed.
    Run(RunError),
}

impl RunFailure {
    fn message(&self) -> String {
        match self {
            RunFailure::Prepare(m) => m.clone(),
            RunFailure::Run(e) => e.to_string(),
        }
    }
}

fn run(model: Model, weights: &[Weight<'_>], inputs: &[Tensor<'_>]) -> Vec<Out> {
    run_with(model, weights, inputs, &Run::default())
        .unwrap_or_else(|e| panic!("it runs: {}", e.message()))
}

fn expect_failure(model: Model, weights: &[Weight<'_>], inputs: &[Tensor<'_>], message: &str) {
    let failure = run_with(model, weights, inputs, &Run::default()).expect_err("it fails");
    assert!(failure.message().contains(message), "{} does not say {message}", failure.message());
}

// -------------------------------------------------------------------------------------------------------------------
// If, from `if_test.cc`.

/// The original's `RunOptions` of the If tests.
#[derive(Clone, Copy, Default)]
struct IfOptions {
    include_dim_values_in_main_graph: bool,
    symbolic_dim_value_in_main_graph: bool,
    include_dim_values_in_subgraph: bool,
}

/// THEN adds `split_out_0` and `if_input_0`, ELSE adds `split_out_1` and `if_input_0`: both read the graph around.
fn if_subgraph(then_branch: bool, options: IfOptions, opset: i64) -> Graph {
    let suffix = if then_branch { "0" } else { "1" };
    let dims = if options.include_dim_values_in_subgraph {
        fixed(&[1])
    } else if options.symbolic_dim_value_in_main_graph {
        Some(vec![Dim::Param("symbolic".into())])
    } else {
        rank(1)
    };
    let split = format!("split_out_{suffix}");
    let add = format!("add_out_{suffix}");
    let mut b = Body::new(if then_branch { "If_then" } else { "If_else" }, opset);
    b.val(&split, DataType::F32, dims.clone())
        .val("if_input_0", DataType::F32, dims.clone())
        .val(&add, DataType::F32, dims)
        .node("add", "Add", &[&split, "if_input_0"], &[&add], Vec::new())
        .outputs(&[&add]);
    b.graph()
}

/// Split of `split_input`, an Identity of `if_graph_input_0`, and the If on `if_cond`. With a symbolic dimension in the
/// main graph, `split_input` names its own: the executor holds one size per name (the original only warns).
fn if_model(options: IfOptions, opset: i64) -> Model {
    let main_dims = |d: usize| {
        if !options.include_dim_values_in_main_graph {
            None
        } else if options.symbolic_dim_value_in_main_graph {
            let name = if d == 1 { "symbolic" } else { "symbolic_split" };
            Some(vec![Dim::Param(name.into())])
        } else {
            fixed(&[d])
        }
    };
    let split_len = if opset == 11 { 3 } else { 2 };
    let split_attr = if opset > 10 { vec![ints("split", &[1, 2])] } else { Vec::new() };
    let then_branch = if_subgraph(true, options, opset);
    let else_branch = if_subgraph(false, options, opset);
    let mut b = Body::new("main", opset);
    b.val("split_input", DataType::F32, main_dims(split_len))
        .val("if_cond", DataType::Bool, main_dims(1))
        .val("if_graph_input_0", DataType::F32, main_dims(1))
        .val("split_out_0", DataType::F32, rank(1))
        .val("split_out_1", DataType::F32, rank(1))
        .val("if_input_0", DataType::F32, main_dims(1))
        .val("if_out_0", DataType::F32, None)
        .inputs(&["split_input", "if_cond", "if_graph_input_0"])
        .outputs(&["if_out_0"])
        .node("split", "Split", &["split_input"], &["split_out_0", "split_out_1"], split_attr)
        .node("identity", "Identity", &["if_graph_input_0"], &["if_input_0"], Vec::new())
        .node(
            "if",
            "If",
            &["if_cond"],
            &["if_out_0"],
            vec![graph_attr("then_branch", then_branch), graph_attr("else_branch", else_branch)],
        );
    b.model()
}

fn if_run_test(condition: bool, options: IfOptions, opset: i64) {
    let split_input = if opset == 11 {
        input_f32(&[3], &[1.0, 10.0, 10.0])
    } else {
        input_f32(&[2], &[1.0, 10.0])
    };
    let inputs = [split_input, input_bool(&[1], &[condition]), input_f32(&[1], &[1.0])];
    let expected = match (opset == 11, condition) {
        (_, true) => out_f32(&[1], &[2.0]),
        (false, false) => out_f32(&[1], &[11.0]),
        (true, false) => out_f32(&[2], &[11.0, 11.0]),
    };
    assert_eq!(run(if_model(options, opset), &[], &inputs), vec![expected]);
}

#[test]
fn if_shape_in_main_graph_no_shape_in_subgraph_true() {
    let options = IfOptions { include_dim_values_in_main_graph: true, ..IfOptions::default() };
    if_run_test(true, options, 10);
}

#[test]
fn if_shape_in_main_graph_no_shape_in_subgraph_false() {
    let options = IfOptions { include_dim_values_in_main_graph: true, ..IfOptions::default() };
    if_run_test(false, options, 10);
}

#[test]
fn if_no_shape_in_main_graph_shape_in_subgraph_true() {
    let options = IfOptions { include_dim_values_in_subgraph: true, ..IfOptions::default() };
    if_run_test(true, options, 10);
}

#[test]
fn if_no_shape_in_main_graph_shape_in_subgraph_false() {
    let options = IfOptions { include_dim_values_in_subgraph: true, ..IfOptions::default() };
    if_run_test(false, options, 10);
}

#[test]
fn if_symbolic_shape_in_main_graph_no_shape_in_subgraph_true() {
    let options = IfOptions {
        include_dim_values_in_main_graph: true,
        symbolic_dim_value_in_main_graph: true,
        ..IfOptions::default()
    };
    if_run_test(true, options, 10);
}

#[test]
fn if_symbolic_shape_in_main_graph_no_shape_in_subgraph_false() {
    let options = IfOptions {
        include_dim_values_in_main_graph: true,
        symbolic_dim_value_in_main_graph: true,
        ..IfOptions::default()
    };
    if_run_test(false, options, 10);
}

#[test]
fn if_opset11_then_and_else_branches_produce_different_output_shapes() {
    let options = IfOptions { include_dim_values_in_main_graph: true, ..IfOptions::default() };
    if_run_test(false, options, 11);
}

/// Each branch is only a Constant, which the loader turns into a weight: the branch's output is that weight.
fn if_constant_branches_model() -> (Model, Vec<Weight<'static>>) {
    let branch = |name: &str, tensor: u32| {
        let mut b = Body::new(name, 17);
        b.val("If_output", DataType::F32, fixed(&[1]))
            .weight("If_output", tensor)
            .outputs(&["If_output"]);
        b.graph()
    };
    let mut b = Body::new("main", 17);
    b.val("If_input", DataType::Bool, fixed(&[1]))
        .val("If_output", DataType::F32, fixed(&[1]))
        .inputs(&["If_input"])
        .outputs(&["If_output"])
        .node(
            "if",
            "If",
            &["If_input"],
            &["If_output"],
            vec![
                graph_attr("then_branch", branch("Then", 0)),
                graph_attr("else_branch", branch("Else", 1)),
            ],
        );
    let weights = vec![weight_f32("Then", &[1], &[10.0]), weight_f32("Else", &[1], &[1000.0])];
    (b.model(), weights)
}

#[test]
fn if_conditional_branches_only_contain_constant_nodes_then_branch_execution() {
    let (model, weights) = if_constant_branches_model();
    assert_eq!(run(model, &weights, &[input_bool(&[1], &[true])]), vec![out_f32(&[1], &[10.0])]);
}

#[test]
fn if_conditional_branches_only_contain_constant_nodes_else_branch_execution() {
    let (model, weights) = if_constant_branches_model();
    assert_eq!(run(model, &weights, &[input_bool(&[1], &[false])]), vec![out_f32(&[1], &[1000.0])]);
}

// -------------------------------------------------------------------------------------------------------------------
// Loop, from `loop_test.cc`.

/// The original's `RunOptions` of the Loop tests.
#[derive(Clone, Copy)]
struct LoopOptions {
    include_dim_values_in_main_graph: bool,
    include_dim_values_in_subgraph: bool,
    init_cond_1d_tensor: bool,
    init_iter_num_1d_tensor: bool,
    subgraph_cond_1d_tensor: bool,
    subgraph_iter_num_1d_tensor: bool,
}

impl Default for LoopOptions {
    fn default() -> Self {
        LoopOptions {
            include_dim_values_in_main_graph: true,
            include_dim_values_in_subgraph: false,
            init_cond_1d_tensor: true,
            init_iter_num_1d_tensor: true,
            subgraph_cond_1d_tensor: true,
            subgraph_iter_num_1d_tensor: true,
        }
    }
}

/// The body of the original's `CreateSubgraph`: adds `outer_scope_0` to `loop_var_0`, appends the sum to `loop_var_1`,
/// outputs the iteration number and the sum, and goes on while the sum is under [`SUM_MAX`]. Its constant is weight 0.
fn loop_subgraph(options: LoopOptions) -> Graph {
    let scalar_or_1d = |is_1d: bool| if is_1d { fixed(&[1]) } else { fixed(&[]) };
    let dim = if options.include_dim_values_in_subgraph { fixed(&[1]) } else { rank(1) };
    let mut b = Body::new("Loop subgraph", 12);
    b.val("iter_num_in", DataType::I64, scalar_or_1d(options.subgraph_iter_num_1d_tensor))
        .val("cond_in", DataType::Bool, scalar_or_1d(options.subgraph_cond_1d_tensor))
        .val("loop_var_0_in", DataType::F32, rank(1))
        .val("loop_var_1_in", DataType::F32, rank(1))
        .val(
            "iter_num_float",
            DataType::F32,
            if options.subgraph_iter_num_1d_tensor { rank(1) } else { fixed(&[]) },
        )
        .val("iter_num_float_tensor", DataType::F32, rank(1))
        .val("outer_scope_0", DataType::F32, None)
        .val("sum_0", DataType::F32, dim.clone())
        .val(
            "loop_out_0",
            DataType::F32,
            if options.include_dim_values_in_subgraph { fixed(&[2]) } else { rank(1) },
        )
        .val("loop_var_0_out", DataType::F32, dim)
        .val("loop_var_1_out", DataType::F32, rank(1))
        .val("max_value_out", DataType::F32, fixed(&[1]))
        .val("cond_out", DataType::Bool, fixed(&[1]))
        .weight("max_value_out", 0)
        .inputs(&["iter_num_in", "cond_in", "loop_var_0_in", "loop_var_1_in"])
        .outputs(&["cond_out", "loop_var_0_out", "loop_var_1_out", "loop_out_0"])
        .node("add", "Add", &["outer_scope_0", "loop_var_0_in"], &["sum_0"], Vec::new());
    if options.subgraph_iter_num_1d_tensor {
        b.node(
            "iter_num_cast",
            "Cast",
            &["iter_num_in"],
            &["iter_num_float_tensor"],
            vec![int("to", CAST_TO_FLOAT)],
        );
    } else {
        b.node(
            "iter_num_cast",
            "Cast",
            &["iter_num_in"],
            &["iter_num_float"],
            vec![int("to", CAST_TO_FLOAT)],
        )
        .node(
            "iter_num_unsqueeze",
            "Unsqueeze",
            &["iter_num_float"],
            &["iter_num_float_tensor"],
            vec![ints("axes", &[0])],
        );
    }
    b.node(
        "concat_0",
        "Concat",
        &["iter_num_float_tensor", "sum_0"],
        &["loop_out_0"],
        vec![int("axis", 0)],
    )
    .node("identity", "Identity", &["sum_0"], &["loop_var_0_out"], Vec::new())
    .node(
        "concat_1",
        "Concat",
        &["loop_var_1_in", "sum_0"],
        &["loop_var_1_out"],
        vec![int("axis", 0)],
    )
    .node("sum_less_than_max", "Less", &["sum_0", "max_value_out"], &["cond_out"], Vec::new());
    b.graph()
}

/// The original's `LoopOpTester`: a Cast of `outer_scope_0` in the main graph, which the Loop's body also reads, and
/// the Loop over the other inputs and outputs.
fn loop_model(
    body: Graph,
    loop_inputs: &[&str],
    loop_outputs: &[&str],
    opset: i64,
    dims: bool,
) -> Model {
    let d = |n: &[usize]| if dims { fixed(n) } else { None };
    let mut b = Body::new("main", opset);
    for name in loop_inputs {
        let dtype = match *name {
            "M" => DataType::I64,
            "cond" => DataType::Bool,
            _ => DataType::F32,
        };
        b.val(name, dtype, None);
    }
    b.val("outer_scope_0", DataType::F32, d(&[1])).val("outer_scope_0_out", DataType::I64, d(&[1]));
    for name in loop_outputs {
        let dtype = if *name == "loop_var_0_final" && loop_inputs.len() == 2 {
            DataType::I64
        } else {
            DataType::F32
        };
        b.val(name, dtype, None);
    }
    let mut graph_inputs = loop_inputs.to_vec();
    graph_inputs.push("outer_scope_0");
    let mut graph_outputs = loop_outputs.to_vec();
    graph_outputs.push("outer_scope_0_out");
    b.inputs(&graph_inputs)
        .outputs(&graph_outputs)
        .node(
            "cast",
            "Cast",
            &["outer_scope_0"],
            &["outer_scope_0_out"],
            vec![int("to", CAST_TO_INT64)],
        )
        .node("loop", "Loop", loop_inputs, loop_outputs, vec![graph_attr("body", body)]);
    b.model()
}

const LOOP_INPUTS: [&str; 4] = ["M", "cond", "loop_var_0_orig", "loop_var_1_orig"];
const LOOP_OUTPUTS: [&str; 3] = ["loop_var_0_final", "loop_var_1_final", "loop_out_0_final"];

fn loop_run_test(
    max_iterations: i64,
    loop_var_0_final: f32,
    loop_var_1_final: (&[usize], &[f32]),
    loop_out_0_final: (&[usize], &[f32]),
    options: LoopOptions,
) {
    let model = loop_model(
        loop_subgraph(options),
        &LOOP_INPUTS,
        &LOOP_OUTPUTS,
        8,
        options.include_dim_values_in_main_graph,
    );
    let one_or_scalar = |is_1d: bool| if is_1d { vec![1] } else { Vec::new() };
    let inputs = [
        input_i64(&one_or_scalar(options.init_iter_num_1d_tensor), &[max_iterations]),
        input_bool(&one_or_scalar(options.init_cond_1d_tensor), &[true]),
        input_f32(&[1], &[0.0]),
        input_f32(&[1], &[0.0]),
        input_f32(&[1], &[OUTER_NODE_ADD_VALUE_LOOP]),
    ];
    let weights = [weight_f32("max_value_out", &[1], &[SUM_MAX])];
    assert_eq!(
        run(model, &weights, &inputs),
        vec![
            out_f32(&[1], &[loop_var_0_final]),
            out_f32(loop_var_1_final.0, loop_var_1_final.1),
            out_f32(loop_out_0_final.0, loop_out_0_final.1),
            out_i64(&[1], &[OUTER_NODE_ADD_VALUE_LOOP as i64]),
        ]
    );
}

/// Exits when the sum reaches [`SUM_MAX`]: 3 iterations, as each adds 3.
fn exit_due_to_cond(options: LoopOptions) {
    loop_run_test(
        5,
        OUTER_NODE_ADD_VALUE_LOOP * 3.0,
        (&[4], &[0.0, 3.0, 6.0, 9.0]),
        (&[3, 2], &[0.0, 3.0, 1.0, 6.0, 2.0, 9.0]),
        options,
    );
}

fn exit_due_to_cond_options(
    dim_in_main_graph: bool,
    iter_num_1d: bool,
    cond_1d: bool,
) -> LoopOptions {
    LoopOptions {
        include_dim_values_in_main_graph: dim_in_main_graph,
        include_dim_values_in_subgraph: !dim_in_main_graph,
        init_iter_num_1d_tensor: iter_num_1d,
        init_cond_1d_tensor: cond_1d,
        subgraph_iter_num_1d_tensor: iter_num_1d,
        subgraph_cond_1d_tensor: cond_1d,
    }
}

#[test]
fn loop_exit_due_to_cond_dims_in_main_graph() {
    exit_due_to_cond(exit_due_to_cond_options(true, true, true));
}

#[test]
fn loop_exit_due_to_cond_dims_in_main_graph_scalar_iter() {
    exit_due_to_cond(exit_due_to_cond_options(true, false, true));
}

#[test]
fn loop_exit_due_to_cond_dims_in_main_graph_scalar_cond() {
    exit_due_to_cond(exit_due_to_cond_options(true, true, false));
}

#[test]
fn loop_exit_due_to_cond_dims_in_main_graph_scalar_both() {
    exit_due_to_cond(exit_due_to_cond_options(true, false, false));
}

#[test]
fn loop_exit_due_to_cond_dims_in_sub_graph() {
    exit_due_to_cond(exit_due_to_cond_options(false, true, true));
}

#[test]
fn loop_exit_due_to_cond_dims_in_sub_graph_scalar_iter() {
    exit_due_to_cond(exit_due_to_cond_options(false, false, true));
}

#[test]
fn loop_exit_due_to_cond_dims_in_sub_graph_scalar_cond() {
    exit_due_to_cond(exit_due_to_cond_options(false, true, false));
}

#[test]
fn loop_exit_due_to_cond_dims_in_sub_graph_scalar_both() {
    exit_due_to_cond(exit_due_to_cond_options(false, false, false));
}

/// `M` and `cond` of rank 1 for a body that reads them as scalars, and the other way round.
#[test]
fn loop_subgraph_rank_mismatch() {
    let mut options = LoopOptions {
        include_dim_values_in_main_graph: false,
        include_dim_values_in_subgraph: false,
        subgraph_cond_1d_tensor: false,
        ..LoopOptions::default()
    };
    exit_due_to_cond(options);
    options.init_iter_num_1d_tensor = false;
    options.init_cond_1d_tensor = false;
    options.subgraph_cond_1d_tensor = true;
    exit_due_to_cond(options);
}

#[test]
fn loop_exit_due_to_max_iterations() {
    loop_run_test(
        2,
        OUTER_NODE_ADD_VALUE_LOOP * 2.0,
        (&[3], &[0.0, 3.0, 6.0]),
        (&[2, 2], &[0.0, 3.0, 1.0, 6.0]),
        LoopOptions::default(),
    );
}

/// No iteration: the carried values are the inputs, and the scan output is empty with the rank of the body's output.
#[test]
fn loop_zero_iterations() {
    loop_run_test(0, 0.0, (&[1], &[0.0]), (&[0, 0], &[]), LoopOptions::default());
}

/// An `M` of two elements is refused as the original's `LoopImpl::Initialize` refuses it.
#[test]
fn loop_max_trip_count_that_is_not_a_scalar_is_refused() {
    let model =
        loop_model(loop_subgraph(LoopOptions::default()), &LOOP_INPUTS, &LOOP_OUTPUTS, 8, false);
    let inputs = [
        input_i64(&[2], &[5, 5]),
        input_bool(&[1], &[true]),
        input_f32(&[1], &[0.0]),
        input_f32(&[1], &[0.0]),
        input_f32(&[1], &[OUTER_NODE_ADD_VALUE_LOOP]),
    ];
    let weights = [weight_f32("max_value_out", &[1], &[SUM_MAX])];
    expect_failure(
        model,
        &weights,
        &inputs,
        "'Loop' input 'M' should be a scalar tensor. Got shape of {2}",
    );
}

/// The original's `Loop.BodyInputAlsoInitializerIsRejected`: the carried input of the body is also one of its
/// weights.
#[test]
fn loop_body_input_also_initializer_is_rejected() {
    let mut b = Body::new("Loop body with initializer-backed input", 13);
    b.val("iter_num_in", DataType::I64, fixed(&[1]))
        .val("cond_in", DataType::Bool, fixed(&[1]))
        .val("state_in", DataType::F32, fixed(&[1]))
        .val("cond_out", DataType::Bool, fixed(&[1]))
        .val("state_out", DataType::F32, fixed(&[1]))
        .inputs(&["iter_num_in", "cond_in", "state_in"])
        .outputs(&["cond_out", "state_out"])
        .weight("state_in", 0)
        .node("cond_identity", "Identity", &["cond_in"], &["cond_out"], Vec::new())
        .node("state_identity", "Identity", &["state_in"], &["state_out"], Vec::new());
    let model = loop_model(b.graph(), &["M", "cond", "state"], &["final_state"], 13, true);
    let weights = [weight_f32("state_in", &[1], &[0.0])];
    let inputs = [
        input_i64(&[1], &[1]),
        input_bool(&[1], &[true]),
        input_f32(&[1], &[1.0]),
        input_f32(&[1], &[OUTER_NODE_ADD_VALUE_LOOP]),
    ];
    expect_failure(
        model,
        &weights,
        &inputs,
        "Subgraph input count does not match the number of inputs provided by the parent node 'loop' (OpType: \
         Loop). Parent provides 3 inputs but the subgraph has 2 inputs that are not also initializers. The subgraph \
         declares a graph input that is also one of its initializers, which is not supported for the body of a Loop \
         or Scan node.",
    );
}

/// The body forwards its `cond` and outer `outer_scope_0`: it never ends by itself.
fn endless_loop_model() -> Model {
    let mut b = Body::new("Infinite Loop subgraph", 8);
    b.val("iter_num_in", DataType::I64, fixed(&[1]))
        .val("cond_in", DataType::Bool, fixed(&[1]))
        .val("fake_in", DataType::F32, rank(1))
        .val("outer_scope_0", DataType::F32, rank(1))
        .val("cond_out", DataType::Bool, fixed(&[1]))
        .val("loop_var_0_out", DataType::F32, rank(1))
        .inputs(&["iter_num_in", "cond_in", "fake_in"])
        .outputs(&["cond_out", "loop_var_0_out"])
        .node("cond_in_identity", "Identity", &["cond_in"], &["cond_out"], Vec::new())
        .node("loop_var_out", "Identity", &["outer_scope_0"], &["loop_var_0_out"], Vec::new());
    loop_model(b.graph(), &["M", "cond", "fake"], &["loop_var_0_final"], 8, true)
}

fn endless_loop_inputs() -> [Tensor<'static>; 4] {
    [
        input_i64(&[1], &[i64::MAX]),
        input_bool(&[1], &[true]),
        input_f32(&[1], &[0.0]),
        input_f32(&[1], &[OUTER_NODE_ADD_VALUE_LOOP]),
    ]
}

/// A cancellation the caller sets after the job asked it `after` times, as the original's test sets its terminate flag
/// from another thread after 3 seconds.
struct CancelAfter {
    after: u64,
    asked: Cell<u64>,
}

impl Cancellation for CancelAfter {
    fn cancelled(&self) -> bool {
        self.asked.set(self.asked.get() + 1);
        self.asked.get() > self.after
    }
}

/// Under Miri the endless Loops stop after fewer asks and nodes ([`crate::miri_sample::both`]): a thousand iterations
/// of the body took the interpreter over six minutes, and the rule is the same at any count.
#[test]
fn loop_infinite_loop_termination() {
    for after in crate::miri_sample::both(1_000, 50) {
        let cancel = CancelAfter { after, asked: Cell::new(0) };
        let run = Run { cancellation: &cancel, ..Run::default() };
        let failure = run_with(endless_loop_model(), &[], &endless_loop_inputs(), &run)
            .expect_err("cancelled");
        assert!(
            matches!(failure, RunFailure::Run(RunError::Budget(BudgetExceeded::Cancelled))),
            "{after}: {failure:?}"
        );
    }
}

/// The same endless Loop with no cancellation stops at the budget of nodes of its job, which counts the nodes of the
/// body: the budget is never passed.
#[test]
fn an_endless_loop_exhausts_the_budget_of_nodes() {
    for nodes in crate::miri_sample::both(1_000, 50) {
        let run = Run { nodes: Some(nodes), ..Run::default() };
        let failure = run_with(endless_loop_model(), &[], &endless_loop_inputs(), &run)
            .expect_err("out of nodes");
        assert!(
            matches!(
                failure,
                RunFailure::Run(RunError::Budget(BudgetExceeded::Nodes { budget })) if budget == nodes
            ),
            "{nodes}: {failure:?}"
        );
    }
}

/// A Loop whose carried value grows by one element each iteration until it passes the memory of the thread fails with
/// a reservation refused, and gives back everything it held. Under Miri the thread has less memory
/// ([`crate::miri_sample::both`]): growing to 4 KiB one element at a time took the interpreter over nine minutes.
#[test]
fn a_loop_that_outgrows_the_memory_of_its_thread_fails() {
    for memory in crate::miri_sample::both(4 << 10, 512) {
        loop_outgrows_memory(memory);
    }
}

fn loop_outgrows_memory(memory: usize) {
    let mut b = Body::new("grow", 12);
    b.val("iter_num_in", DataType::I64, fixed(&[1]))
        .val("cond_in", DataType::Bool, fixed(&[1]))
        .val("acc_in", DataType::F32, rank(1))
        .val("one", DataType::F32, fixed(&[1]))
        .val("cond_out", DataType::Bool, fixed(&[1]))
        .val("acc_out", DataType::F32, rank(1))
        .weight("one", 0)
        .inputs(&["iter_num_in", "cond_in", "acc_in"])
        .outputs(&["cond_out", "acc_out"])
        .node("cond_in_identity", "Identity", &["cond_in"], &["cond_out"], Vec::new())
        .node("grow", "Concat", &["acc_in", "one"], &["acc_out"], vec![int("axis", 0)]);
    let model = loop_model(b.graph(), &["M", "cond", "acc"], &["acc_final"], 12, true);
    let inputs = [
        input_i64(&[1], &[i64::MAX]),
        input_bool(&[1], &[true]),
        input_f32(&[1], &[0.0]),
        input_f32(&[1], &[OUTER_NODE_ADD_VALUE_LOOP]),
    ];
    let weights = [weight_f32("one", &[1], &[1.0])];
    let run = Run { memory, ..Run::default() };
    let failure = run_with(model, &weights, &inputs, &run).expect_err("out of memory");
    match failure {
        RunFailure::Run(RunError::Kernel {
            op,
            error: KernelError::Tensor(TensorError::OutOfMemory { .. }),
            ..
        }) => {
            assert_eq!(op, "Concat");
        }
        RunFailure::Run(RunError::Kernel { op, .. }) => assert_eq!(op, "Loop"),
        other => panic!("{other:?}"),
    }
}

/// The original's IterationCountAsOutput: the body outputs its iteration number, so the scan output holds 0, 1, 2.
#[test]
fn loop_iteration_count_as_output() {
    let mut b = Body::new("Iter_num_in subgraph output", 11);
    b.val("iter_num_in", DataType::I64, fixed(&[1]))
        .val("cond_in", DataType::Bool, fixed(&[1]))
        .val("cond_out", DataType::Bool, fixed(&[1]))
        .val("loop_var_0_out", DataType::I64, fixed(&[1]))
        .inputs(&["iter_num_in", "cond_in"])
        .outputs(&["cond_out", "loop_var_0_out"])
        .node("loop_var_out", "Identity", &["iter_num_in"], &["loop_var_0_out"], Vec::new())
        .node("cond_in_identity", "Identity", &["cond_in"], &["cond_out"], Vec::new());
    let model = loop_model(b.graph(), &["M", "cond"], &["loop_var_0_final"], 11, true);
    let inputs = [
        input_i64(&[1], &[3]),
        input_bool(&[1], &[true]),
        input_f32(&[1], &[OUTER_NODE_ADD_VALUE_LOOP]),
    ];
    let outputs = run(model, &[], &inputs);
    assert_eq!(outputs[0], out_i64(&[3, 1], &[0, 1, 2]));
}

/// A body input named as a value of the main graph reads the value the Loop feeds, not the outer one (the original's
/// SubgraphInputShadowsOuterScopeValue, with a graph written here in place of its test file).
#[test]
fn loop_subgraph_input_shadows_outer_scope_value() {
    let mut b = Body::new("shadow", 12);
    b.val("iter_num_in", DataType::I64, fixed(&[1]))
        .val("cond_in", DataType::Bool, fixed(&[1]))
        .val("outer_scope_0", DataType::F32, rank(1))
        .val("cond_out", DataType::Bool, fixed(&[1]))
        .val("sum", DataType::F32, rank(1))
        .inputs(&["iter_num_in", "cond_in", "outer_scope_0"])
        .outputs(&["cond_out", "sum"])
        .node("cond_in_identity", "Identity", &["cond_in"], &["cond_out"], Vec::new())
        .node("add", "Add", &["outer_scope_0", "outer_scope_0"], &["sum"], Vec::new());
    let model = loop_model(b.graph(), &["M", "cond", "start"], &["final"], 12, true);
    let inputs = [
        input_i64(&[1], &[3]),
        input_bool(&[1], &[true]),
        input_f32(&[1], &[1.0]),
        input_f32(&[1], &[OUTER_NODE_ADD_VALUE_LOOP]),
    ];
    assert_eq!(run(model, &[], &inputs)[0], out_f32(&[1], &[8.0]));
}

// -------------------------------------------------------------------------------------------------------------------
// Scan, from `scan_test.cc`.

/// The original's `RunOptions` of the Scan tests. The main graph declares no shapes here: the executor plans each
/// job from the shapes of its inputs, so the original's variants with shapes in the main graph run the same graph.
#[derive(Clone, Copy)]
struct ScanOptions {
    is_v8: bool,
    include_dim_values_in_subgraph: bool,
    include_outer_scope_add: bool,
    scalar_loop_state_value: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            is_v8: true,
            include_dim_values_in_subgraph: true,
            include_outer_scope_add: false,
            scalar_loop_state_value: false,
        }
    }
}

/// The body of the original's `CreateSubgraph`: adds a constant 1 to the loop state, concatenates the two scan inputs,
/// optionally adds `outer_scope_0`, and splits the result into four outputs of one element. Its constant is weight 0.
fn scan_subgraph(options: ScanOptions) -> Graph {
    let state = if options.scalar_loop_state_value {
        fixed(&[])
    } else if options.include_dim_values_in_subgraph {
        fixed(&[1])
    } else {
        rank(1)
    };
    let pair = if options.include_dim_values_in_subgraph { fixed(&[2]) } else { rank(1) };
    let four = if options.include_dim_values_in_subgraph { fixed(&[4]) } else { rank(1) };
    let mut b = Body::new("scan body", if options.is_v8 { 8 } else { 11 });
    b.val("constant_1", DataType::F32, state.clone())
        .val("loop_state_in_1", DataType::F32, state.clone())
        .val("loop_state_out_1", DataType::F32, state)
        .val("concat_in_0", DataType::F32, pair.clone())
        .val("concat_in_1", DataType::F32, pair)
        .val("concat_out_1", DataType::F32, four)
        .val("outer_scope_0", DataType::F32, fixed(&[1]))
        .val("add_out_1", DataType::F32, fixed(&[4]));
    for i in 0..4 {
        b.val(&format!("split_out_{i}"), DataType::F32, fixed(&[1]));
    }
    b.weight("constant_1", 0)
        .inputs(&["loop_state_in_1", "concat_in_0", "concat_in_1"])
        .outputs(&["loop_state_out_1", "split_out_0", "split_out_1", "split_out_2", "split_out_3"])
        .node("add", "Add", &["constant_1", "loop_state_in_1"], &["loop_state_out_1"], Vec::new())
        .node(
            "concat",
            "Concat",
            &["concat_in_0", "concat_in_1"],
            &["concat_out_1"],
            vec![int("axis", 0)],
        );
    let split_in = if options.include_outer_scope_add {
        b.node(
            "post_concat_add",
            "Add",
            &["concat_out_1", "outer_scope_0"],
            &["add_out_1"],
            Vec::new(),
        );
        "add_out_1"
    } else {
        "concat_out_1"
    };
    b.node(
        "split",
        "Split",
        &[split_in],
        &["split_out_0", "split_out_1", "split_out_2", "split_out_3"],
        vec![int("axis", 0), ints("split", &[1, 1, 1, 1])],
    );
    b.graph()
}

/// The weights of a Scan model: the body's constant 1, then the main graph's `outer_scope_constant`.
fn scan_weights(scalar: bool) -> [Weight<'static>; 2] {
    let dims: &[usize] = if scalar { &[] } else { &[1] };
    [
        weight_f32("constant_1", dims, &[1.0]),
        weight_f32("outer_scope_constant", &[1], &[OUTER_NODE_ADD_VALUE_SCAN]),
    ]
}

/// The original's `ScanOpTester`: `outer_scope_0` through an Identity of a Constant, then the Scan.
fn scan_model(
    body: Graph,
    opset: i64,
    scan_inputs: &[&str],
    scan_outputs: &[&str],
    attributes: Vec<Attribute>,
) -> Model {
    let mut b = Body::new("main", opset);
    b.val("outer_scope_constant", DataType::F32, fixed(&[1])).val(
        "outer_scope_0",
        DataType::F32,
        fixed(&[1]),
    );
    let mut graph_inputs = Vec::new();
    for name in scan_inputs.iter().filter(|n| !n.is_empty()) {
        let dtype = if *name == "sequence_lens" { DataType::I64 } else { DataType::F32 };
        b.val(name, dtype, None);
        graph_inputs.push(*name);
    }
    for name in scan_outputs {
        b.val(name, DataType::F32, None);
    }
    let mut all = vec![graph_attr("body", body)];
    all.extend(attributes);
    b.weight("outer_scope_constant", 1)
        .inputs(&graph_inputs)
        .outputs(scan_outputs)
        .node(
            "outer_scope_id",
            "Identity",
            &["outer_scope_constant"],
            &["outer_scope_0"],
            Vec::new(),
        )
        .node("scan", "Scan", scan_inputs, scan_outputs, all);
    b.model()
}

const SCAN_OUTPUTS: [&str; 5] =
    ["scan_loop_state_out_0", "scan_output_0", "scan_output_1", "scan_output_2", "scan_output_3"];

/// The expected values of one Scan run.
struct ScanCase<'a> {
    loop_state_in: &'a [f32],
    input_0: &'a [f32],
    input_1: &'a [f32],
    loop_state_out: &'a [f32],
    outputs: [&'a [f32]; 4],
}

/// The original's `RunTest_v8`: inputs of `[batch, max_sequence_len, input_size]`.
fn scan_run_test_v8(
    batch_size: usize,
    max_sequence_len: usize,
    input_size: usize,
    directions: Option<&[i64]>,
    sequence_lens: Option<&[i64]>,
    case: &ScanCase<'_>,
    options: ScanOptions,
) -> Result<Vec<Out>, RunFailure> {
    let mut attributes = vec![int("num_scan_inputs", 2)];
    if let Some(d) = directions {
        attributes.push(ints("directions", d));
    }
    let lens = if sequence_lens.is_some() { "sequence_lens" } else { "" };
    let model = scan_model(
        scan_subgraph(options),
        8,
        &[lens, "scan_loop_state_in_0", "scan_input_0", "scan_input_1"],
        &SCAN_OUTPUTS,
        attributes,
    );
    let mut state_shape = vec![batch_size];
    if !options.scalar_loop_state_value {
        state_shape.push(1);
    }
    let input_shape = [batch_size, max_sequence_len, input_size];
    let mut inputs = Vec::new();
    if let Some(l) = sequence_lens {
        inputs.push(input_i64(&[batch_size], l));
    }
    inputs.push(input_f32(&state_shape, case.loop_state_in));
    inputs.push(input_f32(&input_shape, case.input_0));
    inputs.push(input_f32(&input_shape, case.input_1));
    let outputs =
        run_with(model, &scan_weights(options.scalar_loop_state_value), &inputs, &Run::default())?;
    let output_shape = [batch_size, max_sequence_len, 1];
    let mut expected = vec![out_f32(&state_shape, case.loop_state_out)];
    expected.extend(case.outputs.iter().map(|o| out_f32(&output_shape, o)));
    assert_eq!(outputs, expected);
    Ok(outputs)
}

/// The original's attributes of `RunTest_v9`, each absent when `None`.
#[derive(Clone, Copy, Default)]
struct ScanAxes<'a> {
    input_directions: Option<&'a [i64]>,
    output_directions: Option<&'a [i64]>,
    input_axes: Option<&'a [i64]>,
    output_axes: Option<&'a [i64]>,
}

/// The original's `RunTest_v9`: inputs of `[sequence_len, input_size]`, outputs of `[sequence_len, 1]` moved to their
/// output axis.
fn scan_run_test_v9(
    sequence_len: usize,
    input_size: usize,
    axes: ScanAxes<'_>,
    case: &ScanCase<'_>,
    options: ScanOptions,
) -> Result<Vec<Out>, RunFailure> {
    let mut attributes = vec![int("num_scan_inputs", 2)];
    let named = [
        ("scan_input_directions", axes.input_directions),
        ("scan_output_directions", axes.output_directions),
        ("scan_input_axes", axes.input_axes),
        ("scan_output_axes", axes.output_axes),
    ];
    for (name, v) in named {
        if let Some(v) = v {
            attributes.push(ints(name, v));
        }
    }
    let options = ScanOptions { is_v8: false, ..options };
    let model = scan_model(
        scan_subgraph(options),
        11,
        &["scan_loop_state_in_0", "scan_input_0", "scan_input_1"],
        &SCAN_OUTPUTS,
        attributes,
    );
    let state_shape: Vec<usize> =
        if options.scalar_loop_state_value { Vec::new() } else { vec![1] };
    let input_shape = [sequence_len, input_size];
    let inputs = [
        input_f32(&state_shape, case.loop_state_in),
        input_f32(&input_shape, case.input_0),
        input_f32(&input_shape, case.input_1),
    ];
    let outputs =
        run_with(model, &scan_weights(options.scalar_loop_state_value), &inputs, &Run::default())?;
    let output_shape = |i: usize| match axes.output_axes.and_then(|a| a.get(i)) {
        Some(&a) if a != 0 => vec![1, sequence_len],
        _ => vec![sequence_len, 1],
    };
    let mut expected = vec![out_f32(&state_shape, case.loop_state_out)];
    expected.extend(case.outputs.iter().enumerate().map(|(i, o)| out_f32(&output_shape(i), o)));
    assert_eq!(outputs, expected);
    Ok(outputs)
}

/// The original's `ShortSequenceOneInBatchOneLoopStateVar`.
fn short_sequence_one_in_batch_one_loop_state_var(options: ScanOptions) {
    let adjust = if options.include_outer_scope_add { OUTER_NODE_ADD_VALUE_SCAN } else { 0.0 };
    let outputs = [
        [1.0 + adjust, 4.0 + adjust],
        [2.0 + adjust, 3.0 + adjust],
        [3.0 + adjust, 2.0 + adjust],
        [4.0 + adjust, 1.0 + adjust],
    ];
    let case = ScanCase {
        loop_state_in: &[0.0],
        input_0: &[1.0, 2.0, 4.0, 3.0],
        input_1: &[3.0, 4.0, 2.0, 1.0],
        loop_state_out: &[2.0],
        outputs: [&outputs[0], &outputs[1], &outputs[2], &outputs[3]],
    };
    let result = if options.is_v8 {
        scan_run_test_v8(1, 2, 2, None, None, &case, options)
    } else {
        scan_run_test_v9(2, 2, ScanAxes::default(), &case, options)
    };
    result.unwrap_or_else(|e| panic!("it runs: {}", e.message()));
}

fn scan_options(is_v8: bool, sub: bool, outer: bool, scalar: bool) -> ScanOptions {
    ScanOptions {
        is_v8,
        include_dim_values_in_subgraph: sub,
        include_outer_scope_add: outer,
        scalar_loop_state_value: scalar,
    }
}

#[test]
fn scan8_short_sequence_one_in_batch_one_loop_state_var_no_shape_in_main_graph_type_and_shape_in_subgraph()
 {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(true, true, false, false));
}

#[test]
fn scan9_short_sequence_one_in_batch_one_loop_state_var_no_shape_in_main_graph_type_and_shape_in_subgraph()
 {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(false, true, false, false));
}

#[test]
fn scan8_short_sequence_one_in_batch_one_loop_state_var_shape_in_main_graph_no_type_and_shape_in_subgraph()
 {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(true, false, false, false));
}

#[test]
fn scan9_short_sequence_one_in_batch_one_loop_state_var_shape_in_main_graph_no_type_and_shape_in_subgraph()
 {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(false, false, false, false));
}

#[test]
fn scan8_short_sequence_one_in_batch_one_loop_state_var_no_shape_in_main_graph_no_type_and_shape_in_subgraph()
 {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(true, false, false, false));
}

#[test]
fn scan9_short_sequence_one_in_batch_one_loop_state_var_no_shape_in_main_graph_no_type_and_shape_in_subgraph()
 {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(false, false, false, false));
}

#[test]
fn scan8_onnx_scalar_loop_state() {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(true, false, false, true));
}

#[test]
fn scan9_onnx_scalar_loop_state() {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(false, false, false, true));
}

#[test]
fn scan8_outer_scope_access_no_shape_in_main_graph_type_and_shape_in_subgraph() {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(true, true, true, false));
}

#[test]
fn scan9_outer_scope_access_no_shape_in_main_graph_type_and_shape_in_subgraph() {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(false, true, true, false));
}

#[test]
fn scan8_outer_scope_access_shape_in_main_graph_no_type_and_shape_in_subgraph() {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(true, false, true, false));
}

#[test]
fn scan9_outer_scope_access_shape_in_main_graph_no_type_and_shape_in_subgraph() {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(false, false, true, false));
}

#[test]
fn scan8_outer_scope_access_no_shape_in_main_graph_no_type_and_shape_in_subgraph() {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(true, false, true, false));
}

#[test]
fn scan9_outer_scope_access_no_shape_in_main_graph_no_type_and_shape_in_subgraph() {
    short_sequence_one_in_batch_one_loop_state_var(scan_options(false, false, true, false));
}

fn ok(result: Result<Vec<Out>, RunFailure>) {
    result.unwrap_or_else(|e| panic!("it runs: {}", e.message()));
}

#[test]
fn scan8_short_sequence_two_in_batch_one_loop_state_var() {
    let case = ScanCase {
        loop_state_in: &[0.0, 10.0],
        input_0: &[1.0, 2.0, 4.0, 3.0, -1.0, -2.0, -4.0, -3.0],
        input_1: &[3.0, 4.0, 2.0, 1.0, -3.0, -4.0, -2.0, -1.0],
        loop_state_out: &[2.0, 12.0],
        outputs: [
            &[1.0, 4.0, -1.0, -4.0],
            &[2.0, 3.0, -2.0, -3.0],
            &[3.0, 2.0, -3.0, -2.0],
            &[4.0, 1.0, -4.0, -1.0],
        ],
    };
    ok(scan_run_test_v8(2, 2, 2, None, None, &case, ScanOptions::default()));
}

#[test]
fn scan8_mixed_sequence_lens() {
    let case = ScanCase {
        loop_state_in: &[0.0, 10.0, 1.0],
        input_0: &[1.0, 2.0, 4.0, 3.0, -1.0, -2.0, -4.0, -3.0, 10.0, 11.0, 12.0, 13.0],
        input_1: &[3.0, 4.0, 2.0, 1.0, -3.0, -4.0, -2.0, -1.0, 22.0, 33.0, 44.0, 55.0],
        loop_state_out: &[1.0, 12.0, 3.0],
        outputs: [
            &[1.0, 0.0, -1.0, -4.0, 10.0, 12.0],
            &[2.0, 0.0, -2.0, -3.0, 11.0, 13.0],
            &[3.0, 0.0, -3.0, -2.0, 22.0, 44.0],
            &[4.0, 0.0, -4.0, -1.0, 33.0, 55.0],
        ],
    };
    ok(scan_run_test_v8(3, 2, 2, None, Some(&[1, 2, 2]), &case, ScanOptions::default()));
}

#[test]
fn scan8_mixed_sequence_lens_reverse() {
    let case = ScanCase {
        loop_state_in: &[0.0, 10.0],
        input_0: &[1.0, 2.0, 400.0, 300.0, -1.0, -2.0, -4.0, -3.0],
        input_1: &[3.0, 4.0, 200.0, 100.0, -3.0, -4.0, -2.0, -1.0],
        loop_state_out: &[1.0, 12.0],
        outputs: [
            &[1.0, 0.0, -4.0, -1.0],
            &[2.0, 0.0, -3.0, -2.0],
            &[3.0, 0.0, -2.0, -3.0],
            &[4.0, 0.0, -1.0, -4.0],
        ],
    };
    ok(scan_run_test_v8(2, 2, 2, Some(&[1, 1]), Some(&[1, 2]), &case, ScanOptions::default()));
}

#[test]
fn scan8_short_sequence_two_in_batch_one_loop_state_var_reverse_first_input() {
    let case = ScanCase {
        loop_state_in: &[0.0, 10.0],
        input_0: &[1.0, 2.0, 4.0, 3.0, -1.0, -2.0, -4.0, -3.0],
        input_1: &[3.0, 4.0, 2.0, 1.0, -3.0, -4.0, -2.0, -1.0],
        loop_state_out: &[2.0, 12.0],
        outputs: [
            &[4.0, 1.0, -4.0, -1.0],
            &[3.0, 2.0, -3.0, -2.0],
            &[3.0, 2.0, -3.0, -2.0],
            &[4.0, 1.0, -4.0, -1.0],
        ],
    };
    ok(scan_run_test_v8(2, 2, 2, Some(&[1, 0]), None, &case, ScanOptions::default()));
}

fn v9_case<'a>(input_0: &'a [f32], input_1: &'a [f32], outputs: [&'a [f32]; 4]) -> ScanCase<'a> {
    ScanCase { loop_state_in: &[0.0], input_0, input_1, loop_state_out: &[2.0], outputs }
}

#[test]
fn scan9_reversed_input() {
    let case = v9_case(
        &[1.0, 2.0, 3.0, 4.0],
        &[11.0, 12.0, 13.0, 14.0],
        [&[1.0, 3.0], &[2.0, 4.0], &[13.0, 11.0], &[14.0, 12.0]],
    );
    let axes = ScanAxes { input_directions: Some(&[0, 1]), ..ScanAxes::default() };
    ok(scan_run_test_v9(2, 2, axes, &case, ScanOptions::default()));
}

#[test]
fn scan9_reversed_output() {
    let case = v9_case(
        &[1.0, 2.0, 3.0, 4.0],
        &[11.0, 12.0, 13.0, 14.0],
        [&[1.0, 3.0], &[4.0, 2.0], &[13.0, 11.0], &[12.0, 14.0]],
    );
    let axes = ScanAxes { output_directions: Some(&[0, 1, 1, 0]), ..ScanAxes::default() };
    ok(scan_run_test_v9(2, 2, axes, &case, ScanOptions::default()));
}

#[test]
fn scan9_transpose_input() {
    let case = v9_case(
        &[1.0, 3.0, 2.0, 4.0],
        &[11.0, 13.0, 12.0, 14.0],
        [&[1.0, 3.0], &[2.0, 4.0], &[11.0, 13.0], &[12.0, 14.0]],
    );
    let axes = ScanAxes { input_axes: Some(&[1, -1]), ..ScanAxes::default() };
    ok(scan_run_test_v9(2, 2, axes, &case, ScanOptions::default()));
}

#[test]
fn scan9_transpose_output() {
    let case = v9_case(
        &[1.0, 2.0, 3.0, 4.0],
        &[11.0, 12.0, 13.0, 14.0],
        [&[1.0, 3.0], &[2.0, 4.0], &[11.0, 13.0], &[12.0, 14.0]],
    );
    let axes = ScanAxes { output_axes: Some(&[1, -1, 0, 0]), ..ScanAxes::default() };
    ok(scan_run_test_v9(2, 2, axes, &case, ScanOptions::default()));
}

/// A body that passes its one scan input through: the output of `[2, 1, 1]` moves its axis 0 to axis 2.
#[test]
fn scan9_transpose_output_dim2() {
    let mut body = Body::new("ScanBody", 9);
    body.val("scan_in_1", DataType::F32, fixed(&[1, 1]))
        .val("scan_out_1", DataType::F32, fixed(&[1, 1]))
        .inputs(&["scan_in_1"])
        .outputs(&["scan_out_1"])
        .node("pass_through", "Identity", &["scan_in_1"], &["scan_out_1"], Vec::new());
    let mut b = Body::new("main", 9);
    b.val("scan_input_1", DataType::F32, None)
        .val("scan_output_1", DataType::F32, None)
        .inputs(&["scan_input_1"])
        .outputs(&["scan_output_1"])
        .node(
            "scan",
            "Scan",
            &["scan_input_1"],
            &["scan_output_1"],
            vec![
                graph_attr("body", body.graph()),
                int("num_scan_inputs", 1),
                ints("scan_output_axes", &[2]),
            ],
        );
    assert_eq!(
        run(b.model(), &[], &[input_f32(&[2, 1, 1], &[1.0, 2.0])]),
        vec![out_f32(&[1, 1, 2], &[1.0, 2.0])]
    );
}

/// The original's InvalidInput, for the checks of the kernel: directions outside 0 and 1, a number of directions that
/// does not match the inputs or outputs, and an input axis outside the rank of the input.
fn invalid_input(is_v8: bool) {
    let zeros: [&[f32]; 4] = [&[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0]];
    let case = ScanCase {
        loop_state_in: &[0.0],
        input_0: &[1.0, 2.0, 3.0, 4.0],
        input_1: &[-1.0, -2.0, -3.0, -4.0],
        loop_state_out: &[1.0],
        outputs: zeros,
    };
    let options = ScanOptions { is_v8, ..ScanOptions::default() };
    let fails = |result: Result<Vec<Out>, RunFailure>, message: &str| {
        let failure = result.expect_err("it fails");
        assert!(
            failure.message().contains(message),
            "{} does not say {message}",
            failure.message()
        );
    };
    if is_v8 {
        fails(
            scan_run_test_v8(1, 2, 2, Some(&[2, 1]), None, &case, options),
            "Invalid values in 'directions'.",
        );
        fails(
            scan_run_test_v8(1, 2, 2, Some(&[1, 0, 1]), None, &case, options),
            "Number of entries in 'directions' was 3 but expected 2",
        );
        return;
    }
    let with = |axes: ScanAxes<'_>| scan_run_test_v9(2, 2, axes, &case, options);
    fails(
        with(ScanAxes { input_directions: Some(&[2, 1]), ..ScanAxes::default() }),
        "Invalid values in 'scan_input_directions'.",
    );
    fails(
        with(ScanAxes { output_directions: Some(&[0, 2, 1, 0]), ..ScanAxes::default() }),
        "Invalid values in 'scan_output_directions'.",
    );
    fails(
        with(ScanAxes { input_directions: Some(&[1, 0, 1]), ..ScanAxes::default() }),
        "Number of entries in 'scan_input_directions' was 3 but expected 2",
    );
    fails(
        with(ScanAxes { output_directions: Some(&[1, 0, 1]), ..ScanAxes::default() }),
        "Number of entries in 'scan_output_directions' was 3 but expected 4",
    );
    fails(
        with(ScanAxes { input_axes: Some(&[2, -1]), ..ScanAxes::default() }),
        "Invalid value in scan_input_axes for input 0 of 2. Input tensor rank was 2",
    );
}

#[test]
fn scan8_invalid_input() {
    invalid_input(true);
}

/// The original's `Scan8.NumScanInputs*` (fix between 1.29.0 and 1.31.1, 026 T338): the opset 8 Scan of
/// `RunTest_v8` with `num_scan_inputs` set to `value`, which must fail with `message`.
fn scan8_num_scan_inputs_fails(value: i64, message: &str) {
    let model = scan_model(
        scan_subgraph(ScanOptions { is_v8: true, ..ScanOptions::default() }),
        8,
        &["", "scan_loop_state_in_0", "scan_input_0", "scan_input_1"],
        &SCAN_OUTPUTS,
        vec![int("num_scan_inputs", value)],
    );
    let inputs = [
        input_f32(&[1, 1], &[0.0]),
        input_f32(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]),
        input_f32(&[1, 2, 2], &[-1.0, -2.0, -3.0, -4.0]),
    ];
    let failure =
        run_with(model, &scan_weights(false), &inputs, &Run::default()).expect_err("it fails");
    assert!(failure.message().contains(message), "{} does not say {message}", failure.message());
}

// Scan8.NumScanInputsExceedsVariadicInputs and Scan8.NumScanInputsIsZero
#[test]
fn scan8_num_scan_inputs_out_of_range() {
    scan8_num_scan_inputs_fails(
        10,
        "Invalid 'num_scan_inputs' of 10. Value must be between 1 and 3",
    );
    scan8_num_scan_inputs_fails(0, "Invalid 'num_scan_inputs' of 0. Value must be between 1 and 3");
}

#[test]
fn scan9_invalid_input() {
    invalid_input(false);
}

// -------------------------------------------------------------------------------------------------------------------
// Subgraphs that read the graphs around them, and the depth of subgraphs.

/// `depth` Ifs, each the then branch of the one around it (the else branch outputs the value of the main graph); the
/// innermost adds `x` of the main graph and `y` of the graph around it, so it reads values of every level.
fn nested_ifs(depth: usize) -> Model {
    fn level(depth: usize, remaining: usize) -> Graph {
        let name = format!("level{depth}");
        let out = format!("out{depth}");
        let mut b = Body::new(&name, 17);
        b.val("x", DataType::F32, fixed(&[1]))
            .val("y", DataType::F32, fixed(&[1]))
            .val("c", DataType::Bool, fixed(&[1]))
            .val(&out, DataType::F32, fixed(&[1]));
        if remaining == 0 {
            b.node("add", "Add", &["x", "y"], &[&out], Vec::new());
        } else {
            let else_branch = {
                let mut e = Body::new(&format!("else{depth}"), 17);
                let else_out = format!("else_out{depth}");
                e.val("x", DataType::F32, fixed(&[1]))
                    .val(&else_out, DataType::F32, fixed(&[1]))
                    .node("pass", "Identity", &["x"], &[&else_out], Vec::new())
                    .outputs(&[&else_out]);
                e.graph()
            };
            b.node(
                "if",
                "If",
                &["c"],
                &[&out],
                vec![
                    graph_attr("then_branch", level(depth + 1, remaining - 1)),
                    graph_attr("else_branch", else_branch),
                ],
            );
        }
        b.outputs(&[&out]);
        b.graph()
    }
    let mut b = Body::new("main", 17);
    b.val("x", DataType::F32, fixed(&[1]))
        .val("y", DataType::F32, fixed(&[1]))
        .val("c", DataType::Bool, fixed(&[1]))
        .val("out", DataType::F32, fixed(&[1]))
        .inputs(&["x", "y", "c"])
        .outputs(&["out"]);
    if depth == 0 {
        b.node("add", "Add", &["x", "y"], &["out"], Vec::new());
    } else {
        let else_branch = {
            let mut e = Body::new("else", 17);
            e.val("x", DataType::F32, fixed(&[1]))
                .val("else_out", DataType::F32, fixed(&[1]))
                .node("pass", "Identity", &["x"], &["else_out"], Vec::new())
                .outputs(&["else_out"]);
            e.graph()
        };
        b.node(
            "if",
            "If",
            &["c"],
            &["out"],
            vec![
                graph_attr("then_branch", level(1, depth - 1)),
                graph_attr("else_branch", else_branch),
            ],
        );
    }
    b.model()
}

fn nested_inputs(c: bool) -> [Tensor<'static>; 3] {
    [input_f32(&[1], &[2.0]), input_f32(&[1], &[5.0]), input_bool(&[1], &[c])]
}

/// Subgraphs read `x`, `y` and `c` of the main graph three levels up, and the else branch at the bottom too.
#[test]
fn subgraphs_read_values_of_every_graph_around_them() {
    assert_eq!(run(nested_ifs(3), &[], &nested_inputs(true)), vec![out_f32(&[1], &[7.0])]);
    assert_eq!(run(nested_ifs(3), &[], &nested_inputs(false)), vec![out_f32(&[1], &[2.0])]);
}

/// Subgraphs 8 levels deep, the limit of `contracts/graph-runtime.md`, pass the load check and run; 9 levels are refused.
#[test]
fn subgraphs_at_the_depth_limit_run_and_one_more_is_refused() {
    let limit = GraphLimits::default().max_subgraph_depth;
    let at_limit = nested_ifs(limit);
    check_model(&at_limit, 0, &GraphLimits::default()).expect("at the limit");
    assert_eq!(run(at_limit, &[], &nested_inputs(true)), vec![out_f32(&[1], &[7.0])]);
    let past = nested_ifs(limit + 1);
    assert_eq!(
        check_model(&past, 0, &GraphLimits::default()),
        Err(GraphError::SubgraphTooDeep { limit })
    );
}

/// Every node of a subgraph counts in the budget of the job: a Loop of 3 iterations of a body of 2 nodes, plus the
/// Loop and the Cast, runs in 8 nodes and not in 7.
#[test]
fn the_nodes_of_a_subgraph_count_in_the_budget_of_its_job() {
    let model = || {
        let mut b = Body::new("count", 11);
        b.val("iter_num_in", DataType::I64, fixed(&[1]))
            .val("cond_in", DataType::Bool, fixed(&[1]))
            .val("cond_out", DataType::Bool, fixed(&[1]))
            .val("loop_var_0_out", DataType::I64, fixed(&[1]))
            .inputs(&["iter_num_in", "cond_in"])
            .outputs(&["cond_out", "loop_var_0_out"])
            .node("loop_var_out", "Identity", &["iter_num_in"], &["loop_var_0_out"], Vec::new())
            .node("cond_in_identity", "Identity", &["cond_in"], &["cond_out"], Vec::new());
        loop_model(b.graph(), &["M", "cond"], &["loop_var_0_final"], 11, true)
    };
    let inputs = [
        input_i64(&[1], &[3]),
        input_bool(&[1], &[true]),
        input_f32(&[1], &[OUTER_NODE_ADD_VALUE_LOOP]),
    ];
    let enough = Run { nodes: Some(8), ..Run::default() };
    assert!(run_with(model(), &[], &inputs, &enough).is_ok());
    let short = Run { nodes: Some(7), ..Run::default() };
    let failure = run_with(model(), &[], &inputs, &short).expect_err("out of nodes");
    assert!(
        matches!(failure, RunFailure::Run(RunError::Budget(BudgetExceeded::Nodes { budget: 7 }))),
        "{failure:?}"
    );
}
