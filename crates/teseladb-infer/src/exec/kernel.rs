// Origin: e3dce3f5c66b5ac7ecadbff4e41a44df6e07c9dc426e0f374bf5bf2aa02af7a3
// Origin: 4f89c73feccc98b5a7ca7177b682c851a6cd7145a7b42c8f6ace39acea4df45a
// Origin: cfca90123fe090784879eabdb4e1000cc09e131e038f8d9866fb7974f8bd6883
// Origin: 2d27fa6b42e272ffbb0820467bd3485d146b722ec0fe25cffa78f4a0ef3820c4
// Origin: c9b1ab827021973622d8bff3024b0da95f61a7a23d07aee06b2c638418b868f4
// Origin: 5b1eac8244a5626f2dddd194dccf71ce66983d552c13d82bae1930bb8aeb6847
// Origin: 938478a8222ee4f0e43d86e5be660796d57c5eeb39b57c072d8a5de13c61e178
// Origin: 8ee7b8445318000adbdb59114cd10aee0c67fdae39241d306acd4c330aefd8cd
//! The operator kernel and what it gets to run (026 FR-117, FR-123, FR-124, FR-130), from the original's kernel, its
//! context, the information it is built from and the reading of a node's attributes.
//!
//! A kernel ([`OpKernel`]) is built once per node when the model is prepared, from [`KernelInfo`]: the node, the graph
//! that holds it (for the types of its values) and the definition it was registered with. The prepared model is shared
//! by every inference thread (D-236), so a kernel is `Send + Sync` and computes through `&self`. Before the first run it
//! may reorder a constant weight in the layout its math kernel wants ([`OpKernel::pre_pack`]).
//!
//! Each run of a node gets a [`KernelContext`]: its input tensors (a missing optional input is `None`), its output
//! slots, which reserve their tensor from the memory of the job when the kernel asks for an output with its shape, that
//! memory for temporary buffers, and the split of the work over the job's inference threads ([`Parallel`]). The
//! original's thread pool comes from a file of Eigen (D-237) and is not translated: the server implements
//! [`Parallel`] over the node's inference threads, and the crate starts no thread (FR-124, FR-130).

use std::fmt;

use super::executor::RunError;
use super::registry::KernelDef;
use crate::model::{AttrValue, Graph, Node};
use crate::plan::cpu_adjust::CpuTarget;
use crate::schema::AttrType;
use crate::tensor::{DataType, JobMemory, SymbolicShape, Tensor, TensorError, TensorShape};

/// A run of a kernel that fails, or a kernel that cannot be built.
#[derive(Clone, Debug, PartialEq)]
pub enum KernelError {
    /// A required input is missing.
    MissingInput {
        /// Index of the input.
        index: usize,
    },
    /// A required output is not produced by the node.
    MissingOutput {
        /// Index of the output.
        index: usize,
    },
    /// An output asked for again with another shape.
    OutputShapeChanged {
        /// Index of the output.
        index: usize,
    },
    /// A required attribute is missing.
    MissingAttribute {
        /// Name of the attribute.
        name: String,
    },
    /// An attribute of another type.
    AttributeType {
        /// Name of the attribute.
        name: String,
        /// The type asked for.
        expected: AttrType,
        /// The type it has.
        actual: AttrType,
    },
    /// An index that came in a tensor is outside its axis (`contracts/graph-runtime.md`, «Ejecución»).
    IndexOutOfRange {
        /// The index.
        index: i64,
        /// The axis.
        axis: usize,
        /// The size of the axis.
        dim: usize,
    },
    /// A tensor refused, the memory of the job included.
    Tensor(TensorError),
    /// An input or an attribute the kernel refuses, with its reason.
    Invalid(String),
    /// A run of a subgraph of the node failed: the job fails with that failure (the budget, or the node of the
    /// subgraph that failed).
    Subgraph(Box<RunError>),
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KernelError::MissingInput { index } => write!(f, "required input {index} is missing"),
            KernelError::MissingOutput { index } => {
                write!(f, "required output {index} is not produced by the node")
            }
            KernelError::OutputShapeChanged { index } => {
                write!(f, "output {index} asked for again with another shape")
            }
            KernelError::MissingAttribute { name } => write!(f, "attribute '{name}' is missing"),
            KernelError::AttributeType { name, expected, actual } => write!(
                f,
                "attribute '{name}' is {} and the kernel reads {}",
                actual.name(),
                expected.name()
            ),
            KernelError::IndexOutOfRange { index, axis, dim } => {
                write!(f, "index {index} is outside axis {axis} of size {dim}")
            }
            KernelError::Tensor(e) => write!(f, "{e}"),
            KernelError::Invalid(reason) => f.write_str(reason),
            KernelError::Subgraph(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for KernelError {}

impl From<TensorError> for KernelError {
    fn from(e: TensorError) -> KernelError {
        KernelError::Tensor(e)
    }
}

/// The kernel of an operator: one version range of it for some element types.
pub trait OpKernel: Send + Sync {
    /// Computes the node's outputs from its inputs.
    ///
    /// # Errors
    ///
    /// [`KernelError`] with the reason; the job fails with it.
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError>;

    /// Reorders the constant weight of input `input` in the layout the kernel computes with, once when the model is
    /// prepared. Returns whether it kept the weight; the original's default keeps nothing.
    ///
    /// # Errors
    ///
    /// [`KernelError`] for a weight the kernel refuses.
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        let _ = (input, weight);
        Ok(false)
    }

    /// The bytes of the weights the kernel keeps after [`OpKernel::pre_pack`], which count in the memory of the
    /// prepared model; 0 for a kernel that kept none.
    fn packed_bytes(&self) -> usize {
        0
    }

    /// The buffers of the weights the kernel keeps after [`OpKernel::pre_pack`], read-only and where they lie, added to
    /// `out`: [`OpKernel::packed_bytes`] bytes in all, which the node locks in memory with the model's file.
    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        let _ = out;
    }

