//! The operator tester of the kernel tests (026 FR-117, FR-128): a graph of one node built from the operator, its opset
//! version, its attributes and its inputs and expected outputs, whose kernel is found in [`crate::cpu_kernels`], built
//! and run as a prepared model runs it, and whose outputs are compared with the expected ones. It plays the part of the
//! original's operator tester for the translated tests, on the CPU only. A job has one thread unless the test gives it
//! more ([`OpTester::set_threads`]); its tasks then run in turn on the test's thread, and the tester counts them.
//! Before the run the kernel gets each weight of the graph to reorder, as a prepared model gives it, unless the test
//! turns that off ([`OpTester::set_pre_pack`]); the tester counts the weights it keeps, and checks that a kernel that
//! keeps one counts its bytes and that the bound it gave beforehand covers them, and that one that keeps none gave none
//! (026 FR-121: the memory of a prepared model and the bound the importer works out). A weight reaches the kernel, to
//! reorder and to compute, as a prepared model gives it: a tensor over the bytes of the model file, not one it owns.
//!
//! The comparison takes the same element type and shape and, element by element, equal integers and booleans, and
//! floats within `atol + rtol * |expected|` (two NaN equal, an infinity only equal to itself). The default tolerances
//! are those of [`DEFAULT_RTOL`] and [`DEFAULT_ATOL`]; a test may set its own, as the original's tests do.

use std::borrow::Cow;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::OnceLock;

use teseladb_infer::exec::{
    KernelContext, KernelCreateInfo, KernelOutput, KernelRegistry, Parallel,
};
use teseladb_infer::model::{
    AttrValue, Attribute, Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight,
};
use teseladb_infer::shape::{infer_model, merge_shape};
use teseladb_infer::tensor::{DataType, Element, JobMemory, SymbolicShape, Tensor, TensorShape};

/// A kernel that packed the weight of input `input` (`packed`) kept bytes (`kept`) within the bound it gave before
/// (`bound`); one that did not pack it kept nothing and gave no bound.
fn check_packed_bytes(
    input: usize,
    packed: bool,
    bound: Option<usize>,
    kept: usize,
) -> Result<(), String> {
    match (packed, bound) {
        // An empty weight packs into nothing.
        (true, Some(b)) if kept <= b && (kept > 0 || b == 0) => Ok(()),
        (false, None) if kept == 0 => Ok(()),
        _ => Err(format!(
            "input {input}: packed {packed}, {kept} bytes kept, bound {bound:?} given beforehand"
        )),
    }
}

/// The buffers a kernel gives of what it packed are all it keeps (`packed_bytes`), none of them in the model file's
/// bytes (`files`): the node locks exactly them in memory (026 FR-121).
fn check_packed_buffers(
    kernel: &dyn teseladb_infer::exec::OpKernel,
    files: &[Option<FileBytes>],
) -> Result<(), String> {
    let mut buffers = Vec::new();
    kernel.packed_buffers(&mut buffers);
    let given: usize = buffers.iter().map(|b| b.len()).sum();
    if given != kernel.packed_bytes() {
        return Err(format!(
            "the packed buffers hold {given} bytes and the kernel keeps {}",
            kernel.packed_bytes()
        ));
    }
    let in_file = |b: &[u8]| {
        files.iter().flatten().any(|f| {
            let (start, at) = (f.bytes().as_ptr() as usize, b.as_ptr() as usize);
            !b.is_empty() && at >= start && at < start + f.bytes().len()
        })
    };
    match buffers.iter().any(|b| in_file(b)) {
        true => Err("a packed buffer lies in the model file".to_owned()),
        false => Ok(()),
    }
}

/// The opset version of the standard domain a test runs at unless it names one: the last the executor loads.
pub(crate) const LATEST_OPSET: i64 = 26;
/// The opset of the original's `OpTester` when a test names none (`op_tester.h`, `opset_version = 7`).
pub(crate) const ORIGINAL_DEFAULT_OPSET: i64 = 7;
/// Relative tolerance of a float output unless the test sets one.
pub(crate) const DEFAULT_RTOL: f64 = 1e-4;
/// Absolute tolerance of a float output unless the test sets one.
pub(crate) const DEFAULT_ATOL: f64 = 1e-5;
/// Memory of the job a test runs in: a bound on what the job may reserve, not memory taken up front. The original's
/// tests reach 4 GiB (Gather's output of 46341 by 46341 bytes, beyond 2^31 elements, with its expected values).
const TEST_MEMORY_BYTES: usize = 1 << 33;

/// The kernels of the CPU, registered once for every test: under Miri registering them for each run of a node would
/// take most of the time of the tests.
fn registry() -> Result<&'static KernelRegistry, String> {
    static REGISTRY: OnceLock<Result<KernelRegistry, String>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| crate::cpu_kernels().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(Clone::clone)
}

/// What the kernel a node finds depends on: its domain, operator and opset version, which give its schema, and the
/// element types of its inputs and outputs by place (`None` for one left out), which the type constraints check.
type LookupKey = (String, String, i64, Vec<Option<DataType>>, Vec<Option<DataType>>);

/// The places of the table of kernels found under Miri ([`find_kernel`]): more than the keys the tests meet.
const FOUND_SLOTS: usize = 4096;

/// The kernel of `node` in the registry of the CPU. Natively every run looks it up; under Miri a lookup costs as much
/// as a small kernel's run (resolving the schema and checking every candidate's type constraints), so the kernel found
/// for a [`LookupKey`] is kept, in a table of places each set once, for the next node of the same key. A node that
/// finds none is looked up every time, so that its test sees the registry's reason.
fn find_kernel(graph: &Graph, node: &Node) -> Result<&'static KernelCreateInfo, String> {
    type Found = (LookupKey, &'static KernelCreateInfo);
    static FOUND: [OnceLock<Found>; FOUND_SLOTS] = [const { OnceLock::new() }; FOUND_SLOTS];
    let registry = registry()?;
    if !cfg!(miri) {
        return registry.find(graph, node).map_err(|e| e.to_string());
    }
    let types = |ids: &[Option<u32>]| -> Vec<Option<DataType>> {
        ids.iter()
            .map(|id| {
                id.and_then(|id| graph.value(id)).and_then(|v| v.ty.as_ref()).map(|t| t.dtype)
            })
            .collect()
    };
    let key: LookupKey = (
        node.domain.clone(),
        node.op_type.clone(),
        node.version,
        types(&node.inputs),
        types(&node.outputs),
    );
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let start = hasher.finish() as usize % FOUND_SLOTS;
    for slot in (0..FOUND_SLOTS).map(|i| &FOUND[(start + i) % FOUND_SLOTS]) {
        match slot.get() {
            Some((k, kernel)) if *k == key => return Ok(kernel),
            Some(_) => continue,
            None => {
                let kernel = registry.find(graph, node).map_err(|e| e.to_string())?;
                // Another thread may have taken the place first: the kernel found is the same either way.
                let _ = slot.set((key, kernel));
                return Ok(kernel);
            }
        }
    }
    registry.find(graph, node).map_err(|e| e.to_string())
}

