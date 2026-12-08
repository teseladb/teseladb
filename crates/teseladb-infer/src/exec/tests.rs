// Origin: 4e64cb079d57ce2111c2367ecbf4f53dd060d98bed19f417f1bf1ed85dfcfe89
//! The execution of a prepared graph (026 FR-122, FR-123, T275), with the original's tests of its execution frame
//! (`test/framework/execution_frame_test.cc`) that hold for the CPU: a value the frame reserves has its type and
//! shape, a value fed in is the caller's tensor and not a copy, an output whose shape differs from the declared one
//! still runs (the original only warns), two inputs that give one named dimension two sizes are refused, a weight that
//! is an output of the graph comes out as a copy, and one model runs with two shapes of its inputs one after the other.
//! The tests of the original that need its session (its sparse tensors, its outputs given beforehand by the caller and
//! its training build) stay out.
//!
//! Then the bounds of a job: a batch that does not fit in the memory of its thread fails before any node runs, a
//! reservation whose size depends on the data is checked against the limit, the memory is back to idle after the job,
//! the budget of nodes and the deadline cut the job between two nodes, a cancellation is honoured between two nodes,
//! a value that is not a finite number in an output fails the job with its reason, a kernel's failure names its node
//! as the original does, a kernel reads a weight of the file where it lies, and each kernel gets the size of the
//! second-level cache the node read.
//!
//! The kernels of these tests stand for those of `teseladb-infer-ops`, under the names of standard operators.

use std::cell::Cell;

use super::arena::Arena;
use super::budget::{Budget, BudgetExceeded, Cancellation, Deadline, NoDeadline, NotCancelled};
use super::executor::{Job, RunError, SequentialExecutor};
use super::frame::ExecutionFrame;
use super::kernel::{KernelContext, KernelError, KernelInfo, OpKernel, Sequential};
use super::registry::{KernelDef, KernelRegistry};
use crate::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use crate::plan::cpu_adjust::CpuTarget;
use crate::plan::memory_plan::PlanCache;
use crate::plan::prepare::{PreparedModel, prepare};
use crate::tensor::{DataType, Dim, JobMemory, SymbolicShape, Tensor, TensorError, TensorShape};

mod registry_cases;

/// The standard opset of the test models.
const OPSET: i64 = 17;
/// The first versions of the schemas the test kernels are registered for, at [`OPSET`].
const RELU_SINCE: i64 = 14;
const MATMUL_SINCE: i64 = 13;
const LOG_SINCE: i64 = 13;
const SIZE_SINCE: i64 = 13;
const CONSTANT_OF_SHAPE_SINCE: i64 = 9;
/// The CPU the test models are prepared for.
const FLOAT_KERNEL: &str = "neon";
const QUANT_KERNEL: &str = "dot";
/// Memory of a thread that holds every test job.
const THREAD_MEMORY: usize = 1 << 20;
/// The size of the second-level cache the node read, as sysfs lists it on a machine with 2 MiB.
const L2_CACHE_BYTES: usize = 2 << 20;

// -------------------------------------------------------------------------------------------------------------------
// Test kernels.

fn shape(dims: &[usize]) -> TensorShape {
    TensorShape::new(dims).expect("a shape")
}

fn kernel_shape(dims: &[usize]) -> Result<TensorShape, KernelError> {
    TensorShape::new(dims).map_err(|e| KernelError::Tensor(TensorError::from(e)))
}

/// `max(x, 0)` of `f32`.
struct Relu;

impl OpKernel for Relu {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let s = *x.shape();
        let x = x.as_slice::<f32>()?;
        let y = ctx.required_output(0, s)?.as_mut_slice::<f32>()?;
        for (o, v) in y.iter_mut().zip(x) {
            *o = v.max(0.0);
        }
        Ok(())
    }
}

/// The natural logarithm of `f32`: `-inf` for 0.
struct Log;

impl OpKernel for Log {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let s = *x.shape();
        let x = x.as_slice::<f32>()?;
        let y = ctx.required_output(0, s)?.as_mut_slice::<f32>()?;
        for (o, v) in y.iter_mut().zip(x) {
            *o = v.ln();
        }
        Ok(())
    }
}