    /// The bytes [`OpKernel::pre_pack`] would keep for the constant weight of input `input`, with the math kernel that
    /// takes the most among those of every instruction set, whatever the CPU this runs on: the importer works out the
    /// bound of the prepared model's memory with it. `None` for an input the kernel does not pack.
    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        let _ = (input, weight);
        None
    }

    /// The math kernels the kernel computes with, by the names the math crate gives them: that of the floating-point
    /// products and that of the 8-bit products, each `None` for a family it does not use. A kernel that chooses one
    /// takes it from [`KernelInfo::cpu`], so that the prepared model, the bound of its memory and its kernels agree.
    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (None, None)
    }
}

/// What a kernel is built from: its node, the graph that holds it, its definition, the graph's constant tensors and
/// the CPU it runs on.
#[derive(Clone, Copy, Debug)]
pub struct KernelInfo<'a> {
    node: &'a Node,
    graph: &'a Graph,
    def: &'a KernelDef,
    /// The original's `constant_initialized_tensors_`: the value of each constant of the graph and its tensor, borrowed
    /// from whoever holds the constants (the prepared model, over the bytes of the model file or its own copies).
    constants: &'a [(u32, &'a Tensor<'a>)],
    cpu: CpuTarget,
}

impl<'a> KernelInfo<'a> {
    /// The information of `node` of `graph`, for the kernel of `def`, with no constant input, on the portable math
    /// kernels.
    #[must_use]
    pub fn new(node: &'a Node, graph: &'a Graph, def: &'a KernelDef) -> KernelInfo<'a> {
        KernelInfo { node, graph, def, constants: &[], cpu: CpuTarget::portable() }
    }

    /// The information for a kernel that runs on `cpu`.
    #[must_use]
    pub fn with_cpu(self, cpu: CpuTarget) -> KernelInfo<'a> {
        KernelInfo { cpu, ..self }
    }

    /// The math kernels of the CPU the kernel runs on, which choose the layout of the weights it packs (FR-081).
    #[must_use]
    pub fn cpu(&self) -> CpuTarget {
        self.cpu
    }

    /// The same information with the constant tensors of the graph, each by its value: the initializers the executor
    /// holds and a graph input cannot replace.
    #[must_use]
    pub fn with_constant_inputs(self, constants: &'a [(u32, &'a Tensor<'a>)]) -> KernelInfo<'a> {
        KernelInfo { constants, ..self }
    }

    /// The original's `TryGetConstantInput`: the tensor of input `index` when the node has that input and it is a
    /// constant of the graph, else `None`. A kernel reads it when it is built, to choose its routine or to prepare a
    /// weight.
    #[must_use]
    pub fn try_get_constant_input(&self, index: usize) -> Option<&'a Tensor<'a>> {
        let value = (*self.node.inputs.get(index)?)?;
        self.constants.iter().find(|(v, _)| *v == value).map(|(_, t)| *t)
    }

    /// The node.
    #[must_use]
    pub fn node(&self) -> &'a Node {
        self.node
    }