/// Alignment of a weight in the tester's model file: that of a page's cache line, above every element's size.
const FILE_ALIGN: usize = 64;

/// The bytes of a weight as a model file holds them: its elements little-endian, from an address aligned to
/// [`FILE_ALIGN`].
struct FileBytes {
    raw: Vec<u8>,
    start: usize,
    len: usize,
}

impl FileBytes {
    /// The bytes of `tensor`'s elements.
    fn of(tensor: &Tensor<'_>) -> FileBytes {
        fn write<T: Element>(tensor: &Tensor<'_>, out: &mut [u8]) {
            let size = T::DATA_TYPE.size();
            let values = tensor.to_vec::<T>().expect("elements of the weight");
            for (value, place) in values.into_iter().zip(out.chunks_exact_mut(size)) {
                value.write_le(place);
            }
        }
        let len = tensor.size_in_bytes();
        let mut raw = vec![0u8; len + FILE_ALIGN];
        let start = raw.as_ptr().align_offset(FILE_ALIGN);
        let out = &mut raw[start..start + len];
        match tensor.dtype() {
            DataType::Bool => write::<bool>(tensor, out),
            DataType::I8 => write::<i8>(tensor, out),
            DataType::U8 => write::<u8>(tensor, out),
            DataType::I16 => write::<i16>(tensor, out),
            DataType::U16 => write::<u16>(tensor, out),
            DataType::I32 => write::<i32>(tensor, out),
            DataType::U32 => write::<u32>(tensor, out),
            DataType::I64 => write::<i64>(tensor, out),
            DataType::U64 => write::<u64>(tensor, out),
            DataType::F32 => write::<f32>(tensor, out),
            DataType::F64 => write::<f64>(tensor, out),
        }
        FileBytes { raw, start, len }
    }

    fn bytes(&self) -> &[u8] {
        &self.raw[self.start..self.start + self.len]
    }
}

/// One input or expected output.
struct Operand {
    tensor: Tensor<'static>,
    /// An input that is a weight of the graph (the original's constant initializer), not one of its inputs.
    initializer: bool,
    /// An optional input the node leaves out (the original's `AddOptionalInputEdge`): its tensor is not used.
    missing: bool,
    /// An output compared after sorting both its values and the expected ones (the original's `sort_output`).
    sorted: bool,
    /// The relative and absolute tolerance of this output alone, each `None` for the test's.
    tolerance: (Option<f64>, Option<f64>),
    /// The elements written little-endian, as a weight of the graph gives them to the shape inference.
    bytes: Vec<u8>,
}

/// What a test expects of a run, as the original's `OpTester::ExpectResult`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExpectResult {
    /// The node runs and gives the expected outputs.
    Success,
    /// The node fails with a reason that holds the expected text.
    Failure,
}

/// Dimensions given as the original's int64 vectors, as the tester takes them.
pub(crate) fn dims(values: &[i64]) -> Vec<usize> {
    values.iter().map(|&d| usize::try_from(d).expect("a dimension of the test")).collect()
}

/// The original's `ValueRange(count, start, step)`: `count` values from `start`, each one `step` above the one
/// before, added in the element type as the original adds them.
pub(crate) fn value_range<T: Copy + std::ops::Add<Output = T>>(
    count: usize,
    start: T,
    step: T,
) -> Vec<T> {
    let mut value = start;
    (0..count)
        .map(|_| {
            let current = value;
            value = value + step;
            current
        })
        .collect()
}

/// The split of a job with `threads` threads whose tasks run in turn on the calling thread, counted.
struct InTurn {
    threads: usize,
    tasks: Cell<usize>,
}

impl Parallel for InTurn {
    fn degree_of_parallelism(&self) -> usize {
        self.threads
    }

    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        self.tasks.set(self.tasks.get() + tasks.len());
        for task in tasks {
            task();
        }
    }
}

/// A test of one operator: a node and its data.
pub(crate) struct OpTester {
    op_type: &'static str,
    /// The domain of the operator, empty for the standard one.
    domain: &'static str,
    version: i64,
    attributes: Vec<Attribute>,
    inputs: Vec<Operand>,
    outputs: Vec<Operand>,
    rtol: f64,
    atol: f64,
    /// Limit of the memory of the test's tensors and of the job the node runs in.
    memory_limit: usize,
    memory: JobMemory,
    parallel: InTurn,
    /// Whether the kernel gets the chance to reorder its weights before the run, as a prepared model gives it (the
    /// original's session pre-packs unless its options turn it off).
    pre_pack: bool,
    /// Number of weights the kernel kept, reordered, in the runs so far.
    pre_packed: Cell<usize>,
    /// Whether the shape inference sees the inputs' shapes (the original's `AddShapeToTensorData`).
    shape_to_tensor_data: bool,
    /// The kernels the node is looked up in: those of the CPU unless a test gives its own, as the original's tests
    /// that run a kernel with a variable of its environment set.
    registry: Option<&'static KernelRegistry>,
    /// The bytes of the second-level cache the runs give the kernel, 0 for none.
    l2_cache_size: usize,
}

impl OpTester {
    /// A test of standard operator `op_type` at the last opset the executor loads.
    pub(crate) fn new(op_type: &'static str) -> OpTester {
        OpTester::with_opset(op_type, LATEST_OPSET)
    }

