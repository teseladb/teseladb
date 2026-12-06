//! The preparation gives each kernel the constants its node reads when it builds it (026 FR-121), as the original's
//! session state hands its kernels the constant initializers of their graph: a kernel then reads a constant input at
//! creation ([`KernelInfo::try_get_constant_input`]) to choose its routine or to check it, in the main graph and in a
//! subgraph that reads a constant of the graph around it by name, and a constant the kernel refuses fails the
//! preparation as the original's session creation fails.
//!
//! The kernel of these tests stands for a division by a constant divisor: it reports whether it saw its divisor as a
//! constant when it was built, and refuses a divisor of 0 then.

use super::cpu_adjust::CpuTarget;
use super::memory_bound::memory_bound;
use super::prepare::{PrepareError, PreparedModel, prepare};
use crate::exec::kernel::{KernelContext, KernelError, KernelInfo, OpKernel};
use crate::exec::registry::{KernelDef, KernelRegistry};
use crate::model::{
    AttrValue, Attribute, Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight,
};
use crate::tensor::{DataType, SymbolicShape, TensorShape};

/// The standard opset of the test model.
const OPSET: i64 = 17;
/// The first version of Div the probe is registered for.
const SINCE: i64 = 14;

/// The routine the probe reports when its divisor is a constant it checked at creation, and the one of a divisor it
/// reads at each run.
const CONSTANT_ROUTE: &str = "constant-divisor";
const RUN_TIME_ROUTE: &str = "run-time-divisor";
/// The reason the probe refuses a constant divisor of 0.
const ZERO_DIVISOR: &str = "Integer division by zero";

/// Values of the main graph.
const X: u32 = 0;
const DIVISOR: u32 = 1;
const Y: u32 = 2;
const Z: u32 = 3;
const COND: u32 = 4;
/// Values of the subgraph.
const SUB_DIVISOR: u32 = 0;
const SUB_Y: u32 = 1;

/// Nodes of the main graph.
const PROBE_NODE: usize = 0;
const HOST_NODE: usize = 1;

/// A division whose divisor is input 1: it reads it at creation when it is a constant, as Div does.
struct Probe {
    constant_divisor: bool,
}

impl Probe {
    fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
        let divisor = info.try_get_constant_input(1);
        if let Some(d) = divisor
            && d.as_slice::<i32>()?.contains(&0)
        {
            return Err(KernelError::Invalid(ZERO_DIVISOR.into()));
        }
        Ok(Box::new(Probe { constant_divisor: divisor.is_some() }))
    }
}

impl OpKernel for Probe {
    fn compute(&self, _: &mut KernelContext<'_>) -> Result<(), KernelError> {
        Ok(())
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(if self.constant_divisor { CONSTANT_ROUTE } else { RUN_TIME_ROUTE }), None)
    }
}

/// The probe stands for the kernel of Div; If holds the subgraphs.
fn registry() -> KernelRegistry {
    let mut r = KernelRegistry::new();
    let probe = KernelDef::builder("Div")
        .since_version(SINCE)
        .type_constraint("T", &[DataType::I32])
        .build();
    r.register(probe, Probe::create).expect("registered");
    crate::exec::controlflow::register(&mut r).expect("If registered");
    r
}

fn typed(name: &str, dtype: DataType) -> Value {
    let shape = SymbolicShape::from_fixed(&TensorShape::new(&[]).expect("a scalar"));
    Value { name: name.into(), ty: Some(ValueType { dtype, shape: Some(shape) }) }
}

fn node(name: &str, op: &str, inputs: &[Option<u32>], outputs: &[u32]) -> Node {
    Node {
        name: name.into(),
        domain: String::new(),
        op_type: op.into(),
        overload: String::new(),
        version: OPSET,
        inputs: inputs.to_vec(),
        outputs: outputs.iter().map(|&o| Some(o)).collect(),
        attributes: Vec::new(),
    }
}