    /// The definition the kernel was registered with.
    #[must_use]
    pub fn def(&self) -> &'a KernelDef {
        self.def
    }

    /// Number of inputs of the node, missing optional ones included.
    #[must_use]
    pub fn input_count(&self) -> usize {
        self.node.inputs.len()
    }

    /// Number of outputs of the node, unused ones included.
    #[must_use]
    pub fn output_count(&self) -> usize {
        self.node.outputs.len()
    }

    /// The element type of input `index`, when it is there and its type is known.
    #[must_use]
    pub fn input_type(&self, index: usize) -> Option<DataType> {
        self.value_type(self.node.inputs.get(index).copied().flatten())
    }

    /// The element type of output `index`, when the node produces it and its type is known.
    #[must_use]
    pub fn output_type(&self, index: usize) -> Option<DataType> {
        self.value_type(self.node.outputs.get(index).copied().flatten())
    }

    /// The shape of input `index` as the graph declares it, when the node has that input and its shape is known (the
    /// original's `InputDefs()[index]->Shape()`).
    #[must_use]
    pub fn input_shape(&self, index: usize) -> Option<&'a SymbolicShape> {
        let value = (*self.node.inputs.get(index)?)?;
        self.graph.value(value)?.ty.as_ref()?.shape.as_ref()
    }

    fn value_type(&self, value: Option<u32>) -> Option<DataType> {
        self.graph.value(value?)?.ty.as_ref().map(|t| t.dtype)
    }

    /// The value of attribute `name`, if the node has it.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&'a AttrValue> {
        self.node.attribute(name).map(|a| &a.value)
    }

    /// Reads attribute `name` with `read`, which gives `None` for another type.
    fn read<T>(
        &self,
        name: &str,
        expected: AttrType,
        read: impl Fn(&'a AttrValue) -> Option<T>,
    ) -> Result<Option<T>, KernelError> {
        let Some(value) = self.attribute(name) else { return Ok(None) };
        read(value).map(Some).ok_or_else(|| KernelError::AttributeType {
            name: name.to_string(),
            expected,
            actual: AttrType::of(value),
        })
    }

    fn required<T>(&self, name: &str, value: Option<T>) -> Result<T, KernelError> {
        value.ok_or_else(|| KernelError::MissingAttribute { name: name.to_string() })
    }

    /// Integer attribute `name`.
    ///
    /// # Errors
    ///
    /// [`KernelError::MissingAttribute`] and [`KernelError::AttributeType`].
    pub fn attr_int(&self, name: &str) -> Result<i64, KernelError> {
        let value = self.read(name, AttrType::Int, as_int)?;
        self.required(name, value)
    }

    /// Integer attribute `name`, or `default` when the node does not have it.
    ///
    /// # Errors
    ///
    /// [`KernelError::AttributeType`].
    pub fn attr_int_or(&self, name: &str, default: i64) -> Result<i64, KernelError> {
        Ok(self.read(name, AttrType::Int, as_int)?.unwrap_or(default))
    }

    /// Float attribute `name`.
    ///
    /// # Errors
    ///
    /// [`KernelError::MissingAttribute`] and [`KernelError::AttributeType`].
    pub fn attr_float(&self, name: &str) -> Result<f32, KernelError> {
        let value = self.read(name, AttrType::Float, as_float)?;
        self.required(name, value)
    }

    /// Float attribute `name`, or `default` when the node does not have it.
    ///
    /// # Errors
    ///
    /// [`KernelError::AttributeType`].
    pub fn attr_float_or(&self, name: &str, default: f32) -> Result<f32, KernelError> {
        Ok(self.read(name, AttrType::Float, as_float)?.unwrap_or(default))
    }

    /// Integers attribute `name`.
    ///
    /// # Errors
    ///
    /// [`KernelError::MissingAttribute`] and [`KernelError::AttributeType`].
    pub fn attr_ints(&self, name: &str) -> Result<&'a [i64], KernelError> {
        let value = self.read(name, AttrType::Ints, as_ints)?;
        self.required(name, value)
    }

    /// Floats attribute `name`.
    ///
    /// # Errors
    ///
    /// [`KernelError::MissingAttribute`] and [`KernelError::AttributeType`].
    pub fn attr_floats(&self, name: &str) -> Result<&'a [f32], KernelError> {
        let value = self.read(name, AttrType::Floats, as_floats)?;
        self.required(name, value)
    }

    /// String attribute `name`, as bytes.
    ///
    /// # Errors
    ///
    /// [`KernelError::MissingAttribute`] and [`KernelError::AttributeType`].
    pub fn attr_string(&self, name: &str) -> Result<&'a [u8], KernelError> {
        let value = self.read(name, AttrType::String, as_string)?;
        self.required(name, value)
    }

    /// String attribute `name`, or `default` when the node does not have it.
    ///
    /// # Errors
    ///
    /// [`KernelError::AttributeType`].
    pub fn attr_string_or(&self, name: &str, default: &'a [u8]) -> Result<&'a [u8], KernelError> {
        Ok(self.read(name, AttrType::String, as_string)?.unwrap_or(default))
    }
}