/// The product of two `f32` matrices, each read as a slice where it lies.
struct MatMul;

impl OpKernel for MatMul {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let (a, b) = (ctx.required_input(0)?, ctx.required_input(1)?);
        let (m, k, n) = (a.shape().dims()[0], a.shape().dims()[1], b.shape().dims()[1]);
        let (a, b) = (a.as_slice::<f32>()?, b.as_slice::<f32>()?);
        let y = ctx.required_output(0, kernel_shape(&[m, n])?)?.as_mut_slice::<f32>()?;
        for i in 0..m {
            for j in 0..n {
                y[i * n + j] = (0..k).map(|p| a[i * k + p] * b[p * n + j]).sum();
            }
        }
        Ok(())
    }
}

/// A tensor of zeros of the shape its `i64` input holds: its size is known only from the data. A negative dimension
/// fails the node.
struct ConstantOfShape;

impl OpKernel for ConstantOfShape {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dims = ctx.required_input(0)?.as_slice::<i64>()?;
        let dims = dims
            .iter()
            .map(|&d| {
                usize::try_from(d).map_err(|_| KernelError::Invalid(format!("dimension {d}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        ctx.required_output(0, kernel_shape(&dims)?)?;
        Ok(())
    }
}

/// Stands for any kernel that sizes its work to the second-level cache: its one `i64` output is the size the run
/// gave it.
struct CacheProbe;

impl OpKernel for CacheProbe {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let size =
            i64::try_from(ctx.l2_cache_size()).map_err(|_| KernelError::Invalid("size".into()))?;
        ctx.required_output(0, kernel_shape(&[])?)?.as_mut_slice::<i64>()?[0] = size;
        Ok(())
    }
}

fn create_relu(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Relu))
}

fn create_log(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Log))
}

fn create_matmul(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(MatMul))
}

fn create_constant_of_shape(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(ConstantOfShape))
}

fn create_cache_probe(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(CacheProbe))
}

fn registry() -> KernelRegistry {
    let mut r = KernelRegistry::new();
    let defs: [(&str, i64, super::registry::KernelCreateFn); 5] = [
        ("Relu", RELU_SINCE, create_relu),
        ("Log", LOG_SINCE, create_log),
        ("MatMul", MATMUL_SINCE, create_matmul),
        ("ConstantOfShape", CONSTANT_OF_SHAPE_SINCE, create_constant_of_shape),
        ("Size", SIZE_SINCE, create_cache_probe),
    ];
    for (op, since, create) in defs {
        r.register(KernelDef::builder(op).since_version(since).build(), create)
            .expect("registered");
    }
    r
}

// -------------------------------------------------------------------------------------------------------------------
// Test models.

fn value(name: &str, dtype: DataType, dims: Option<Vec<Dim>>) -> Value {
    let shape = dims.map(|d| SymbolicShape::new(d).expect("a shape"));
    Value { name: name.into(), ty: Some(ValueType { dtype, shape }) }
}

fn fixed(dims: &[usize]) -> Option<Vec<Dim>> {
    Some(dims.iter().map(|&d| Dim::Value(d)).collect())
}

fn named(names: &[&str]) -> Option<Vec<Dim>> {
    Some(names.iter().map(|&n| Dim::Param(n.into())).collect())
}

fn node(name: &str, op: &str, inputs: &[u32], outputs: &[u32]) -> Node {
    Node {
        name: name.into(),
        domain: String::new(),
        op_type: op.into(),
        overload: String::new(),
        version: OPSET,
        inputs: inputs.iter().map(|&i| Some(i)).collect(),
        outputs: outputs.iter().map(|&o| Some(o)).collect(),
        attributes: Vec::new(),
    }
}

fn model(values: Vec<Value>, inputs: &[u32], outputs: &[u32], nodes: Vec<Node>) -> Model {
    model_with_weights(values, inputs, outputs, Vec::new(), nodes)
}