/// `y = x / divisor` in the main graph, and an If whose branches compute `divisor / divisor` reading the constant of
/// the main graph by its name; `divisor` is an `i32` weight of value `divisor`.
fn model(divisor: i32) -> (Model, Vec<Weight<'static>>) {
    let body = Graph {
        name: "body".into(),
        values: vec![typed("divisor", DataType::I32), typed("sub_y", DataType::I32)],
        inputs: Vec::new(),
        outputs: vec![SUB_Y],
        initializers: Vec::new(),
        nodes: vec![node("sub_probe", "Div", &[Some(SUB_DIVISOR), Some(SUB_DIVISOR)], &[SUB_Y])],
    };
    let mut host = node("host", "If", &[Some(COND)], &[Z]);
    host.attributes = ["then_branch", "else_branch"]
        .into_iter()
        .map(|name| Attribute { name: name.into(), value: AttrValue::Graph(body.clone()) })
        .collect();
    let graph = Graph {
        name: "main".into(),
        values: vec![
            typed("x", DataType::I32),
            typed("divisor", DataType::I32),
            typed("y", DataType::I32),
            typed("z", DataType::I32),
            typed("cond", DataType::Bool),
        ],
        inputs: vec![X, COND],
        outputs: vec![Y, Z],
        initializers: vec![Initializer { value: DIVISOR, tensor: 0 }],
        nodes: vec![node("probe", "Div", &[Some(X), Some(DIVISOR)], &[Y]), host],
    };
    let model = Model {
        opsets: vec![Opset { domain: String::new(), version: OPSET }],
        graph,
        functions: Vec::new(),
    };
    let weights = vec![Weight {
        name: "divisor".into(),
        dtype: DataType::I32,
        dims: Vec::new(),
        data: divisor.to_le_bytes().to_vec().into(),
    }];
    (model, weights)
}

fn route(kernel: Option<&dyn OpKernel>) -> Option<&'static str> {
    kernel.expect("a kernel").math_kernels().0
}

fn prepared<'w>(model: Model, weights: &'w [Weight<'w>]) -> PreparedModel<'w> {
    prepare(model, weights, &registry(), CpuTarget::portable(), usize::MAX).expect("prepared")
}

#[test]
fn a_kernel_reads_its_constant_input_when_the_model_is_prepared() {
    let (model, weights) = model(4);
    let p = prepared(model, &weights);
    assert_eq!(route(p.kernel(PROBE_NODE)), Some(CONSTANT_ROUTE), "the main graph's node");
}

#[test]
fn a_kernel_of_a_subgraph_reads_a_constant_of_the_graph_around_it() {
    let (model, weights) = model(4);
    let p = prepared(model, &weights);
    let body = p.prepared_graph().subgraphs(HOST_NODE).next().expect("the subgraph");
    assert_eq!(route(body.kernel(0)), Some(CONSTANT_ROUTE), "the subgraph's node");
}

#[test]
fn a_constant_the_kernel_refuses_fails_the_preparation() {
    let (model, weights) = model(0);
    let e = prepare(model, &weights, &registry(), CpuTarget::portable(), usize::MAX)
        .expect_err("a divisor of 0");
    match &e {
        PrepareError::Create { node, error } => {
            assert_eq!(node, "probe");
            assert_eq!(error, &KernelError::Invalid(ZERO_DIVISOR.into()));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_import_bound_builds_the_kernels_with_their_constants_too() {
    let (model, weights) = model(0);
    let e = memory_bound(&model, &weights, &registry()).expect_err("a divisor of 0");
    assert!(matches!(e, PrepareError::Create { .. }), "{e:?}");
}

#[test]
fn a_model_whose_kernels_read_constants_is_shared_by_threads() {
    fn shared<T: Send + Sync>(_: &T) {}
    let (model, weights) = model(4);
    let p = prepared(model, &weights);
    shared(&p);
}
