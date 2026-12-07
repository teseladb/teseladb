//! The executor as it runs subgraphs and the main graph (026 T374): a value read by name two graphs up, a weight a
//! kernel packed in the main graph and in a subgraph, the refusals of a kernel that asks for a subgraph the node does
//! not have or feeds it wrongly, the checks of the inputs of a job against the graph, a non-finite `f64` output and an
//! If whose condition is not one element.

use super::{
    Body, RunFailure, create_add, create_identity, fixed, graph_attr, input_bool, input_f32, read,
    run_with, weight_f32,
};
use crate::exec::arena::Arena;
use crate::exec::budget::{Budget, NoDeadline, NotCancelled};
use crate::exec::executor::{Job, RunError, SequentialExecutor};
use crate::exec::kernel::{KernelContext, KernelError, KernelInfo, OpKernel, Sequential};
use crate::exec::registry::{KernelCreateFn, KernelDef, KernelRegistry};
use crate::model::{Model, Value, Weight};
use crate::plan::cpu_adjust::CpuTarget;
use crate::plan::memory_plan::PlanCache;
use crate::plan::prepare::prepare;
use crate::tensor::{DataType, JobMemory, Tensor, TensorShape};

const OPSET: i64 = 17;
const THREAD_MEMORY: usize = 1 << 20;

/// `x * w` of `f32` element by element, `w` a weight the kernel keeps as its own copy when the model is prepared.
#[derive(Default)]
struct PackedMul {
    packed: Vec<f32>,
}

impl OpKernel for PackedMul {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        if ctx.input(1).is_some() {
            return Err(KernelError::Invalid("the weight was not packed".into()));
        }
        let x = ctx.required_input(0)?;
        let s = *x.shape();
        let x = x.as_slice::<f32>()?;
        let y = ctx.required_output(0, s)?.as_mut_slice::<f32>()?;
        for ((o, v), w) in y.iter_mut().zip(x).zip(self.packed.iter().cycle()) {
            *o = v * w;
        }
        Ok(())
    }

    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != 1 {
            return Ok(false);
        }
        self.packed = weight.to_vec::<f32>()?;
        Ok(true)
    }
}

fn create_packed_mul(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(PackedMul::default()))
}

/// A Mul that refuses the weight it is offered.
struct RefusingMul;

impl OpKernel for RefusingMul {
    fn compute(&self, _ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        Ok(())
    }

    fn pre_pack(&mut self, _input: usize, _weight: &Tensor<'_>) -> Result<bool, KernelError> {
        Err(KernelError::Invalid("no such layout".into()))
    }
}

fn create_refusing_mul(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(RefusingMul))
}

/// A kernel that refuses the weight it is offered fails the preparation, naming the node and the input; a prepared
/// model shows its graph, its kernels and the graph it keeps.
#[test]
fn a_kernel_that_refuses_its_weight_fails_the_preparation() {
    let model = || {
        let mut b = Body::new("main", OPSET);
        b.val("x", DataType::F32, fixed(&[2]))
            .val("w", DataType::F32, fixed(&[2]))
            .val("y", DataType::F32, fixed(&[2]))
            .inputs(&["x"])
            .weight("w", 0)
            .outputs(&["y"])
            .node("mul_w", "Mul", &["x", "w"], &["y"], Vec::new());
        b.model()
    };
    let weights = [weight_f32("w", &[2], &[2.0, 3.0])];
    let cpu = CpuTarget::new("neon", "dot", false);
    let refusing = registry_with(&[("Mul", create_refusing_mul)]);
    let e = prepare(model(), &weights, &refusing, cpu, usize::MAX).expect_err("refused");
    assert_eq!(
        e.to_string(),
        "node 'mul_w': the weight of input 1 cannot be packed: no such layout"
    );
    let packing = registry_with(&[("Mul", create_packed_mul)]);
    let prepared = prepare(model(), &weights, &packing, cpu, usize::MAX).expect("prepared");
    assert_eq!(prepared.model().graph.name, "main");
    let shown = format!("{prepared:?} {:?}", prepared.prepared_graph().view());
    assert!(shown.contains("PreparedModel") && shown.contains("PreparedGraphRef"), "{shown}");
}

/// An If that asks for a subgraph the node does not have, then feeds its then branch one input it does not take, and
/// fails with both refusals.
struct ProbeIf;

impl OpKernel for ProbeIf {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let cond = ctx.required_input(0)?;
        let absent = ctx.run_subgraph("absent_branch", &[]).expect_err("no such subgraph");
        let extra = ctx.run_subgraph("then_branch", &[cond]).expect_err("one feed too many");
        Err(KernelError::Invalid(format!("{absent} / {extra}")))
    }
}

fn create_probe_if(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(ProbeIf))
}

