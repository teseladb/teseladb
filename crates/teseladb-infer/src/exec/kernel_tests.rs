// Origin: b76531564e7a028a3479958b4f1076806d0741ce2c5fc37843ef944acbdf8c96
//! Tests of the kernel trait, its context and the registry of kernels (026 T234, FR-117): the original's tests of its
//! kernel registry, translated, and the resolution of a node's kernel by domain, name, version and types, the kernel of
//! the highest version the model's opset admits, two registrations of the same kernel refused and a node without a
//! kernel returned with its operator.

use std::cell::Cell;

use teseladb_names::{ONNX_DOMAIN_CONTRIB, ONNX_DOMAIN_STANDARD};

use super::kernel::{
    KernelContext, KernelError, KernelInfo, KernelOutput, OpKernel, Parallel, Sequential,
};
use super::registry::{
    KernelDef, KernelDefBuilder, KernelLookupError, KernelRegistry, KernelRegistryError, OPEN_END,
};
use crate::model::{AttrValue, Attribute, Graph, Node, Value, ValueType};
use crate::schema::{AttrType, SchemaError};
use crate::tensor::{DataType, JobMemory, SymbolicShape, Tensor, TensorError, TensorShape};

const ELU: &str = "Elu";
const RELU: &str = "Relu";
const GELU: &str = "Gelu";
const ADD: &str = "Add";
const SUM: &str = "Sum";
const CAST: &str = "Cast";
const T: &str = "T";
const T1: &str = "T1";
const T2: &str = "T2";
const ALPHA: &str = "alpha";

/// A kernel that computes nothing, as the original's test kernel.
struct FakeKernel;

impl OpKernel for FakeKernel {
    fn compute(&self, _ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        Ok(())
    }
}

fn create_fake(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(FakeKernel))
}

fn register_all(defs: Vec<KernelDef>) -> Result<KernelRegistry, KernelRegistryError> {
    let mut registry = KernelRegistry::new();
    for def in defs {
        registry.register(def, create_fake)?;
    }
    Ok(registry)
}

fn elu(domain: &'static str) -> KernelDefBuilder {
    KernelDef::builder(ELU).may_inplace(0, 0).type_constraint(T, &[DataType::F32]).domain(domain)
}

// The original's tests of its kernel registry.

#[test]
fn simple() {
    assert!(register_all(vec![elu("").since_version(6).build()]).is_ok());
}

#[test]
fn dup_simple() {
    let defs = vec![elu("").since_version(6).build(), elu("").since_version(6).build()];
    assert!(matches!(register_all(defs), Err(KernelRegistryError::Conflict { since: 6, .. })));
}

#[test]
fn dup_simple2_the_standard_domain_empty_and_by_name_is_one() {
    let defs =
        vec![elu("").since_version(6).build(), elu(ONNX_DOMAIN_STANDARD).since_version(6).build()];
    assert!(register_all(defs).is_err());
}

#[test]
fn one_op_name_in_two_domains() {
    let defs =
        vec![elu("").since_version(6).build(), elu(ONNX_DOMAIN_CONTRIB).since_version(6).build()];
    assert_eq!(register_all(defs).map(|r| r.len()), Ok(2));
}

#[test]
fn two_versions() {
    let defs = vec![elu("").since_version(6).build(), elu("").since_versions(1, 5).build()];
    assert!(register_all(defs).is_ok());
}

#[test]
fn two_versions2() {
    let defs = vec![elu("").since_version(6).build(), elu("").since_versions(1, 6).build()];
    assert!(register_all(defs).is_err());
}

#[test]
fn two_versions3_an_open_range_holds_its_first_version_only() {
    let defs = vec![elu("").since_version(6).build(), elu("").since_version(1).build()];
    assert!(register_all(defs).is_ok());
}

#[test]
fn two_versions4() {
    let defs = vec![elu("").since_versions(5, 6).build(), elu("").since_versions(6, 7).build()];
    assert!(register_all(defs).is_err());
}

// Conflicts beyond the original's tests.

#[test]
fn overlapping_versions_with_disjoint_types_do_not_conflict() {
    let defs = vec![
        KernelDef::builder(ADD).since_version(14).type_constraint(T, &[DataType::F32]).build(),
        KernelDef::builder(ADD).since_version(14).type_constraint(T, &[DataType::I64]).build(),
    ];
    assert_eq!(register_all(defs).map(|r| r.len()), Ok(2));
}