    /// A test of standard operator `op_type` at opset `version`.
    pub(crate) fn with_opset(op_type: &'static str, version: i64) -> OpTester {
        OpTester::with_domain(op_type, version, "")
    }

    /// A test of operator `op_type` of `domain` at opset `version`, as the original's
    /// `OpTester(op_type, version, domain)`.
    pub(crate) fn with_domain(
        op_type: &'static str,
        version: i64,
        domain: &'static str,
    ) -> OpTester {
        OpTester {
            op_type,
            domain,
            version,
            attributes: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            rtol: DEFAULT_RTOL,
            atol: DEFAULT_ATOL,
            memory_limit: TEST_MEMORY_BYTES,
            memory: JobMemory::new(TEST_MEMORY_BYTES),
            parallel: InTurn { threads: 1, tasks: Cell::new(0) },
            pre_pack: true,
            pre_packed: Cell::new(0),
            shape_to_tensor_data: true,
            registry: None,
            l2_cache_size: 0,
        }
    }

    /// Gives the runs a second-level cache of `bytes`, as the program gives the size it read from its system.
    pub(crate) fn set_l2_cache_size(&mut self, bytes: usize) -> &mut Self {
        self.l2_cache_size = bytes;
        self
    }

    /// Looks the node up in `registry` and not in the kernels of the CPU.
    pub(crate) fn set_registry(&mut self, registry: &'static KernelRegistry) -> &mut Self {
        self.registry = Some(registry);
        self
    }

    /// Gives the test's tensors and the node's job `bytes` of memory each, for a test whose shapes need more than
    /// the default; it comes before the inputs and outputs.
    pub(crate) fn set_job_memory(&mut self, bytes: usize) -> &mut Self {
        assert!(
            self.inputs.is_empty() && self.outputs.is_empty(),
            "the job memory is set before the inputs and outputs"
        );
        self.memory_limit = bytes;
        self.memory = JobMemory::new(bytes);
        self
    }

    /// Lets the kernel reorder the weights among its inputs before the run (`true`, the default) or not, as the
    /// original's session option that turns pre-packing off.
    pub(crate) fn set_pre_pack(&mut self, pre_pack: bool) -> &mut Self {
        self.pre_pack = pre_pack;
        self
    }

    /// Number of weights the kernel kept, reordered, in the runs so far.
    pub(crate) fn pre_packed_weights(&self) -> usize {
        self.pre_packed.get()
    }

    /// Gives the inputs' shapes to the shape inference of the node's schema (`true`, the default) or leaves them
    /// unknown, as the original's `AddShapeToTensorData`: without them the kernel meets a wrong shape first.
    pub(crate) fn add_shape_to_tensor_data(&mut self, add_shape: bool) -> &mut Self {
        self.shape_to_tensor_data = add_shape;
        self
    }

    /// Gives the job `threads` threads.
    pub(crate) fn set_threads(&mut self, threads: usize) -> &mut Self {
        self.parallel.threads = threads;
        self
    }

    /// Number of tasks the kernels split their work into in the runs so far.
    pub(crate) fn tasks_run(&self) -> usize {
        self.parallel.tasks.get()
    }

    fn operand<T: Element>(&mut self, dims: &[usize], values: &[T]) -> Operand {
        let shape = TensorShape::new(dims).expect("shape of the test");
        let tensor =
            Tensor::from_vec(shape, values.to_vec(), &mut self.memory).expect("tensor of the test");
        let size = T::DATA_TYPE.size();
        let mut bytes = vec![0u8; values.len() * size];
        for (value, out) in values.iter().zip(bytes.chunks_exact_mut(size)) {
            value.write_le(out);
        }
        Operand {
            tensor,
            initializer: false,
            missing: false,
            sorted: false,
            tolerance: (None, None),
            bytes,
        }
    }

    /// Leaves out an optional input of element type `T`, as the original's `AddOptionalInputEdge`.
    pub(crate) fn add_optional_input_edge<T: Element>(&mut self) -> &mut Self {
        let operand = Operand { missing: true, ..self.operand::<T>(&[0], &[]) };
        self.inputs.push(operand);
        self
    }

    /// Adds an input of shape `dims`.
    pub(crate) fn add_input<T: Element>(&mut self, dims: &[usize], values: &[T]) -> &mut Self {
        self.add_input_initializer(dims, values, false)
    }

    /// Adds an input of shape `dims` that is a weight of the graph when `is_initializer` holds, as the original's
    /// `AddInput(name, dims, values, is_initializer)`: the graph lists it among its weights and not among its inputs,
    /// and the node reads it as it reads any input.
    pub(crate) fn add_input_initializer<T: Element>(
        &mut self,
        dims: &[usize],
        values: &[T],
        is_initializer: bool,
    ) -> &mut Self {
        let operand = Operand { initializer: is_initializer, ..self.operand(dims, values) };
        self.inputs.push(operand);
        self
    }

    /// Leaves out an optional output of element type `T`, as the original's `AddOptionalOutputEdge`: the node does
    /// not produce it and the test does not compare it.
    pub(crate) fn add_optional_output_edge<T: Element>(&mut self) -> &mut Self {
        let operand = Operand { missing: true, ..self.operand::<T>(&[0], &[]) };
        self.outputs.push(operand);
        self
    }

    /// Adds an expected output of shape `dims`.
    pub(crate) fn add_output<T: Element>(&mut self, dims: &[usize], values: &[T]) -> &mut Self {
        let operand = self.operand(dims, values);
        self.outputs.push(operand);
        self
    }

    /// Adds an expected output of shape `dims` with tolerances of its own, as the original's
    /// `AddOutput(name, dims, values, sort_output = false, rel_error, abs_error)`: a tolerance of 0 leaves that kind at
    /// the test's.
    pub(crate) fn add_output_with_tolerance<T: Element>(
        &mut self,
        dims: &[usize],
        values: &[T],
        rel_error: f64,
        abs_error: f64,
    ) -> &mut Self {
        let own = |v: f64| (v != 0.0).then_some(v);
        let operand =
            Operand { tolerance: (own(rel_error), own(abs_error)), ..self.operand(dims, values) };
        self.outputs.push(operand);
        self
    }