fn as_int(value: &AttrValue) -> Option<i64> {
    match value {
        AttrValue::Int(v) => Some(*v),
        _ => None,
    }
}

fn as_float(value: &AttrValue) -> Option<f32> {
    match value {
        AttrValue::Float(v) => Some(*v),
        _ => None,
    }
}

fn as_ints(value: &AttrValue) -> Option<&[i64]> {
    match value {
        AttrValue::Ints(v) => Some(v),
        _ => None,
    }
}

fn as_floats(value: &AttrValue) -> Option<&[f32]> {
    match value {
        AttrValue::Floats(v) => Some(v),
        _ => None,
    }
}

fn as_string(value: &AttrValue) -> Option<&[u8]> {
    match value {
        AttrValue::String(v) => Some(v),
        _ => None,
    }
}

/// The split of a kernel's work over the inference threads of its job (FR-124). The server implements it over the
/// node's inference threads; [`Sequential`] runs everything on the calling thread. It is the trait of the math crate,
/// so a kernel hands the same threads to the math library, as the original's kernels hand their thread pool to theirs.
///
/// The crate shares nothing between threads outside its tests (FR-130), so a kernel splits its work into tasks that
/// each own their part: a stretch of the output borrowed apart from the others (`chunks_mut`), and the inputs read
/// through shared references. The tasks run at once on the job's threads and [`Parallel::run`] returns when every one
/// is done, so their borrows end there.
pub use teseladb_infer_math::parallel::Parallel;

/// The split of a job that has one thread: every task in turn, on the calling thread.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sequential;

impl Parallel for Sequential {
    fn degree_of_parallelism(&self) -> usize {
        1
    }

    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        for task in tasks {
            task();
        }
    }
}

/// The subgraphs of the node a kernel runs, as the executor of its job runs them (the original's
/// `SubgraphSessionState` with `utils::ExecuteSubgraph`): with the budget, the memory and the threads of the job that
/// holds them, and reading by name the values of the graphs around them.
pub trait Subgraphs {
    /// Runs the subgraph of attribute `attribute` of the node once, with `feeds` as its inputs in their order, and
    /// gives its outputs, reserved from `memory`; the caller gives them back.
    ///
    /// # Errors
    ///
    /// [`KernelError::Subgraph`] with the failure of the run, [`KernelError::MissingAttribute`] for a node without
    /// that subgraph, and [`KernelError::Invalid`] for feeds that do not match its inputs.
    fn run(
        &mut self,
        attribute: &str,
        feeds: &[&Tensor<'_>],
        memory: &mut JobMemory,
    ) -> Result<Vec<Tensor<'static>>, KernelError>;
}

/// The slot of an output of a node for one run: the element type it is planned with, `None` for an output the node
/// does not produce, and the tensor once the kernel asks for it.
#[derive(Clone, Debug, PartialEq)]
pub struct KernelOutput {
    dtype: Option<DataType>,
    tensor: Option<Tensor<'static>>,
}

impl KernelOutput {
    /// An output of `dtype`, not yet produced.
    #[must_use]
    pub fn new(dtype: DataType) -> KernelOutput {
        KernelOutput { dtype: Some(dtype), tensor: None }
    }