#[test]
fn a_refused_registration_leaves_the_registry_as_it_was() {
    let mut registry = KernelRegistry::new();
    registry.register(elu("").since_version(6).build(), create_fake).expect("first");
    let refused = registry.register(elu("").since_version(6).build(), create_fake);
    assert_eq!(
        refused,
        Err(KernelRegistryError::Conflict { domain: String::new(), op_type: ELU.into(), since: 6 })
    );
    assert_eq!(registry.len(), 1);
}

#[test]
fn a_different_reuse_of_inputs_tells_two_kernels_apart() {
    let plain = KernelDef::builder(ELU).since_version(6).type_constraint(T, &[DataType::F32]);
    let defs = vec![plain.clone().build(), plain.may_inplace(0, 0).build()];
    assert_eq!(register_all(defs).map(|r| r.len()), Ok(2));
}

// Resolution of a node's kernel.

/// A graph of one node: its values typed with `types`, the node reading the first `inputs` of them and writing the
/// rest.
fn one_node(
    op_type: &str,
    domain: &str,
    version: i64,
    types: &[Option<DataType>],
    inputs: usize,
) -> Graph {
    let values = types
        .iter()
        .enumerate()
        .map(|(i, t)| Value {
            name: format!("v{i}"),
            ty: t.map(|dtype| ValueType { dtype, shape: None }),
        })
        .collect();
    let ids: Vec<Option<u32>> = (0..types.len()).map(|i| Some(i as u32)).collect();
    let node = Node {
        name: String::new(),
        domain: domain.to_string(),
        op_type: op_type.to_string(),
        overload: String::new(),
        version,
        inputs: ids[..inputs].to_vec(),
        outputs: ids[inputs..].to_vec(),
        attributes: Vec::new(),
    };
    Graph {
        name: String::new(),
        values,
        inputs: (0..inputs as u32).collect(),
        outputs: (inputs as u32..types.len() as u32).collect(),
        initializers: Vec::new(),
        nodes: vec![node],
    }
}

fn unary(op_type: &str, domain: &str, version: i64, dtype: DataType) -> Graph {
    one_node(op_type, domain, version, &[Some(dtype), Some(dtype)], 1)
}

fn found(registry: &KernelRegistry, graph: &Graph) -> Result<(&'static str, i64, i64), String> {
    registry
        .find(graph, &graph.nodes[0])
        .map(|k| {
            let (start, end) = k.def().since_version();
            (k.def().domain(), start, end)
        })
        .map_err(|e| e.to_string())
}

#[test]
fn a_node_finds_the_kernel_of_its_domain() {
    let registry = register_all(vec![
        KernelDef::builder(GELU).since_version(20).type_constraint(T, &[DataType::F32]).build(),
        KernelDef::builder(GELU)
            .domain(ONNX_DOMAIN_CONTRIB)
            .since_version(1)
            .type_constraint(T, &[DataType::F32])
            .build(),
    ])
    .expect("registered");
    assert_eq!(found(&registry, &unary(GELU, "", 20, DataType::F32)), Ok(("", 20, OPEN_END)));
    assert_eq!(
        found(&registry, &unary(GELU, ONNX_DOMAIN_CONTRIB, 1, DataType::F32)),
        Ok((ONNX_DOMAIN_CONTRIB, 1, OPEN_END))
    );
    assert_eq!(
        found(&registry, &unary(GELU, ONNX_DOMAIN_STANDARD, 20, DataType::F32)),
        Ok(("", 20, OPEN_END))
    );
}

#[test]
fn a_node_finds_the_kernel_of_its_name() {
    let registry = register_all(vec![
        KernelDef::builder(RELU).since_version(14).type_constraint(T, &[DataType::F32]).build(),
    ])
    .expect("registered");
    assert!(found(&registry, &unary(RELU, "", 14, DataType::F32)).is_ok());
    assert!(found(&registry, &unary(ELU, "", 14, DataType::F32)).is_err());
}