    /// Adds an expected output of shape `dims` whose values are compared in any order, as the original's
    /// `AddOutput(name, dims, values, sort_output = true)`: both lists are sorted before the comparison.
    pub(crate) fn add_output_sorted<T: Element>(
        &mut self,
        dims: &[usize],
        values: &[T],
    ) -> &mut Self {
        let operand = Operand { sorted: true, ..self.operand(dims, values) };
        self.outputs.push(operand);
        self
    }

    /// Adds an integer attribute.
    pub(crate) fn add_attribute_int(&mut self, name: &str, value: i64) -> &mut Self {
        self.attributes.push(Attribute { name: name.to_string(), value: AttrValue::Int(value) });
        self
    }

    /// Adds an attribute of any value, such as a tensor.
    pub(crate) fn add_attribute(&mut self, name: &str, value: AttrValue) -> &mut Self {
        self.attributes.push(Attribute { name: name.to_string(), value });
        self
    }

    /// Adds an attribute of integers.
    pub(crate) fn add_attribute_ints(&mut self, name: &str, values: &[i64]) -> &mut Self {
        self.attributes
            .push(Attribute { name: name.to_string(), value: AttrValue::Ints(values.to_vec()) });
        self
    }

    /// Adds a float attribute.
    pub(crate) fn add_attribute_float(&mut self, name: &str, value: f32) -> &mut Self {
        self.attributes.push(Attribute { name: name.to_string(), value: AttrValue::Float(value) });
        self
    }

    /// Adds an attribute of floats.
    pub(crate) fn add_attribute_floats(&mut self, name: &str, values: &[f32]) -> &mut Self {
        self.attributes
            .push(Attribute { name: name.to_string(), value: AttrValue::Floats(values.to_vec()) });
        self
    }

    /// Adds an attribute of strings.
    pub(crate) fn add_attribute_strings(&mut self, name: &str, values: &[&str]) -> &mut Self {
        let values = values.iter().map(|v| v.as_bytes().to_vec()).collect();
        self.attributes
            .push(Attribute { name: name.to_string(), value: AttrValue::Strings(values) });
        self
    }

    /// Adds a string attribute.
    pub(crate) fn add_attribute_string(&mut self, name: &str, value: &str) -> &mut Self {
        self.attributes.push(Attribute {
            name: name.to_string(),
            value: AttrValue::String(value.as_bytes().to_vec()),
        });
        self
    }

    /// Sets the relative tolerance of the float outputs.
    pub(crate) fn set_output_rel_err(&mut self, rtol: f64) -> &mut Self {
        self.rtol = rtol;
        self
    }

    /// Sets the absolute tolerance of the float outputs, as the original's `SetOutputAbsErr`.
    pub(crate) fn set_output_abs_err(&mut self, atol: f64) -> &mut Self {
        self.atol = atol;
        self
    }

    /// The graph of the node: its inputs, then its outputs. A weight's tensor is its place among the weights. The
    /// inputs carry their shapes unless the test leaves them out (`AddShapeToTensorData(false)`), as the original's
    /// graph declares them.
    fn graph(&self) -> Graph {
        let given = self.inputs.len();
        let typed = |i: usize, t: &Operand| Value {
            name: format!("v{i}"),
            ty: Some(ValueType {
                dtype: t.tensor.dtype(),
                shape: (i < given && self.shape_to_tensor_data && !t.missing)
                    .then(|| SymbolicShape::from_fixed(t.tensor.shape())),
            }),
        };
        let values: Vec<Value> =
            self.inputs.iter().chain(&self.outputs).enumerate().map(|(i, t)| typed(i, t)).collect();
        let count = values.len() as u32;
        let inputs = self.inputs.len() as u32;
        let produced = |i: &u32| !self.outputs[(*i - inputs) as usize].missing;
        let node = Node {
            name: String::new(),
            domain: self.domain.to_string(),
            op_type: self.op_type.to_string(),
            overload: String::new(),
            version: self.version,
            inputs: (0..inputs).map(|i| (!self.inputs[i as usize].missing).then_some(i)).collect(),
            outputs: (inputs..count).map(|i| produced(&i).then_some(i)).collect(),
            attributes: self.attributes.clone(),
        };
        let weight = |i: &u32| self.inputs[*i as usize].initializer;
        let given = |i: &u32| !self.inputs[*i as usize].missing;
        let initializers = (0..inputs)
            .filter(weight)
            .zip(0u32..)
            .map(|(value, tensor)| Initializer { value, tensor })
            .collect();
        Graph {
            name: String::new(),
            values,
            inputs: (0..inputs).filter(|i| !weight(i) && given(i)).collect(),
            outputs: (inputs..count).filter(produced).collect(),
            initializers,
            nodes: vec![node],
        }
    }

    /// The weights are the graph's constants, which the kernel may read when it is built (the original's tester makes
    /// an input added as an initializer a constant initializer of the session).
    fn constants(&self, graph: &Graph) -> Vec<(u32, &Tensor<'static>)> {
        graph
            .initializers
            .iter()
            .map(|init| (init.value, &self.inputs[init.value as usize].tensor))
            .collect()
    }

    /// Builds the node's kernel with the graph's constants without running it: the reason the creation refuses it,
    /// as the original's session fails to create a kernel whose constructor throws.
    pub(crate) fn create_kernel(&self) -> Result<(), String> {
        self.math_kernels().map(|_| ())
    }

    /// Builds the node's kernel as [`OpTester::create_kernel`] does and gives the names of the float and quantized
    /// math kernels it computes with.
    pub(crate) fn math_kernels(
        &self,
    ) -> Result<(Option<&'static str>, Option<&'static str>), String> {
        let graph = self.graph();
        let node = &graph.nodes[0];
        let kernel = match self.registry {
            Some(registry) => registry.find(&graph, node).map_err(|e| e.to_string())?,
            None => find_kernel(&graph, node)?,
        };
        kernel
            .create_for_with_constants(
                node,
                &graph,
                crate::cpu::detected_cpu(),
                &self.constants(&graph),
            )
            .map(|kernel| kernel.math_kernels())
            .map_err(|e| e.to_string())
    }