    /// An output the node does not produce.
    #[must_use]
    pub fn unused() -> KernelOutput {
        KernelOutput { dtype: None, tensor: None }
    }

    /// The element type, `None` for an unused output.
    #[must_use]
    pub fn dtype(&self) -> Option<DataType> {
        self.dtype
    }

    /// The tensor the kernel produced, if it asked for one.
    #[must_use]
    pub fn tensor(&self) -> Option<&Tensor<'static>> {
        self.tensor.as_ref()
    }

    /// Takes the tensor out of the slot.
    pub fn take(&mut self) -> Option<Tensor<'static>> {
        self.tensor.take()
    }
}

/// What one run of a kernel gets: the node, its inputs, its output slots, the memory of its job and the split of its
/// work over the job's threads.
pub struct KernelContext<'a> {
    node: &'a Node,
    inputs: &'a [Option<&'a Tensor<'a>>],
    outputs: &'a mut [KernelOutput],
    memory: &'a mut JobMemory,
    parallel: &'a dyn Parallel,
    /// The bytes of the second-level cache of the machine, as the program read them from its system; 0 when it gave
    /// none.
    l2_cache_size: usize,
    /// The subgraphs of the node, for a node that has them.
    subgraphs: Option<&'a mut dyn Subgraphs>,
}

impl fmt::Debug for KernelContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KernelContext")
            .field("node", &self.node.label())
            .field("inputs", &self.inputs.len())
            .field("outputs", &self.outputs.len())
            .field("memory", &self.memory)
            .field("threads", &self.parallel.degree_of_parallelism())
            .finish()
    }
}