#[test]
fn a_node_finds_the_kernel_of_the_highest_version_its_opset_admits() {
    let registry = register_all(vec![
        elu("").since_versions(6, 21).build(),
        elu("").since_version(22).build(),
    ])
    .expect("registered");
    assert_eq!(found(&registry, &unary(ELU, "", 7, DataType::F32)), Ok(("", 6, 21)));
    assert_eq!(found(&registry, &unary(ELU, "", 21, DataType::F32)), Ok(("", 6, 21)));
    assert_eq!(found(&registry, &unary(ELU, "", 22, DataType::F32)), Ok(("", 22, OPEN_END)));
    assert_eq!(found(&registry, &unary(ELU, "", 26, DataType::F32)), Ok(("", 22, OPEN_END)));
}

#[test]
fn an_open_kernel_does_not_run_a_later_version_of_its_schema() {
    let registry = register_all(vec![elu("").since_version(6).build()]).expect("registered");
    assert_eq!(found(&registry, &unary(ELU, "", 21, DataType::F32)), Ok(("", 6, OPEN_END)));
    let graph = unary(ELU, "", 22, DataType::F32);
    match registry.find(&graph, &graph.nodes[0]) {
        Err(KernelLookupError::NotFound { op_type, version, reasons, .. }) => {
            assert_eq!((op_type.as_str(), version), (ELU, 22));
            assert_eq!(reasons.len(), 1);
            assert!(reasons[0].contains("version"), "{reasons:?}");
        }
        other => panic!("expected no kernel, got {other:?}"),
    }
}

#[test]
fn a_node_finds_the_kernel_of_its_types() {
    let registry = register_all(vec![
        KernelDef::builder(ADD).since_version(14).type_constraint(T, &[DataType::F32]).build(),
        KernelDef::builder(ADD)
            .since_version(14)
            .type_constraint(T, &[DataType::I32, DataType::I64])
            .build(),
    ])
    .expect("registered");
    let add = |dtype| one_node(ADD, "", 14, &[Some(dtype); 3], 2);
    let types_of = |dtype| {
        let graph = add(dtype);
        registry
            .find(&graph, &graph.nodes[0])
            .map(|k| k.def().type_constraint(T).map(<[_]>::to_vec))
    };
    assert_eq!(types_of(DataType::F32), Ok(Some(vec![DataType::F32])));
    assert_eq!(types_of(DataType::I64), Ok(Some(vec![DataType::I32, DataType::I64])));
    match types_of(DataType::F64) {
        Err(KernelLookupError::NotFound { reasons, .. }) => {
            assert_eq!(reasons.len(), 2);
            assert!(reasons.iter().all(|r| r.contains("double")), "{reasons:?}");
        }
        other => panic!("expected no kernel for double, got {other:?}"),
    }
}

#[test]
fn the_types_of_a_variadic_input_are_those_of_its_first_value() {
    let registry = register_all(vec![
        KernelDef::builder(SUM).since_version(13).type_constraint(T, &[DataType::F64]).build(),
    ])
    .expect("registered");
    let sum = one_node(SUM, "", 13, &[Some(DataType::F64); 4], 3);
    assert!(found(&registry, &sum).is_ok());
}

#[test]
fn an_output_type_constraint_is_matched_on_the_output() {
    let registry = register_all(vec![
        KernelDef::builder(CAST)
            .since_versions(13, 18)
            .type_constraint(T1, &[DataType::F32])
            .type_constraint(T2, &[DataType::I64])
            .build(),
    ])
    .expect("registered");
    let cast = |to| one_node(CAST, "", 13, &[Some(DataType::F32), Some(to)], 1);
    assert!(found(&registry, &cast(DataType::I64)).is_ok());
    assert!(found(&registry, &cast(DataType::F64)).is_err());
}

#[test]
fn a_missing_optional_value_does_not_decide_a_constraint() {
    let registry = register_all(vec![
        KernelDef::builder(RELU).since_version(14).type_constraint(T, &[DataType::F32]).build(),
    ])
    .expect("registered");
    let mut graph = unary(RELU, "", 14, DataType::F32);
    graph.nodes[0].outputs[0] = None;
    assert!(found(&registry, &graph).is_ok());
}