fn model_with_weights(
    values: Vec<Value>,
    inputs: &[u32],
    outputs: &[u32],
    initializers: Vec<Initializer>,
    nodes: Vec<Node>,
) -> Model {
    Model {
        opsets: vec![Opset { domain: String::new(), version: OPSET }],
        graph: Graph {
            name: "main".into(),
            values,
            inputs: inputs.to_vec(),
            outputs: outputs.to_vec(),
            initializers,
            nodes,
        },
        functions: Vec::new(),
    }
}

fn prepared<'w>(model: Model, weights: &'w [Weight<'w>]) -> PreparedModel<'w> {
    let cpu = CpuTarget::new(FLOAT_KERNEL, QUANT_KERNEL, false);
    prepare(model, weights, &registry(), cpu, usize::MAX).expect("the model is prepared")
}

/// `y = relu(x)` over `x` of `[N, M]`.
fn relu_model() -> Model {
    model(
        vec![
            value("x", DataType::F32, named(&["N", "M"])),
            value("y", DataType::F32, named(&["N", "M"])),
        ],
        &[0],
        &[1],
        vec![node("relu", "Relu", &[0], &[1])],
    )
}

/// `relu` `count` times in a chain, over `x` of `[2, 2]`.
fn chain_model(count: usize) -> Model {
    let values =
        (0..=count).map(|i| value(&format!("v{i}"), DataType::F32, fixed(&[2, 2]))).collect();
    let nodes =
        (0..count as u32).map(|i| node(&format!("relu{i}"), "Relu", &[i], &[i + 1])).collect();
    model(values, &[0], &[count as u32], nodes)
}

/// Caller's tensors, from memory of their own.
fn input_f32(dims: &[usize], values: Vec<f32>) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(shape(dims), values, &mut memory).expect("an input")
}

fn input_i64(dims: &[usize], values: Vec<i64>) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(shape(dims), values, &mut memory).expect("an input")
}

/// What a job needs besides its inputs: the memory of its thread, the plans the thread keeps and its budget.
struct Thread {
    arena: Arena,
    plans: PlanCache,
}

impl Thread {
    fn new(limit: usize) -> Thread {
        Thread { arena: Arena::new(limit), plans: PlanCache::new() }
    }

    fn run(
        &mut self,
        executor: &SequentialExecutor<'_, '_>,
        inputs: &[Tensor<'_>],
        budget: &mut Budget<'_>,
    ) -> Result<Vec<Tensor<'static>>, RunError> {
        executor.execute(Job {
            inputs,
            arena: &mut self.arena,
            plans: &mut self.plans,
            budget,
            parallel: &Sequential,
            l2_cache_size: L2_CACHE_BYTES,
        })
    }

    /// Runs with no deadline, no cancellation and the default budget of nodes.
    fn run_free(
        &mut self,
        executor: &SequentialExecutor<'_, '_>,
        inputs: &[Tensor<'_>],
    ) -> Result<Vec<Tensor<'static>>, RunError> {
        let mut budget = Budget::new(&NoDeadline, &NotCancelled);
        self.run(executor, inputs, &mut budget)
    }

    /// Gives the outputs of a job back to the memory of the thread, as the caller does once it read them.
    fn give_back(&mut self, outputs: Vec<Tensor<'static>>) {
        for t in outputs {
            t.release(self.arena.memory());
        }
    }
}

// -------------------------------------------------------------------------------------------------------------------
// The original's tests of the execution frame.

#[test]
fn tensor_allocation_test() {
    let mut memory = JobMemory::new(THREAD_MEMORY);
    let mut frame = ExecutionFrame::new(2);
    let t = frame.allocate(0, DataType::F32, shape(&[2, 3]), &mut memory).expect("allocated");
    assert_eq!(*t.shape(), shape(&[2, 3]));
    assert_eq!(t.dtype(), DataType::F32);
    assert!(frame.owns(0));
    assert_eq!(memory.used(), 6 * size_of::<f32>());
    frame.release(0, &mut memory);
    assert!(frame.value(0).is_none());
    assert_eq!(memory.used(), 0);
}