impl<'a> KernelContext<'a> {
    /// The context of a run of `node`, with one input per input of the node (`None` for a missing one) and one slot
    /// per output.
    #[must_use]
    pub fn new(
        node: &'a Node,
        inputs: &'a [Option<&'a Tensor<'a>>],
        outputs: &'a mut [KernelOutput],
        memory: &'a mut JobMemory,
        parallel: &'a dyn Parallel,
    ) -> KernelContext<'a> {
        KernelContext { node, inputs, outputs, memory, parallel, l2_cache_size: 0, subgraphs: None }
    }

    /// The context with the subgraphs of the node, which the kernels of control flow run.
    #[must_use]
    pub fn with_subgraphs(mut self, subgraphs: &'a mut dyn Subgraphs) -> KernelContext<'a> {
        self.subgraphs = Some(subgraphs);
        self
    }

    /// Runs the subgraph of attribute `attribute` of the node with `feeds`, and gives its outputs, reserved from the
    /// memory of the job.
    ///
    /// # Errors
    ///
    /// Those of [`Subgraphs::run`], and [`KernelError::MissingAttribute`] when the context has no subgraphs.
    pub fn run_subgraph(
        &mut self,
        attribute: &str,
        feeds: &[&Tensor<'_>],
    ) -> Result<Vec<Tensor<'static>>, KernelError> {
        match self.subgraphs.as_deref_mut() {
            Some(subgraphs) => subgraphs.run(attribute, feeds, self.memory),
            None => Err(KernelError::MissingAttribute { name: attribute.to_string() }),
        }
    }

    /// Sets output `index` to `tensor`, reserved from the memory of the job, which the kernel computed whole (the
    /// original's control flow nodes give their subgraph's outputs this way). For an output the node does not produce
    /// the tensor is given back.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] for a tensor of another element type than the output's, or an output already set; the
    /// tensor is given back then.
    pub fn set_output(&mut self, index: usize, tensor: Tensor<'static>) -> Result<(), KernelError> {
        let Some(slot) = self.outputs.get_mut(index) else {
            tensor.release(self.memory);
            return Ok(());
        };
        let Some(dtype) = slot.dtype else {
            tensor.release(self.memory);
            return Ok(());
        };
        let refused = if slot.tensor.is_some() {
            Some(format!("output {index} set twice"))
        } else if dtype != tensor.dtype() {
            Some(format!(
                "output {index} is of type {dtype} and the node set a tensor of type {}",
                tensor.dtype()
            ))
        } else {
            None
        };
        if let Some(reason) = refused {
            tensor.release(self.memory);
            return Err(KernelError::Invalid(reason));
        }
        slot.tensor = Some(tensor);
        Ok(())
    }

    /// The context with the size in bytes of the machine's second-level cache, which the program reads from its
    /// system (sysfs on Linux, `hw.l2cachesize` on macOS) as the original's environment does; the kernels that size
    /// their blocks to it (MultiHeadAttention) read it, the crate reads no file.
    #[must_use]
    pub fn with_l2_cache_size(mut self, bytes: usize) -> KernelContext<'a> {
        self.l2_cache_size = bytes;
        self
    }

    /// The size in bytes of the machine's second-level cache the program gave, 0 when it gave none.
    #[must_use]
    pub fn l2_cache_size(&self) -> usize {
        self.l2_cache_size
    }

    /// The node.
    #[must_use]
    pub fn node(&self) -> &'a Node {
        self.node
    }

    /// The operator of the node.
    #[must_use]
    pub fn op_type(&self) -> &'a str {
        &self.node.op_type
    }

    /// The domain of the node's operator; empty for the standard one.
    #[must_use]
    pub fn domain(&self) -> &'a str {
        &self.node.domain
    }

    /// Number of inputs, missing optional ones included.
    #[must_use]
    pub fn input_count(&self) -> usize {
        self.inputs.len()
    }

    /// Number of outputs, unused ones included.
    #[must_use]
    pub fn output_count(&self) -> usize {
        self.outputs.len()
    }

    /// Input `index`, `None` when it is missing or past the last one.
    #[must_use]
    pub fn input(&self, index: usize) -> Option<&'a Tensor<'a>> {
        self.inputs.get(index).copied().flatten()
    }

    /// Input `index`, which the kernel needs.
    ///
    /// # Errors
    ///
    /// [`KernelError::MissingInput`].
    pub fn required_input(&self, index: usize) -> Result<&'a Tensor<'a>, KernelError> {
        self.input(index).ok_or(KernelError::MissingInput { index })
    }

    /// The element type of input `index`, when it is there.
    #[must_use]
    pub fn input_type(&self, index: usize) -> Option<DataType> {
        self.input(index).map(Tensor::dtype)
    }

    /// The element type output `index` is planned with, `None` when the node does not produce it.
    #[must_use]
    pub fn output_type(&self, index: usize) -> Option<DataType> {
        self.outputs.get(index).and_then(KernelOutput::dtype)
    }

    /// Output `index` with `shape`, its elements zero, reserved from the memory of the job the first time it is asked
    /// for. `None` for an output the node does not produce or one past the last.
    ///
    /// # Errors
    ///
    /// [`KernelError::OutputShapeChanged`] when it was asked for before with another shape, and
    /// [`KernelError::Tensor`] when it does not fit in the memory of the job; nothing is reserved then.
    pub fn output(
        &mut self,
        index: usize,
        shape: TensorShape,
    ) -> Result<Option<&mut Tensor<'static>>, KernelError> {
        let Some(slot) = self.outputs.get_mut(index) else { return Ok(None) };
        let Some(dtype) = slot.dtype else { return Ok(None) };
        if let Some(tensor) = &slot.tensor
            && *tensor.shape() != shape
        {
            return Err(KernelError::OutputShapeChanged { index });
        }
        if slot.tensor.is_none() {
            slot.tensor = Some(Tensor::zeroed(dtype, shape, self.memory)?);
        }
        Ok(slot.tensor.as_mut())
    }

    /// Output `index` with `shape`, which the kernel needs.
    ///
    /// # Errors
    ///
    /// [`KernelError::MissingOutput`] when the node does not produce it, and those of [`KernelContext::output`].
    pub fn required_output(
        &mut self,
        index: usize,
        shape: TensorShape,
    ) -> Result<&mut Tensor<'static>, KernelError> {
        self.output(index, shape)?.ok_or(KernelError::MissingOutput { index })
    }

    /// The memory of the job, for the kernel's temporary buffers.
    pub fn memory(&mut self) -> &mut JobMemory {
        self.memory
    }

    /// The split of the work over the job's threads.
    #[must_use]
    pub fn parallel(&self) -> &'a dyn Parallel {
        self.parallel
    }
}