    /// Runs the node and gives its outputs, or the reason it does not run; a left-out output is `None`.
    fn produced(&mut self) -> Result<Vec<Option<Tensor<'static>>>, String> {
        let graph = self.graph();
        let node = &graph.nodes[0];
        let kernel = match self.registry {
            Some(registry) => registry.find(&graph, node).map_err(|e| e.to_string())?,
            None => find_kernel(&graph, node)?,
        };
        let constants = self.constants(&graph);
        // The node's math kernels are the fastest of this CPU, those the node prepares its models for.
        let mut kernel = kernel
            .create_for_with_constants(node, &graph, crate::cpu::detected_cpu(), &constants)
            .map_err(|e| e.to_string())?;
        // A weight reaches the kernel as a prepared model gives it: a tensor over the bytes of the model file.
        let files: Vec<Option<FileBytes>> = self
            .inputs
            .iter()
            .map(|t| (t.initializer && !t.missing).then(|| FileBytes::of(&t.tensor)))
            .collect();
        let weights: Vec<Option<Tensor<'_>>> = self
            .inputs
            .iter()
            .zip(&files)
            .map(|(t, file)| {
                file.as_ref().map(|f| {
                    Tensor::borrowed(t.tensor.dtype(), *t.tensor.shape(), f.bytes())
                        .expect("a weight over the bytes of the file")
                })
            })
            .collect();
        if self.pre_pack {
            for (i, weight) in weights.iter().enumerate() {
                let Some(weight) = weight else { continue };
                let bound = kernel.pre_pack_bound(i, weight);
                let before = kernel.packed_bytes();
                let packed = kernel.pre_pack(i, weight).map_err(|e| e.to_string())?;
                check_packed_bytes(i, packed, bound, kernel.packed_bytes() - before)?;
                if packed {
                    self.pre_packed.set(self.pre_packed.get() + 1);
                }
            }
            check_packed_buffers(kernel.as_ref(), &files)?;
        }
        let inputs: Vec<Option<&Tensor<'_>>> = self
            .inputs
            .iter()
            .zip(&weights)
            .map(|(t, weight)| match weight {
                Some(weight) => Some(weight),
                None => (!t.missing).then_some(&t.tensor),
            })
            .collect();
        let mut slots: Vec<KernelOutput> = self
            .outputs
            .iter()
            .map(|t| {
                if t.missing { KernelOutput::unused() } else { KernelOutput::new(t.tensor.dtype()) }
            })
            .collect();
        let mut memory = JobMemory::new(self.memory_limit);
        let mut ctx = KernelContext::new(node, &inputs, &mut slots, &mut memory, &self.parallel)
            .with_l2_cache_size(self.l2_cache_size);
        kernel.compute(&mut ctx).map_err(|e| e.to_string())?;
        slots
            .iter_mut()
            .zip(&self.outputs)
            .enumerate()
            .map(|(i, (s, want))| match (want.missing, s.take()) {
                (true, _) => Ok(None),
                (false, Some(t)) => Ok(Some(t)),
                (false, None) => Err(format!("output {i} not produced")),
            })
            .collect()
    }

    /// Runs the node and gives its outputs, or the reason it does not run.
    pub(crate) fn outputs(&mut self) -> Result<Vec<Tensor<'static>>, String> {
        Ok(self.produced()?.into_iter().flatten().collect())
    }

    /// Runs the node and fails unless every output it produces is the expected one.
    pub(crate) fn run(&mut self) {
        self.run_and_fetch();
    }

    /// Runs the node as [`OpTester::run`] does and gives the outputs it produced, as the original's `Run` followed
    /// by `GetFetches`; a left-out output is `None`.
    pub(crate) fn run_and_fetch(&mut self) -> Vec<Option<Tensor<'static>>> {
        let label = format!("{} at opset {}", self.op_type, self.version);
        let got = self.produced().unwrap_or_else(|e| panic!("{label}: {e}"));
        assert_eq!(got.len(), self.outputs.len(), "{label}: number of outputs");
        for (i, (have, want)) in got.iter().zip(&self.outputs).enumerate() {
            let Some(have) = have else { continue };
            let rtol = want.tolerance.0.unwrap_or(self.rtol);
            let atol = want.tolerance.1.unwrap_or(self.atol);
            let result = if want.sorted {
                compare_sorted(&want.tensor, have, rtol, atol)
            } else {
                compare(&want.tensor, have, rtol, atol)
            };
            if let Err(e) = result {
                panic!("{label}: output {i}: {e}");
            }
        }
        got
    }

    /// Runs the node as the original's `Run(expect_result, expected_failure)`.
    pub(crate) fn run_as(&mut self, expect: ExpectResult, expected_failure: &str) {
        match expect {
            ExpectResult::Success => self.run(),
            ExpectResult::Failure => self.run_expect_failure(expected_failure),
        }
    }

    /// [`Self::inference_failure`] for a test of the schema alone, without the kernel.
    pub(crate) fn schema_failure(&self) -> Option<String> {
        self.inference_failure()
    }

    /// The reason the shape inference of the node's schema refuses it, given the shapes of its inputs, as the
    /// original's tester resolves its graph before it runs the kernel; `None` when inference takes it. Weights stay
    /// weights, so inference sees their shapes and their values, as the original's graph gives them; an operator of
    /// another domain is resolved with that domain imported at the test's version and the standard one at the last
    /// opset the executor loads. The original's `AddData` declares the
    /// expected outputs with their shapes too, and its graph merges each inferred output shape into the declared one
    /// (`MergeShapeInfo` of `graph.cc`): that merge is the last check.
    fn inference_failure(&self) -> Option<String> {
        let mut graph = self.graph();
        let given = self.inputs.len();
        for (i, (value, operand)) in
            graph.values.iter_mut().zip(self.inputs.iter().chain(&self.outputs)).enumerate()
        {
            let shape = (i < given && self.shape_to_tensor_data)
                .then(|| SymbolicShape::from_fixed(operand.tensor.shape()));
            value.ty = Some(ValueType { dtype: operand.tensor.dtype(), shape });
        }
        let weights: Vec<Weight<'_>> = self
            .inputs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.initializer)
            .map(|(i, t)| Weight {
                name: format!("v{i}"),
                dtype: t.tensor.dtype(),
                dims: t.tensor.shape().dims().to_vec(),
                data: Cow::Borrowed(&t.bytes),
            })
            .collect();
        for (i, value) in graph.values.iter_mut().enumerate().take(given) {
            if self.inputs[i].initializer {
                let shape = Some(SymbolicShape::from_fixed(self.inputs[i].tensor.shape()));
                value.ty = Some(ValueType { dtype: self.inputs[i].tensor.dtype(), shape });
            }
        }
        let opsets = if self.domain.is_empty() {
            vec![Opset { domain: String::new(), version: self.version }]
        } else {
            vec![
                Opset { domain: String::new(), version: LATEST_OPSET },
                Opset { domain: self.domain.to_string(), version: self.version },
            ]
        };
        let model = match infer_model(&Model { opsets, graph, functions: Vec::new() }, &weights) {
            Ok(model) => model,
            Err(e) => return Some(e.to_string()),
        };
        if !self.shape_to_tensor_data {
            return None;
        }
        let inferred = model.graph.values.iter().skip(given).map(|v| v.ty.as_ref());
        self.outputs.iter().zip(inferred).filter(|(want, _)| !want.missing).find_map(
            |(want, ty)| {
                let source = ty.and_then(|t| t.shape.as_ref())?;
                let mut target = SymbolicShape::from_fixed(want.tensor.shape()).dims().to_vec();
                merge_shape(source.dims(), &mut target).err().map(|e| e.to_string())
            },
        )
    }

    /// Runs the node and fails unless it fails with a reason that holds `expected`: the reason of the shape
    /// inference of its schema, which the original meets first, or else that of its kernel.
    pub(crate) fn run_expect_failure(&mut self, expected: &str) {
        // The inference gives each reason with the kind the original puts before it (`[ShapeInferenceError] `,
        // `[TypeInferenceError] `), but not the node and output the original names before a reason of its graph's
        // resolution (`Node:node1 Output:Y `): the tester merges the declared outputs itself.
        let mut reason = expected;
        if let Some(rest) = reason.strip_prefix("Node:") {
            let mut words = rest.splitn(3, ' ');
            if let (Some(_), Some(output), Some(rest)) = (words.next(), words.next(), words.next())
                && output.starts_with("Output:")
            {
                reason = rest;
            }
        }
        if self.inference_failure().is_some_and(|e| e.contains(reason)) {
            return;
        }
        match self.outputs() {
            Ok(_) => panic!("{} at opset {}: ran, expected a failure", self.op_type, self.version),
            Err(e) => assert!(e.contains(expected), "{e}"),
        }
    }
}