#[test]
fn a_node_without_a_kernel_comes_back_with_its_operator() {
    let registry = KernelRegistry::new();
    let mut graph = unary(ELU, ONNX_DOMAIN_STANDARD, 13, DataType::F32);
    graph.nodes[0].name = "elu_1".into();
    let error = registry.find(&graph, &graph.nodes[0]).expect_err("no kernel");
    assert_eq!(
        error,
        KernelLookupError::NotFound {
            node: "elu_1".into(),
            domain: String::new(),
            op_type: ELU.into(),
            version: 13,
            reasons: Vec::new(),
        }
    );
    let text = error.to_string();
    assert!(text.contains("elu_1") && text.contains(ELU) && text.contains("13"), "{text}");
    assert!(text.contains(ONNX_DOMAIN_STANDARD), "{text}");
}

#[test]
fn a_node_of_an_operator_out_of_scope_comes_back_with_the_schema_error() {
    let registry = KernelRegistry::new();
    let graph = unary("NoSuchOperator", "", 13, DataType::F32);
    assert!(matches!(
        registry.find(&graph, &graph.nodes[0]),
        Err(KernelLookupError::Schema(SchemaError::NotFound { version: 13, .. }))
    ));
}

#[test]
fn a_kernel_is_found_by_types_without_a_node() {
    let registry = register_all(vec![
        KernelDef::builder(ADD).since_version(14).type_constraint(T, &[DataType::F32]).build(),
    ])
    .expect("registered");
    assert!(registry.find_by_types(ADD, "", 14, &[(T, DataType::F32)]).is_ok());
    assert!(registry.find_by_types(ADD, ONNX_DOMAIN_STANDARD, 14, &[(T, DataType::F32)]).is_ok());
    assert!(registry.find_by_types(ADD, "", 14, &[(T, DataType::I8)]).is_err());
    assert!(registry.find_by_types(ADD, "", 13, &[(T, DataType::F32)]).is_err());
    assert!(registry.find_by_types(ADD, "", 14, &[("U", DataType::F32)]).is_err());
}

// The kernel and its context.

/// Adds its two f32 inputs element by element, over the job's threads.
struct AddKernel;

impl OpKernel for AddKernel {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let shape = *ctx.required_input(0)?.shape();
        let a = ctx.required_input(0)?.to_vec::<f32>()?;
        let b = ctx.required_input(1)?.to_vec::<f32>()?;
        let parallel = ctx.parallel();
        let step = a.len().div_ceil(parallel.degree_of_parallelism()).max(1);
        let sums = ctx.required_output(0, shape)?.as_mut_slice::<f32>()?;
        let mut tasks: Vec<_> = sums
            .chunks_mut(step)
            .zip(a.chunks(step).zip(b.chunks(step)))
            .map(|(out, (x, y))| {
                move || {
                    for ((o, x), y) in out.iter_mut().zip(x).zip(y) {
                        *o = x + y;
                    }
                }
            })
            .collect();
        let mut tasks: Vec<&mut (dyn FnMut() + Send)> =
            tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
        parallel.run(&mut tasks);
        Ok(())
    }
}

fn create_add(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(AddKernel))
}

/// A split over `threads` threads that runs the tasks one after another, last first, and counts them.
struct Threads {
    threads: usize,
    tasks: Cell<usize>,
}

impl Parallel for Threads {
    fn degree_of_parallelism(&self) -> usize {
        self.threads
    }

    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        self.tasks.set(self.tasks.get() + tasks.len());
        for task in tasks.iter_mut().rev() {
            task();
        }
    }
}

fn vector(values: &[f32], memory: &mut JobMemory) -> Tensor<'static> {
    Tensor::from_vec(TensorShape::new(&[values.len()]).expect("shape"), values.to_vec(), memory)
        .expect("tensor")
}