#[test]
fn feed_in_data_test() {
    let x = input_f32(&[3, 2], vec![0.0; 6]);
    let mut frame = ExecutionFrame::new(2);
    frame.feed(0, &x);
    let fed = frame.value(0).expect("fed");
    assert_eq!(*fed.shape(), shape(&[3, 2]));
    assert_eq!(fed.dtype(), DataType::F32);
    // The caller's buffer itself, not a copy.
    assert_eq!(fed.as_slice::<f32>().unwrap().as_ptr(), x.as_slice::<f32>().unwrap().as_ptr());
    assert!(!frame.owns(0));
}

/// A value past the frame: fed and taken it is nothing, it is never reserved, and a computed tensor set there goes
/// back to the memory of the job.
#[test]
fn a_value_past_the_frame_holds_nothing() {
    let mut memory = JobMemory::new(THREAD_MEMORY);
    let x = input_f32(&[2], vec![1.0, 2.0]);
    let mut frame = ExecutionFrame::new(1);
    frame.feed(3, &x);
    assert!(frame.value(3).is_none());
    let err = frame.allocate(3, DataType::F32, shape(&[2]), &mut memory).expect_err("past");
    assert_eq!(err, TensorError::IndexOutOfRange { index: 3, len: 1 });
    assert_eq!(memory.used(), 0);
    let t = Tensor::zeroed(DataType::F32, shape(&[2]), &mut memory).expect("reserved");
    frame.set_computed(3, t, &mut memory);
    assert_eq!(memory.used(), 0);
    assert!(frame.take(3, &mut memory).expect("nothing").is_none());
    frame.release(3, &mut memory);
    assert!(!frame.owns(3));
}