/// Uniform draws in `[low, high)` from a fixed seed, for the original's random inputs.
pub(crate) fn uniform(seed: u64, n: usize, low: f32, high: f32) -> Vec<f32> {
    let mut state = seed;
    (0..n)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            low + (high - low) * ((state >> 40) as f32 / (1u64 << 24) as f32)
        })
        .collect()
}

/// A stand-in for the original's `std::rand()` where its tests seed it from the clock (`std::srand(std::time(0))`):
/// draws in `[0, 2^31)` from a fixed seed, so that a failure repeats.
pub(crate) struct ClockRand(u64);

impl ClockRand {
    /// Draws from `seed`.
    pub(crate) fn new(seed: u64) -> ClockRand {
        ClockRand(seed)
    }

    /// The next draw, as the original's `static_cast<int64_t>(std::rand())`.
    pub(crate) fn next(&mut self) -> i64 {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as i64
    }
}

/// Modulus of `std::minstd_rand0`, the `std::default_random_engine` of the C++ library the original's Linux build
/// links (libstdc++).
const MINSTD_MODULUS: u64 = (1 << 31) - 1;
/// Multiplier of `std::minstd_rand0`.
const MINSTD_RAND0_MULTIPLIER: u64 = 16_807;

/// The original's `RandomValueGenerator` with a fixed seed, as its Linux build draws: `std::default_random_engine` of
/// libstdc++ (`minstd_rand0`) and `std::uniform_real_distribution<float>`, whose canonical value libstdc++ takes from
/// one draw in 32-bit floats. The C++ library of macOS (libc++) takes `minstd_rand` as its default engine and draws
/// other values from the same seed.
pub(crate) struct RandomValueGenerator {
    state: u64,
}

impl RandomValueGenerator {
    /// A generator seeded as `std::minstd_rand0(seed)`.
    pub(crate) fn new(seed: u32) -> RandomValueGenerator {
        let state = u64::from(seed) % MINSTD_MODULUS;
        RandomValueGenerator { state: if state == 0 { 1 } else { state } }
    }

    fn next(&mut self) -> u64 {
        self.state = self.state * MINSTD_RAND0_MULTIPLIER % MINSTD_MODULUS;
        self.state
    }

    /// libstdc++'s `generate_canonical<float, 24>`: the engine's 31 bits cover the 24 of a float in one draw, divided
    /// by the engine's range rounded to a float, and a value that rounds to 1 is the float just below it.
    fn canonical(&mut self) -> f32 {
        let range = (MINSTD_MODULUS - 1) as f32;
        let value = (self.next() - 1) as f32 / range;
        if value >= 1.0 { 1.0f32.next_down() } else { value }
    }

    /// `Uniform<float>(dims, min, max)`: `count` values in `[min, max)`, as `canonical * (max - min) + min`.
    pub(crate) fn uniform(&mut self, count: usize, min: f32, max: f32) -> Vec<f32> {
        (0..count).map(|_| self.canonical() * (max - min) + min).collect()
    }

    /// `Gaussian<float>(dims, mean, stddev)`: `count` values of libstdc++'s `std::normal_distribution<float>`, a new
    /// one per call: Marsaglia's polar method in 32-bit floats, two canonical draws per pair until the point falls
    /// inside the unit circle (and not at its centre), the second value of each pair given first and the first one
    /// kept for the next value.
    pub(crate) fn gaussian(&mut self, count: usize, mean: f32, stddev: f32) -> Vec<f32> {
        let mut saved = None;
        (0..count)
            .map(|_| {
                let value = saved.take().unwrap_or_else(|| {
                    let (x, y, r2) = loop {
                        let x = 2.0 * self.canonical() - 1.0;
                        let y = 2.0 * self.canonical() - 1.0;
                        let r2 = x * x + y * y;
                        if r2 <= 1.0 && r2 != 0.0 {
                            break (x, y, r2);
                        }
                    };
                    let mult = (-2.0 * r2.ln() / r2).sqrt();
                    saved = Some(x * mult);
                    y * mult
                });
                value * stddev + mean
            })
            .collect()
    }