#[test]
fn a_kernel_reads_its_inputs_and_reserves_its_output_from_the_memory_of_its_job() {
    let mut registry = KernelRegistry::new();
    registry
        .register(
            KernelDef::builder(ADD).since_version(14).type_constraint(T, &[DataType::F32]).build(),
            create_add,
        )
        .expect("registered");
    let graph = one_node(ADD, "", 14, &[Some(DataType::F32); 3], 2);
    let node = &graph.nodes[0];
    let kernel = registry.find(&graph, node).expect("kernel").create(node, &graph).expect("built");

    let mut inputs_memory = JobMemory::new(1 << 10);
    let a = vector(&[1.0, 2.0, 3.0, 4.0, 5.0], &mut inputs_memory);
    let b = vector(&[10.0, 20.0, 30.0, 40.0, 50.0], &mut inputs_memory);
    let inputs = [Some(&a), Some(&b)];
    let mut outputs = [KernelOutput::new(DataType::F32)];
    let mut memory = JobMemory::new(64);
    let split = Threads { threads: 2, tasks: Cell::new(0) };
    kernel
        .compute(&mut KernelContext::new(node, &inputs, &mut outputs, &mut memory, &split))
        .expect("computed");

    let out = outputs[0].take().expect("output");
    assert_eq!(out.to_vec::<f32>(), Ok(vec![11.0, 22.0, 33.0, 44.0, 55.0]));
    assert_eq!(memory.used(), 5 * 4);
    assert_eq!(split.tasks.get(), 2);
    out.release(&mut memory);
    assert_eq!(memory.used(), 0);
}

#[test]
fn an_output_that_does_not_fit_in_the_memory_of_the_job_reserves_nothing() {
    let graph = one_node(ADD, "", 14, &[Some(DataType::F32); 3], 2);
    let mut outputs = [KernelOutput::new(DataType::F32)];
    let mut memory = JobMemory::new(8);
    let mut ctx = KernelContext::new(&graph.nodes[0], &[], &mut outputs, &mut memory, &Sequential);
    let shape = TensorShape::new(&[3]).expect("shape");
    assert_eq!(
        ctx.output(0, shape).map(|o| o.is_some()),
        Err(KernelError::Tensor(TensorError::OutOfMemory { requested: 12, available: 8 }))
    );
    assert_eq!(ctx.memory().used(), 0);
}

#[test]
fn a_missing_input_is_none_and_a_required_one_fails() {
    let graph = one_node(ADD, "", 14, &[Some(DataType::F32); 3], 2);
    let mut memory = JobMemory::new(64);
    let a = vector(&[1.0], &mut memory);
    let inputs = [Some(&a), None];
    let mut outputs = [KernelOutput::new(DataType::F32)];
    let ctx = KernelContext::new(&graph.nodes[0], &inputs, &mut outputs, &mut memory, &Sequential);
    assert_eq!(ctx.input_count(), 2);
    assert!(ctx.input(0).is_some());
    assert!(ctx.input(1).is_none());
    assert!(ctx.input(2).is_none());
    assert_eq!(ctx.input_type(0), Some(DataType::F32));
    assert_eq!(ctx.required_input(1).err(), Some(KernelError::MissingInput { index: 1 }));
}

#[test]
fn an_output_the_node_does_not_produce_is_none_and_a_required_one_fails() {
    let graph = one_node(ADD, "", 14, &[Some(DataType::F32); 3], 2);
    let mut outputs = [KernelOutput::unused()];
    let mut memory = JobMemory::new(64);
    let mut ctx = KernelContext::new(&graph.nodes[0], &[], &mut outputs, &mut memory, &Sequential);
    let shape = TensorShape::new(&[2]).expect("shape");
    assert_eq!(ctx.output_type(0), None);
    assert_eq!(ctx.output(0, shape).map(|o| o.is_none()), Ok(true));
    assert_eq!(ctx.output(1, shape).map(|o| o.is_none()), Ok(true));
    assert_eq!(
        ctx.required_output(0, shape).map(|_| ()),
        Err(KernelError::MissingOutput { index: 0 })
    );
    assert_eq!(ctx.memory().used(), 0);
}

#[test]
fn an_output_asked_for_again_is_the_same_tensor_and_with_another_shape_fails() {
    let graph = one_node(ADD, "", 14, &[Some(DataType::I64); 3], 2);
    let mut outputs = [KernelOutput::new(DataType::I64)];
    let mut memory = JobMemory::new(64);
    let mut ctx = KernelContext::new(&graph.nodes[0], &[], &mut outputs, &mut memory, &Sequential);
    let two = TensorShape::new(&[2]).expect("shape");
    let out = ctx.required_output(0, two).expect("output");
    assert_eq!(out.dtype(), DataType::I64);
    out.as_mut_slice::<i64>().expect("slice")[1] = 7;
    let again = ctx.required_output(0, two).expect("output again");
    assert_eq!(again.to_vec::<i64>(), Ok(vec![0, 7]));
    let three = TensorShape::new(&[3]).expect("shape");
    assert_eq!(
        ctx.output(0, three).map(|o| o.is_some()),
        Err(KernelError::OutputShapeChanged { index: 0 })
    );
    assert_eq!(ctx.memory().used(), 16);
}