/// The test kernels with `extra` on top, every one for every version up to the opset of these tests.
fn registry_with(extra: &[(&'static str, KernelCreateFn)]) -> KernelRegistry {
    let mut r = KernelRegistry::new();
    for &(op, create) in
        [("Add", create_add as KernelCreateFn), ("Identity", create_identity)].iter().chain(extra)
    {
        r.register(KernelDef::builder(op).since_versions(1, OPSET).build(), create)
            .expect("registered");
    }
    r
}

/// Prepares `model` with `registry` and runs it once; the memory of the thread is back to idle afterwards.
fn run_on(
    model: Model,
    weights: &[Weight<'_>],
    registry: &KernelRegistry,
    inputs: &[Tensor<'_>],
) -> Result<Vec<super::Out>, RunError> {
    let cpu = CpuTarget::new("neon", "dot", false);
    let prepared = prepare(model, weights, registry, cpu, usize::MAX).expect("prepared");
    let executor = SequentialExecutor::new(&prepared);
    assert_eq!(executor.plan().order().len(), prepared.graph().nodes.len());
    let mut arena = Arena::new(THREAD_MEMORY);
    let mut plans = PlanCache::new();
    let mut budget = Budget::new(&NoDeadline, &NotCancelled);
    let result = executor.execute(Job {
        inputs,
        arena: &mut arena,
        plans: &mut plans,
        budget: &mut budget,
        parallel: &Sequential,
        l2_cache_size: 0,
    });
    let outputs = result.map(|outputs| {
        let read: Vec<super::Out> = outputs.iter().map(read).collect();
        for t in outputs {
            t.release(arena.memory());
        }
        read
    });
    assert_eq!(arena.memory().used(), 0, "the memory of the thread is back to idle");
    outputs
}

/// A branch of no input whose output is `Identity` of `x`, which it reads from the graphs around it.
fn pass_x(name: &str, out: &str) -> crate::model::Graph {
    let mut b = Body::new(name, OPSET);
    b.val("x", DataType::F32, fixed(&[2]))
        .val(out, DataType::F32, fixed(&[2]))
        .node("pass", "Identity", &["x"], &[out], Vec::new())
        .outputs(&[out]);
    b.graph()
}

/// The inner If reads `x` of the main graph through a middle graph that has no value of that name.
#[test]
fn a_subgraph_reads_a_value_two_graphs_up_that_the_graph_between_does_not_name() {
    let middle = {
        let mut b = Body::new("middle", OPSET);
        b.val("c", DataType::Bool, fixed(&[1])).val("mid_out", DataType::F32, fixed(&[2])).node(
            "inner",
            "If",
            &["c"],
            &["mid_out"],
            vec![
                graph_attr("then_branch", pass_x("inner_then", "inner_then_out")),
                graph_attr("else_branch", pass_x("inner_else", "inner_else_out")),
            ],
        );
        b.outputs(&["mid_out"]);
        b.graph()
    };
    let mut b = Body::new("main", OPSET);
    b.val("x", DataType::F32, fixed(&[2]))
        .val("c", DataType::Bool, fixed(&[1]))
        .val("out", DataType::F32, fixed(&[2]))
        .inputs(&["x", "c"])
        .outputs(&["out"])
        .node(
            "outer",
            "If",
            &["c"],
            &["out"],
            vec![
                graph_attr("then_branch", middle),
                graph_attr("else_branch", pass_x("outer_else", "outer_else_out")),
            ],
        );
    let inputs = [input_f32(&[2], &[3.0, 4.0]), input_bool(&[1], &[true])];
    let outputs = run_with(b.model(), &[], &inputs, &super::Run::default()).expect("it runs");
    assert_eq!(outputs, vec![super::out_f32(&[2], &[3.0, 4.0])]);
}

/// `y = x * w` with `w` a weight of the main graph, and the same inside the then branch of an If with a weight of
/// its own: the kernel keeps its copy, the executor feeds neither weight, and both give the product.
#[test]
fn a_weight_every_reader_packed_is_not_fed_in_the_graph_nor_in_a_subgraph() {
    let registry =
        registry_with(&[("Mul", create_packed_mul), ("If", super::super::if_op::create)]);
    let weights = [weight_f32("w", &[2], &[2.0, 3.0]), weight_f32("v", &[2], &[5.0, 7.0])];
    let then_branch = {
        let mut b = Body::new("then", OPSET);
        b.val("x", DataType::F32, fixed(&[2]))
            .val("v", DataType::F32, fixed(&[2]))
            .val("then_out", DataType::F32, fixed(&[2]))
            .weight("v", 1)
            .node("mul_v", "Mul", &["x", "v"], &["then_out"], Vec::new())
            .outputs(&["then_out"]);
        b.graph()
    };
    let mut b = Body::new("main", OPSET);
    b.val("x", DataType::F32, fixed(&[2]))
        .val("c", DataType::Bool, fixed(&[1]))
        .val("w", DataType::F32, fixed(&[2]))
        .val("y", DataType::F32, fixed(&[2]))
        .val("z", DataType::F32, fixed(&[2]))
        .inputs(&["x", "c"])
        .weight("w", 0)
        .outputs(&["y", "z"])
        .node("mul_w", "Mul", &["x", "w"], &["y"], Vec::new())
        .node(
            "if",
            "If",
            &["c"],
            &["z"],
            vec![
                graph_attr("then_branch", then_branch),
                graph_attr("else_branch", pass_x("else", "else_out")),
            ],
        );
    let inputs = [input_f32(&[2], &[1.0, 2.0]), input_bool(&[1], &[true])];
    let outputs = run_on(b.model(), &weights, &registry, &inputs).expect("it runs");
    assert_eq!(
        outputs,
        vec![super::out_f32(&[2], &[2.0, 6.0]), super::out_f32(&[2], &[5.0, 14.0])]
    );
}

/// A kernel that asks for a subgraph the node does not have gets `MissingAttribute`, and one that feeds a subgraph
/// more inputs than it takes gets `Invalid`; neither runs the subgraph.
#[test]
fn a_kernel_cannot_run_a_subgraph_the_node_does_not_have_nor_feed_one_wrongly() {
    let registry = registry_with(&[("If", create_probe_if)]);
    let mut b = Body::new("main", OPSET);
    b.val("x", DataType::F32, fixed(&[2]))
        .val("c", DataType::Bool, fixed(&[1]))
        .val("out", DataType::F32, fixed(&[2]))
        .inputs(&["x", "c"])
        .outputs(&["out"])
        .node(
            "probe",
            "If",
            &["c"],
            &["out"],
            vec![
                graph_attr("then_branch", pass_x("then", "then_out")),
                graph_attr("else_branch", pass_x("else", "else_out")),
            ],
        );
    let inputs = [input_f32(&[2], &[1.0, 2.0]), input_bool(&[1], &[true])];
    let error = run_on(b.model(), &[], &registry, &inputs).expect_err("refused");
    let text = error.to_string();
    assert!(text.contains("absent_branch"), "{text}");
    assert!(text.contains("the subgraph of 'then_branch' has 0 inputs and was given 1"), "{text}");
}

/// An input of another element type than the graph declares is refused before any node runs; one the graph declares
/// without a type is taken as it comes.
#[test]
fn the_inputs_of_a_job_are_checked_against_the_types_the_graph_declares() {
    let registry = registry_with(&[]);
    let model = |typed: bool| {
        let mut b = Body::new("main", OPSET);
        b.val("x", DataType::F32, fixed(&[2]))
            .val("y", DataType::F32, fixed(&[2]))
            .inputs(&["x"])
            .outputs(&["y"])
            .node("pass", "Identity", &["x"], &["y"], Vec::new());
        let mut m = b.model();
        if !typed {
            m.graph.values[0] = Value { name: "x".into(), ty: None };
        }
        m
    };
    let mut memory = JobMemory::new(usize::MAX);
    let ints = Tensor::from_vec(TensorShape::new(&[2]).expect("shape"), vec![1i64, 2], &mut memory)
        .expect("tensor");
    assert_eq!(
        run_on(model(true), &[], &registry, std::slice::from_ref(&ints)),
        Err(RunError::InputType { input: 0, expected: DataType::F32, actual: DataType::I64 })
    );
    let floats = input_f32(&[2], &[1.5, 2.5]);
    assert_eq!(
        run_on(model(false), &[], &registry, &[floats]),
        Ok(vec![super::out_f32(&[2], &[1.5, 2.5])])
    );
}

/// An `f64` output of the graph that is not finite fails the job, as an `f32` one does.
#[test]
fn a_double_output_that_is_not_finite_fails_the_job() {
    let registry = registry_with(&[]);
    let mut b = Body::new("main", OPSET);
    b.val("x", DataType::F64, fixed(&[3]))
        .val("y", DataType::F64, fixed(&[3]))
        .inputs(&["x"])
        .outputs(&["y"])
        .node("pass", "Identity", &["x"], &["y"], Vec::new());
    let mut memory = JobMemory::new(usize::MAX);
    let x = Tensor::from_vec(
        TensorShape::new(&[3]).expect("shape"),
        vec![1.0f64, f64::INFINITY, 0.0],
        &mut memory,
    )
    .expect("tensor");
    assert_eq!(
        run_on(b.model(), &[], &registry, &[x]),
        Err(RunError::NonFinite { output: "y".into(), index: 1 })
    );
}

/// An If whose condition holds two elements fails its node.
#[test]
fn an_if_whose_condition_is_not_one_element_fails() {
    let mut b = Body::new("main", OPSET);
    b.val("x", DataType::F32, fixed(&[2]))
        .val("c", DataType::Bool, None)
        .val("out", DataType::F32, fixed(&[2]))
        .inputs(&["x", "c"])
        .outputs(&["out"])
        .node(
            "if",
            "If",
            &["c"],
            &["out"],
            vec![
                graph_attr("then_branch", pass_x("then", "then_out")),
                graph_attr("else_branch", pass_x("else", "else_out")),
            ],
        );
    let inputs = [input_f32(&[2], &[1.0, 2.0]), input_bool(&[2], &[true, false])];
    let failure = run_with(b.model(), &[], &inputs, &super::Run::default()).expect_err("refused");
    assert!(matches!(failure, RunFailure::Run(RunError::Kernel { .. })), "{failure:?}");
}