    /// `Discrete(dims, candidates)`: `count` values each drawn among `candidates` by libstdc++'s
    /// `uniform_int_distribution` over the engine, which scales the engine's range down to the candidates and draws
    /// again past the last whole multiple.
    pub(crate) fn discrete<T: Copy>(&mut self, count: usize, candidates: &[T]) -> Vec<T> {
        let engine_range = MINSTD_MODULUS - 2;
        let wanted = candidates.len() as u64;
        let scaling = engine_range / wanted;
        let past = wanted * scaling;
        (0..count)
            .map(|_| {
                loop {
                    let drawn = self.next() - 1;
                    if drawn < past {
                        break candidates[(drawn / scaling) as usize];
                    }
                }
            })
            .collect()
    }
}

/// The original's activation inputs: ordinary values, values whose exponential overflows, the smallest normal and
/// subnormals, the largest values and infinity; then its random batches in [-1, 1) (a sample of them under Miri).
pub(crate) fn activation_inputs_f32() -> Vec<Vec<f32>> {
    let mut sets = vec![vec![
        -1.0,
        0.0,
        1.0,
        100.0,
        -100.0,
        1000.0,
        -1000.0,
        f32::MIN_POSITIVE,
        f32::MIN_POSITIVE / 10.0,
        -f32::MIN_POSITIVE / 10.0,
        f32::MAX,
        -f32::MAX,
        f32::INFINITY,
    ]];
    let sizes: &[usize] = if cfg!(miri) { &[1, 2, 4, 9, 33] } else { &[1, 2, 4, 9, 100_000] };
    for (i, &n) in sizes.iter().enumerate() {
        sets.push(uniform(i as u64 + 1, n, -1.0, 1.0));
    }
    sets
}

/// The error function in double, by its series near 0 and its continued fraction away from it.
pub(crate) fn erf(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let a = x.abs();
    // Beyond 6 the complement is below half the double's epsilon: the error function rounds to 1.
    if a >= 6.0 {
        return 1f64.copysign(x);
    }
    if a < 2.5 {
        let (mut term, mut sum, mut n) = (a, a, 0.0);
        while term.abs() > 1e-17 * sum.abs() {
            n += 1.0;
            term *= -a * a / n;
            sum += term / (2.0 * n + 1.0);
        }
        return (2.0 / std::f64::consts::PI.sqrt() * sum).copysign(x);
    }
    let mut fraction = 0.0;
    for k in (1..60).rev() {
        fraction = f64::from(k) / 2.0 / (a + fraction);
    }
    let erfc = (-a * a).exp() / std::f64::consts::PI.sqrt() / (a + fraction);
    (1.0 - erfc).copysign(x)
}

/// The original's expected Gelu with the error function, `x * 0.5 * (1 + erf(x / sqrt(2)))`, worked in double and
/// rounded once to float so that its tails hold.
pub(crate) fn gelu_erf(x: f32) -> f32 {
    (0.5 * f64::from(x) * (1.0 + erf(f64::from(x) * std::f64::consts::FRAC_1_SQRT_2))) as f32
}

/// The absolute tolerance the original's `TestActivationOp` gives QuickGelu.
const QUICK_GELU_ABS_ERROR: f64 = 0.0001;

/// The original's `TestActivationOp`: `op` of `domain` at `opset` with float `attributes` and `strings` on each set of
/// `inputs`, a run per set, against `f` of each element; QuickGelu with the original's tolerance.
pub(crate) fn test_activation_op<T: Element>(
    op: &'static str,
    opset: i64,
    domain: &'static str,
    inputs: &[Vec<T>],
    f: impl Fn(T) -> T,
    attributes: &[(&str, f32)],
    strings: &[(&str, &str)],
) {
    for input in inputs {
        let mut test = OpTester::with_domain(op, opset, domain);
        for &(name, value) in attributes {
            test.add_attribute_float(name, value);
        }
        for &(name, value) in strings {
            test.add_attribute_string(name, value);
        }
        let output: Vec<T> = input.iter().map(|&x| f(x)).collect();
        test.add_input::<T>(&[input.len()], input);
        test.add_output::<T>(&[output.len()], &output);
        if op == "QuickGelu" {
            test.set_output_abs_err(QUICK_GELU_ABS_ERROR);
        }
        test.run();
    }
}

/// Whether `got` is `expected`: the same type and shape and each element equal, floats within the tolerance.
pub(crate) fn compare(
    expected: &Tensor<'_>,
    got: &Tensor<'_>,
    rtol: f64,
    atol: f64,
) -> Result<(), String> {
    if got.dtype() != expected.dtype() {
        return Err(format!("type {}, expected {}", got.dtype(), expected.dtype()));
    }
    if got.shape() != expected.shape() {
        return Err(format!(
            "shape {:?}, expected {:?}",
            got.shape().dims(),
            expected.shape().dims()
        ));
    }
    match expected.dtype() {
        DataType::F32 => floats(expected, got, |v: f32| f64::from(v), rtol, atol),
        DataType::F64 => floats(expected, got, |v: f64| v, rtol, atol),
        DataType::Bool => exact::<bool>(expected, got),
        DataType::I8 => exact::<i8>(expected, got),
        DataType::U8 => exact::<u8>(expected, got),
        DataType::I16 => exact::<i16>(expected, got),
        DataType::U16 => exact::<u16>(expected, got),
        DataType::I32 => exact::<i32>(expected, got),
        DataType::U32 => exact::<u32>(expected, got),
        DataType::I64 => exact::<i64>(expected, got),
        DataType::U64 => exact::<u64>(expected, got),
    }
}