#[test]
fn a_job_of_one_thread_runs_every_task_in_turn() {
    assert_eq!(Sequential.degree_of_parallelism(), 1);
    let mut parts = [0u32; 3];
    let [first, second, third] = &mut parts;
    let mut tasks: [&mut (dyn FnMut() + Send); 3] =
        [&mut || *first += 1, &mut || *second += 2, &mut || *third += 3];
    Sequential.run(&mut tasks);
    Sequential.run(&mut []);
    assert_eq!(parts, [1, 2, 3]);
}

#[test]
fn a_kernel_reads_the_attributes_and_the_types_of_its_node() {
    let mut graph = one_node(ELU, "", 6, &[Some(DataType::F32), Some(DataType::F32)], 1);
    let def = elu("").since_version(6).build();
    let info = KernelInfo::new(&graph.nodes[0], &graph, &def);
    assert_eq!(info.attr_float_or(ALPHA, 1.0), Ok(1.0));
    assert_eq!(info.attr_float(ALPHA), Err(KernelError::MissingAttribute { name: ALPHA.into() }));
    assert_eq!((info.input_count(), info.output_count()), (1, 1));
    assert_eq!(
        (info.input_type(0), info.output_type(0)),
        (Some(DataType::F32), Some(DataType::F32))
    );
    assert_eq!(info.input_type(1), None);

    graph.nodes[0].attributes.push(Attribute { name: ALPHA.into(), value: AttrValue::Float(0.5) });
    graph.nodes[0]
        .attributes
        .push(Attribute { name: "axes".into(), value: AttrValue::Ints(vec![0, 2]) });
    let info = KernelInfo::new(&graph.nodes[0], &graph, &def);
    assert_eq!(info.attr_float(ALPHA), Ok(0.5));
    assert_eq!(info.attr_ints("axes"), Ok(&[0i64, 2][..]));
    assert_eq!(
        info.attr_int(ALPHA),
        Err(KernelError::AttributeType {
            name: ALPHA.into(),
            expected: AttrType::Int,
            actual: AttrType::Float,
        })
    );
    assert_eq!(info.attr_int_or("absent", 3), Ok(3));
    assert_eq!(info.def().op_name(), ELU);
}

#[test]
fn a_kernel_reads_the_constant_inputs_of_its_node() {
    let graph = one_node(ELU, "", 6, &[Some(DataType::F32), Some(DataType::F32)], 1);
    let def = elu("").since_version(6).build();
    let info = KernelInfo::new(&graph.nodes[0], &graph, &def);
    // Without the executor's constants no input is constant.
    assert!(info.try_get_constant_input(0).is_none());

    let mut memory = JobMemory::new(64);
    let input_value = graph.nodes[0].inputs[0].expect("input 0");
    let two = vector(&[2.0], &mut memory);
    let constants = [(input_value, &two)];
    let info = KernelInfo::new(&graph.nodes[0], &graph, &def).with_constant_inputs(&constants);
    assert_eq!(info.try_get_constant_input(0).map(|t| t.to_vec::<f32>()), Some(Ok(vec![2.0])));
    // An index past the node's inputs, as the original's bounds check.
    assert!(info.try_get_constant_input(1).is_none());

    // A constant of another value of the graph is not this input's.
    let three = vector(&[3.0], &mut memory);
    let other = [(input_value + 7, &three)];
    let info = KernelInfo::new(&graph.nodes[0], &graph, &def).with_constant_inputs(&other);
    assert!(info.try_get_constant_input(0).is_none());
}

#[test]
fn a_kernel_keeps_no_weight_unless_it_packs_it() {
    let mut kernel = FakeKernel;
    let mut memory = JobMemory::new(64);
    let weight = vector(&[1.0], &mut memory);
    assert_eq!(kernel.pre_pack(1, &weight), Ok(false));
    assert_eq!(kernel.math_kernels(), (None, None));
}