#[test]
fn output_shape_validation_test() {
    // The output declares `[2, 3]` and the kernel computes `[2, 9]`: the original warns and runs.
    let m = model(
        vec![value("x", DataType::F32, None), value("y", DataType::F32, fixed(&[2, 3]))],
        &[0],
        &[1],
        vec![node("node1", "Relu", &[0], &[1])],
    );
    let model = prepared(m, &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let out = thread.run_free(&executor, &[input_f32(&[2, 9], vec![1.0; 18])]).expect("runs");
    assert_eq!(*out[0].shape(), shape(&[2, 9]));
    thread.give_back(out);
    assert!(thread.arena.is_idle());
}

#[test]
fn bad_model_invalid_dim_param_usage() {
    // Both inputs declare `[S, S]`: inputs of `[10, 6]` and `[10, 12]` give `S` two sizes.
    let m = model(
        vec![
            value("x1", DataType::F32, named(&["S", "S"])),
            value("x2", DataType::F32, named(&["S", "S"])),
            value("y", DataType::F32, named(&["S", "S"])),
        ],
        &[0, 1],
        &[2],
        vec![node("relu", "Relu", &[0], &[2])],
    );
    let model = prepared(m, &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let x1 = input_f32(&[10, 6], (0..60).map(|i| i as f32).collect());
    let x2 = input_f32(&[10, 12], (0..120).map(|i| i as f32).collect());
    let mut budget = Budget::new(&NoDeadline, &NotCancelled);
    let err = thread.run(&executor, &[x1, x2], &mut budget).expect_err("refused");
    assert!(matches!(err, RunError::Plan(_)), "{err}");
    assert_eq!(budget.nodes_run(), 0);
    assert!(thread.arena.is_idle());
}

#[test]
fn initializer_as_output() {
    let values: Vec<f32> = vec![1.764_052_4, 0.400_157_2, 0.978_738, 2.240_893, 1.867_558];
    let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    let weights = vec![Weight {
        name: "values".into(),
        dtype: DataType::F32,
        dims: vec![5],
        data: bytes.into(),
    }];
    let m = model_with_weights(
        vec![value("values", DataType::F32, fixed(&[5]))],
        &[],
        &[0],
        vec![Initializer { value: 0, tensor: 0 }],
        Vec::new(),
    );
    let model = prepared(m, &weights);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let out = thread.run_free(&executor, &[]).expect("runs");
    // A copy the caller owns, not the weight of the prepared model.
    assert!(out[0].owns_buffer());
    assert_eq!(out[0].as_slice::<f32>().unwrap(), values.as_slice());
    thread.give_back(out);
    assert!(thread.arena.is_idle());
}

#[test]
fn one_model_runs_two_shapes_of_its_inputs_in_turn() {
    // As the original's `FetchWithMismatchedDynamicShapes` without outputs given beforehand: `[2, 3]`, then `[4, 5]`.
    let model = prepared(relu_model(), &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    for (dims, v) in [(&[2usize, 3][..], 1.0f32), (&[4, 5][..], 2.0)] {
        let n = dims.iter().product();
        let out = thread.run_free(&executor, &[input_f32(dims, vec![v; n])]).expect("runs");
        assert_eq!(*out[0].shape(), shape(dims));
        assert!(out[0].as_slice::<f32>().unwrap().iter().all(|&y| y == v));
        thread.give_back(out);
    }
    assert_eq!(thread.plans.len(), 2);
    assert!(thread.arena.is_idle());
}

// -------------------------------------------------------------------------------------------------------------------
// The bounds of a job.

#[test]
fn a_chain_of_products_gives_the_original_result_and_leaves_the_memory_idle() {
    // The original's `MemPatternTest` graph: `t1 = x1·x2`, `t2 = t1·x3`, `t3 = relu(t2)`, every input of ones.
    let m = model(
        vec![
            value("x1", DataType::F32, fixed(&[1, 2])),
            value("x2", DataType::F32, fixed(&[2, 2])),
            value("x3", DataType::F32, fixed(&[2, 3])),
            value("t1", DataType::F32, fixed(&[1, 2])),
            value("t2", DataType::F32, fixed(&[1, 3])),
            value("t3", DataType::F32, fixed(&[1, 3])),
        ],
        &[0, 1, 2],
        &[5],
        vec![
            node("node1", "MatMul", &[0, 1], &[3]),
            node("node2", "MatMul", &[3, 2], &[4]),
            node("node3", "Relu", &[4], &[5]),
        ],
    );
    let model = prepared(m, &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let inputs = [
        input_f32(&[1, 2], vec![1.0; 2]),
        input_f32(&[2, 2], vec![1.0; 4]),
        input_f32(&[2, 3], vec![1.0; 6]),
    ];
    let out = thread.run_free(&executor, &inputs).expect("runs");
    assert_eq!(out[0].as_slice::<f32>().unwrap(), [4.0, 4.0, 4.0]);
    let stats = thread.arena.stats();
    assert!(stats.max_bytes_in_use >= 3 * size_of::<f32>());
    thread.give_back(out);
    assert!(thread.arena.is_idle());
    assert_eq!(thread.arena.stats().bytes_in_use, 0);
}

#[test]
fn a_batch_that_does_not_fit_in_the_memory_of_its_thread_fails_before_any_node_runs() {
    let model = prepared(chain_model(3), &[]);
    let executor = SequentialExecutor::new(&model);
    // Three values of 16 bytes live at once at most two at a time: less than 32 bytes does not hold the batch.
    let mut thread = Thread::new(20);
    let mut budget = Budget::new(&NoDeadline, &NotCancelled);
    let err = thread
        .run(&executor, &[input_f32(&[2, 2], vec![1.0; 4])], &mut budget)
        .expect_err("too big");
    assert!(matches!(err, RunError::Memory { available: 20, .. }), "{err}");
    assert_eq!(budget.nodes_run(), 0);
    assert!(thread.arena.is_idle());
}

/// A value whose fixed dimensions fit and whose bytes, with the sizes of the batch, pass the address space is a batch
/// that does not fit (026 T376): the job fails with its memory, as any other batch too large, and no node runs.
#[test]
fn a_batch_whose_bytes_pass_the_address_space_fails_with_its_memory_before_any_node_runs() {
    let wide = isize::MAX as usize / 4;
    let m = model(
        vec![
            value("x", DataType::F32, named(&["N"])),
            value("y", DataType::F32, Some(vec![Dim::Param("N".into()), Dim::Value(wide)])),
        ],
        &[0],
        &[1],
        vec![node("relu", "Relu", &[0], &[1])],
    );
    let model = prepared(m, &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let mut budget = Budget::new(&NoDeadline, &NotCancelled);
    let err =
        thread.run(&executor, &[input_f32(&[3], vec![1.0; 3])], &mut budget).expect_err("too big");
    assert!(
        matches!(err, RunError::Memory { needed: usize::MAX, available: THREAD_MEMORY }),
        "{err}"
    );
    assert_eq!(budget.nodes_run(), 0);
    assert!(thread.arena.is_idle());
}

#[test]
fn a_reservation_that_depends_on_the_data_is_checked_against_the_limit() {
    let m = model(
        vec![value("dims", DataType::I64, fixed(&[2])), value("zeros", DataType::F32, None)],
        &[0],
        &[1],
        vec![node("fill", "ConstantOfShape", &[0], &[1])],
    );
    let model = prepared(m, &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(1024);
    let out = thread.run_free(&executor, &[input_i64(&[2], vec![4, 8])]).expect("128 bytes fit");
    assert_eq!(*out[0].shape(), shape(&[4, 8]));
    thread.give_back(out);
    let err = thread
        .run_free(&executor, &[input_i64(&[2], vec![64, 64])])
        .expect_err("16 KiB do not fit");
    assert!(
        matches!(
            err,
            RunError::Kernel { error: KernelError::Tensor(TensorError::OutOfMemory { .. }), .. }
        ),
        "{err}"
    );
    assert!(thread.arena.is_idle());
}

#[test]
fn the_memory_is_back_to_idle_after_a_job_that_fails() {
    let m = model(
        vec![
            value("x", DataType::F32, fixed(&[2, 2])),
            value("r", DataType::F32, fixed(&[2, 2])),
            value("y", DataType::F32, fixed(&[2, 2])),
        ],
        &[0],
        &[2],
        vec![node("relu", "Relu", &[0], &[1]), node("log", "Log", &[1], &[2])],
    );
    let model = prepared(m, &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let err = thread
        .run_free(&executor, &[input_f32(&[2, 2], vec![1.0, 0.0, 2.0, 3.0])])
        .expect_err("log of 0 is not finite");
    assert!(matches!(err, RunError::NonFinite { ref output, index: 1 } if output == "y"), "{err}");
    assert!(err.to_string().contains("'y'"), "{err}");
    assert!(thread.arena.is_idle());
    assert!(thread.arena.stats().max_bytes_in_use > 0);
}

#[test]
fn the_budget_of_nodes_cuts_the_job_between_two_nodes() {
    let model = prepared(chain_model(3), &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let x = input_f32(&[2, 2], vec![1.0; 4]);
    let mut budget = Budget::new(&NoDeadline, &NotCancelled).with_node_budget(2);
    let err =
        thread.run(&executor, std::slice::from_ref(&x), &mut budget).expect_err("over budget");
    assert_eq!(err, RunError::Budget(BudgetExceeded::Nodes { budget: 2 }));
    assert_eq!(budget.nodes_run(), 2);
    assert!(thread.arena.is_idle());
    let mut budget = Budget::new(&NoDeadline, &NotCancelled).with_node_budget(3);
    let out = thread.run(&executor, &[x], &mut budget).expect("within budget");
    assert_eq!(budget.nodes_run(), 3);
    thread.give_back(out);
}

#[test]
fn the_default_budget_of_nodes_is_one_million() {
    let budget = Budget::new(&NoDeadline, &NotCancelled);
    assert_eq!(budget.node_budget(), super::budget::NODE_BUDGET);
    assert_eq!(super::budget::NODE_BUDGET, 1_000_000);
}

/// A deadline that passes after it was asked `left` times.
struct PassesAfter {
    left: Cell<u32>,
}

impl Deadline for PassesAfter {
    fn expired(&self) -> bool {
        let left = self.left.get();
        self.left.set(left.saturating_sub(1));
        left == 0
    }
}

impl Cancellation for PassesAfter {
    fn cancelled(&self) -> bool {
        let left = self.left.get();
        self.left.set(left.saturating_sub(1));
        left == 0
    }
}

#[test]
fn the_deadline_cuts_the_job_between_two_nodes() {
    let model = prepared(chain_model(3), &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let deadline = PassesAfter { left: Cell::new(1) };
    let mut budget = Budget::new(&deadline, &NotCancelled);
    let err = thread
        .run(&executor, &[input_f32(&[2, 2], vec![1.0; 4])], &mut budget)
        .expect_err("past the deadline");
    assert_eq!(err, RunError::Budget(BudgetExceeded::Deadline));
    assert_eq!(budget.nodes_run(), 1);
    assert!(thread.arena.is_idle());
}

#[test]
fn a_cancellation_is_honoured_between_two_nodes() {
    let model = prepared(chain_model(3), &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let cancellation = PassesAfter { left: Cell::new(2) };
    let mut budget = Budget::new(&NoDeadline, &cancellation);
    let err = thread
        .run(&executor, &[input_f32(&[2, 2], vec![1.0; 4])], &mut budget)
        .expect_err("cancelled");
    assert_eq!(err, RunError::Budget(BudgetExceeded::Cancelled));
    assert_eq!(budget.nodes_run(), 2);
    assert!(thread.arena.is_idle());
}

#[test]
fn a_kernel_that_fails_names_its_node_as_the_original_does() {
    let m = model(
        vec![value("dims", DataType::I64, fixed(&[1])), value("zeros", DataType::F32, None)],
        &[0],
        &[1],
        vec![node("fill", "ConstantOfShape", &[0], &[1])],
    );
    let model = prepared(m, &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let err =
        thread.run_free(&executor, &[input_i64(&[1], vec![-1])]).expect_err("negative dimension");
    assert!(
        err.to_string().starts_with(
            "Non-zero status code returned while running ConstantOfShape node. Name:'fill' Status Message: "
        ),
        "{err}"
    );
    assert!(thread.arena.is_idle());
}

#[test]
fn a_kernel_reads_a_weight_of_the_model_file_where_it_lies() {
    // `y = x·w` with `w` a weight of the file, 16 bytes from an address aligned to 4.
    let w: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0];
    let mut file = [0u8; 16 + 4];
    let start = file.as_ptr().align_offset(4);
    for (i, v) in w.iter().enumerate() {
        file[start + 4 * i..start + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
    }
    let weights = vec![Weight {
        name: "w".into(),
        dtype: DataType::F32,
        dims: vec![2, 2],
        data: (&file[start..start + 16]).into(),
    }];
    let m = model_with_weights(
        vec![
            value("x", DataType::F32, fixed(&[1, 2])),
            value("w", DataType::F32, fixed(&[2, 2])),
            value("y", DataType::F32, fixed(&[1, 2])),
        ],
        &[0],
        &[2],
        vec![Initializer { value: 1, tensor: 0 }],
        vec![node("product", "MatMul", &[0, 1], &[2])],
    );
    let model = prepared(m, &weights);
    assert!(!model.constant(1).expect("the weight").owns_buffer());
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let out = thread.run_free(&executor, &[input_f32(&[1, 2], vec![1.0, 1.0])]).expect("runs");
    assert_eq!(out[0].as_slice::<f32>().unwrap(), [4.0, 6.0]);
    thread.give_back(out);
}

#[test]
fn each_kernel_gets_the_size_of_the_second_level_cache_the_node_read() {
    let m = model(
        vec![value("x", DataType::F32, fixed(&[1])), value("size", DataType::I64, fixed(&[]))],
        &[0],
        &[1],
        vec![node("probe", "Size", &[0], &[1])],
    );
    let model = prepared(m, &[]);
    let executor = SequentialExecutor::new(&model);
    let mut thread = Thread::new(THREAD_MEMORY);
    let out = thread.run_free(&executor, &[input_f32(&[1], vec![0.0])]).expect("runs");
    assert_eq!(out[0].as_slice::<i64>().unwrap(), [L2_CACHE_BYTES as i64]);
    thread.give_back(out);
}

#[test]
fn the_memory_of_the_inference_threads_is_split_between_them() {
    let arena = Arena::for_thread(10 << 20, 4);
    assert_eq!(arena.stats().bytes_limit, (10 << 20) / 4);
    assert!(arena.is_idle());
}