/// Whether `got` holds the values of `expected` in any order: the same type and shape, and the two lists equal once
/// sorted, floats within the tolerance.
pub(crate) fn compare_sorted(
    expected: &Tensor<'_>,
    got: &Tensor<'_>,
    rtol: f64,
    atol: f64,
) -> Result<(), String> {
    if got.dtype() != expected.dtype() || got.shape() != expected.shape() {
        return compare(expected, got, rtol, atol);
    }
    let floats_of = |t: &Tensor<'_>| -> Result<Vec<f64>, String> {
        match t.dtype() {
            DataType::F32 => Ok(t
                .to_vec::<f32>()
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(f64::from)
                .collect()),
            _ => t.to_vec::<f64>().map_err(|e| e.to_string()),
        }
    };
    let integers_of = |t: &Tensor<'_>| -> Result<Vec<i128>, String> {
        let widen = |e: teseladb_infer::tensor::TensorError| e.to_string();
        Ok(match t.dtype() {
            DataType::Bool => {
                t.to_vec::<bool>().map_err(widen)?.into_iter().map(i128::from).collect()
            }
            DataType::I8 => t.to_vec::<i8>().map_err(widen)?.into_iter().map(i128::from).collect(),
            DataType::U8 => t.to_vec::<u8>().map_err(widen)?.into_iter().map(i128::from).collect(),
            DataType::I16 => {
                t.to_vec::<i16>().map_err(widen)?.into_iter().map(i128::from).collect()
            }
            DataType::U16 => {
                t.to_vec::<u16>().map_err(widen)?.into_iter().map(i128::from).collect()
            }
            DataType::I32 => {
                t.to_vec::<i32>().map_err(widen)?.into_iter().map(i128::from).collect()
            }
            DataType::U32 => {
                t.to_vec::<u32>().map_err(widen)?.into_iter().map(i128::from).collect()
            }
            DataType::I64 => {
                t.to_vec::<i64>().map_err(widen)?.into_iter().map(i128::from).collect()
            }
            DataType::U64 => {
                t.to_vec::<u64>().map_err(widen)?.into_iter().map(i128::from).collect()
            }
            DataType::F32 | DataType::F64 => Vec::new(),
        })
    };
    if matches!(expected.dtype(), DataType::F32 | DataType::F64) {
        let (mut want, mut have) = (floats_of(expected)?, floats_of(got)?);
        want.sort_by(f64::total_cmp);
        have.sort_by(f64::total_cmp);
        for (i, (w, h)) in want.into_iter().zip(have).enumerate() {
            let close = (w.is_nan() && h.is_nan())
                || w == h
                || (w.is_finite() && h.is_finite() && (h - w).abs() <= atol + rtol * w.abs());
            if !close {
                return Err(format!("sorted element {i} is {h}, expected {w}"));
            }
        }
        return Ok(());
    }
    let (mut want, mut have) = (integers_of(expected)?, integers_of(got)?);
    want.sort_unstable();
    have.sort_unstable();
    match want.iter().zip(&have).position(|(w, h)| w != h) {
        None => Ok(()),
        Some(i) => Err(format!("sorted element {i} is {}, expected {}", have[i], want[i])),
    }
}

fn floats<T: Element>(
    expected: &Tensor<'_>,
    got: &Tensor<'_>,
    to: impl Fn(T) -> f64,
    rtol: f64,
    atol: f64,
) -> Result<(), String> {
    let want = expected.to_vec::<T>().map_err(|e| e.to_string())?;
    let have = got.to_vec::<T>().map_err(|e| e.to_string())?;
    for (i, (w, h)) in want.into_iter().zip(have).enumerate() {
        let (w, h) = (to(w), to(h));
        let close = (w.is_nan() && h.is_nan())
            || w == h
            || (w.is_finite() && h.is_finite() && (h - w).abs() <= atol + rtol * w.abs());
        if !close {
            return Err(format!("element {i} is {h}, expected {w} (rtol {rtol}, atol {atol})"));
        }
    }
    Ok(())
}

fn exact<T: Element>(expected: &Tensor<'_>, got: &Tensor<'_>) -> Result<(), String> {
    let want = expected.to_vec::<T>().map_err(|e| e.to_string())?;
    let have = got.to_vec::<T>().map_err(|e| e.to_string())?;
    match want.iter().zip(&have).position(|(w, h)| w != h) {
        None => Ok(()),
        Some(i) => Err(format!("element {i} is {:?}, expected {:?}", have[i], want[i])),
    }
}

#[test]
fn the_random_values_are_those_of_the_original_on_linux() {
    // PRelu_MultiChannel4D's draws from seed 2345, printed by the original's code built with GCC 12 on aarch64 and
    // x86_64: the first of the 120 inputs, the four slopes after them, and the last three inputs and slope.
    let mut random = RandomValueGenerator::new(2345);
    let inputs = random.uniform(120, -16.0, 16.0);
    assert_eq!(inputs[..3], [-15.412709, -1.4043779, 12.623377]);
    assert_eq!(inputs[119], 11.26173);
    assert_eq!(random.uniform(4, -1.0, 1.0), [-0.2553211, 0.818413, -0.93187153, 0.03540492]);
    random.uniform(124 + 3 + 1, -16.0, 16.0);
    assert_eq!(random.uniform(3, -16.0, 16.0), [0.335289, 3.2176533, -0.9137869]);
    assert_eq!(random.uniform(1, -1.0, 1.0), [0.12422788]);
}

#[test]
fn an_initializer_is_a_weight_of_the_graph_and_not_one_of_its_inputs() {
    let mut test = OpTester::new("Add");
    test.add_input::<f32>(&[1], &[1.0]);
    test.add_input_initializer::<f32>(&[1], &[2.0], true);
    test.add_input_initializer::<f32>(&[1], &[3.0], false);
    test.add_input_initializer::<f32>(&[1], &[4.0], true);
    test.add_output::<f32>(&[1], &[0.0]);
    let graph = test.graph();
    assert_eq!(graph.inputs, [0, 2]);
    assert_eq!(
        graph.initializers,
        [Initializer { value: 1, tensor: 0 }, Initializer { value: 3, tensor: 1 }]
    );
    assert_eq!(graph.nodes[0].inputs, [Some(0), Some(1), Some(2), Some(3)]);
    assert_eq!(graph.outputs, [4]);
}