#[test]
fn a_kernel_reads_the_floats_and_string_attributes_and_the_declared_shapes_of_its_node() {
    let mut graph = one_node(ELU, "", 6, &[Some(DataType::F32), Some(DataType::F32)], 1);
    let def = elu("").since_version(6).build();
    let info = KernelInfo::new(&graph.nodes[0], &graph, &def);
    assert_eq!(info.input_shape(0), None);
    assert_eq!(info.input_shape(3), None);
    assert_eq!(
        info.attr_floats("scales"),
        Err(KernelError::MissingAttribute { name: "scales".into() })
    );
    assert_eq!(
        info.attr_string("mode"),
        Err(KernelError::MissingAttribute { name: "mode".into() })
    );
    assert_eq!(info.attr_string_or("mode", b"linear"), Ok(&b"linear"[..]));

    let shape = SymbolicShape::from_fixed(&TensorShape::new(&[2, 3]).expect("shape"));
    graph.values[0].ty = Some(ValueType { dtype: DataType::F32, shape: Some(shape.clone()) });
    graph.nodes[0]
        .attributes
        .push(Attribute { name: "scales".into(), value: AttrValue::Floats(vec![0.5, 2.0]) });
    graph.nodes[0]
        .attributes
        .push(Attribute { name: "mode".into(), value: AttrValue::String(b"nearest".to_vec()) });
    let info = KernelInfo::new(&graph.nodes[0], &graph, &def);
    assert_eq!(info.input_shape(0), Some(&shape));
    assert_eq!(info.attr_floats("scales"), Ok(&[0.5f32, 2.0][..]));
    assert_eq!(info.attr_string("mode"), Ok(&b"nearest"[..]));
    assert_eq!(info.attr_string_or("mode", b"linear"), Ok(&b"nearest"[..]));
    assert_eq!(
        info.attr_floats("mode"),
        Err(KernelError::AttributeType {
            name: "mode".into(),
            expected: AttrType::Floats,
            actual: AttrType::String,
        })
    );
    assert_eq!(
        info.attr_string_or("scales", b""),
        Err(KernelError::AttributeType {
            name: "scales".into(),
            expected: AttrType::String,
            actual: AttrType::Floats,
        })
    );
}

#[test]
fn a_kernel_sets_whole_outputs_once_and_of_their_type() {
    let graph = one_node(ADD, ONNX_DOMAIN_CONTRIB, 1, &[Some(DataType::F32); 3], 2);
    let mut outputs = [KernelOutput::new(DataType::F32), KernelOutput::unused()];
    let mut memory = JobMemory::new(256);
    let mut ctx = KernelContext::new(&graph.nodes[0], &[], &mut outputs, &mut memory, &Sequential);
    assert_eq!(ctx.domain(), ONNX_DOMAIN_CONTRIB);
    let debug = format!("{ctx:?}");
    assert!(debug.contains("KernelContext") && debug.contains("threads: 1"), "{debug}");

    // An output past the node's and one the node does not produce give the tensor back.
    let past = vector(&[1.0], ctx.memory());
    assert_eq!(ctx.set_output(5, past), Ok(()));
    let unused = vector(&[1.0], ctx.memory());
    assert_eq!(ctx.set_output(1, unused), Ok(()));
    assert_eq!(ctx.memory().used(), 0);

    let ints = Tensor::from_vec(TensorShape::new(&[1]).expect("shape"), vec![3i64], ctx.memory())
        .expect("tensor");
    let refused = ctx.set_output(0, ints).expect_err("another type");
    assert!(matches!(&refused, KernelError::Invalid(r) if r.contains("of type")), "{refused:?}");
    assert_eq!(ctx.memory().used(), 0);

    let first = vector(&[1.0, 2.0], ctx.memory());
    assert_eq!(ctx.set_output(0, first), Ok(()));
    let second = vector(&[3.0], ctx.memory());
    let twice = ctx.set_output(0, second).expect_err("set twice");
    assert_eq!(twice, KernelError::Invalid("output 0 set twice".into()));
    assert_eq!(ctx.memory().used(), 8);
    assert_eq!(outputs[0].tensor().map(|t| t.to_vec::<f32>()), Some(Ok(vec![1.0, 2.0])));
    assert!(outputs[1].tensor().is_none());
    outputs[0].take().expect("output").release(&mut memory);
    assert_eq!(memory.used(), 0);
}
