// Origin: fe38c97116f1f2c6d9868649a094b029ded299dbf2aa423eaf6c4cb791cb189c
// Origin: 0a8fa381af0f1c084f75dda21de84cf1c090223544405a076d73cc3fae8aa540
// Origin: 6777965c1ad793a325a28b4ff8c0d8a7ca35810febf6297ac90cac6ce64cf510
// Origin: e4587ed803090c8715bfe23d78b806430fb1ad04301807348f7cf9f3a0a59265
//! The preparation of a loaded model (026 FR-081, FR-121, `contracts/graph-runtime.md`, «Carga y preparación en el
//! nodo»), from the original's session state and its utilities: what the node does once per process with a model the
//! load check passed, in the pool of blocking calls, before it announces the model.
//!
//! 1. The adjustment to the CPU ([`super::cpu_adjust`]): on x86_64 where the 8-bit products saturate, their `i8`
//!    weights turn into `u8` where the registry has a kernel for the converted node.
//! 2. The kernels: each node of the graph and of its subgraphs gets the kernel the registry has for it, built for the
//!    math kernels of the CPU ([`crate::exec::kernel::KernelInfo::cpu`]) and seeing the constants its node reads
//!    ([`crate::exec::kernel::KernelInfo::try_get_constant_input`]), borrowed from the constants of step 1. A node
//!    without one, or whose kernel refuses a constant (an integer divisor of 0), refuses the model.
//! 3. The packing ([`super::prepack`]): each kernel keeps the constant weights it reads in the layout of its math
//!    kernel, once, and a weight every reader packed is released.
//! 4. The memory: the constants still read, those of the file and the copies, plus what the kernels keep. A model
//!    that takes more than the bound its descriptor declares is refused.
//!
//! The order of execution and the plan of memory of each run are not part of it (T274). The prepared model
//! ([`PreparedModel`]) has no interior mutability: every inference thread reads it through shared references, and a
//! kernel computes through `&self`.

use std::fmt;

use super::cpu_adjust::{CpuTarget, turn_i8_weights_into_u8};
use super::prepack::{Constants, GraphKernels, PackFailure, PackPass, constant_of};
use crate::exec::kernel::{KernelError, OpKernel};
use crate::exec::registry::{KernelLookupError, KernelRegistry};
use crate::model::{Graph, Model, Weight};
use crate::tensor::{JobMemory, Tensor, TensorError};

/// Why a model cannot be prepared.
#[derive(Clone, Debug, PartialEq)]
pub enum PrepareError {
    /// A node without a kernel.
    Kernel(KernelLookupError),
    /// A kernel that refuses its node.
    Create {
        /// The node.
        node: String,
        /// Why.
        error: KernelError,
    },
    /// A kernel that refuses a weight it packs.
    PrePack {
        /// The node.
        node: String,
        /// The input of the weight.
        input: usize,
        /// Why.
        error: KernelError,
    },
    /// A weight the model cannot hold.
    Weight {
        /// The tensor's index in the table.
        index: u32,
        /// Why.
        error: TensorError,
    },
    /// The prepared model takes more memory than its bound.
    OverBound {
        /// The bound the descriptor declares.
        bound: usize,
        /// What the prepared model takes.
        needed: usize,
    },
}

impl fmt::Display for PrepareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrepareError::Kernel(e) => write!(f, "{e}"),
            PrepareError::Create { node, error } => write!(f, "node '{node}': {error}"),
            PrepareError::PrePack { node, input, error } => {
                write!(f, "node '{node}': the weight of input {input} cannot be packed: {error}")
            }
            PrepareError::Weight { index, error } => {
                write!(f, "tensor {index} of the table: {error}")
            }
            PrepareError::OverBound { bound, needed } => write!(
                f,
                "the prepared model takes {needed} bytes and its descriptor bounds it to {bound}"
            ),
        }
    }
}

impl std::error::Error for PrepareError {}

impl From<PackFailure> for PrepareError {
    fn from(f: PackFailure) -> PrepareError {
        PrepareError::PrePack { node: f.node, input: f.input, error: f.error }
    }
}

/// The kernels of a prepared graph and of the subgraphs of its nodes.
pub struct PreparedGraph {
    kernels: GraphKernels,
}

impl PreparedGraph {
    /// The prepared graph as a [`PreparedGraphRef`], the form its subgraphs have.
    #[must_use]
    pub fn view(&self) -> PreparedGraphRef<'_> {
        PreparedGraphRef { kernels: &self.kernels }
    }

    /// The kernel of node `index`.
    #[must_use]
    pub fn kernel(&self, index: usize) -> Option<&dyn OpKernel> {
        self.kernels.kernels.get(index).map(AsRef::as_ref)
    }

    /// The prepared subgraphs of node `index`, in the order of its attributes.
    pub fn subgraphs(&self, index: usize) -> impl Iterator<Item = PreparedGraphRef<'_>> {
        self.kernels
            .subgraphs
            .get(index)
            .into_iter()
            .flatten()
            .map(|kernels| PreparedGraphRef { kernels })
    }
}

/// A prepared subgraph.
#[derive(Clone, Copy)]
pub struct PreparedGraphRef<'a> {
    kernels: &'a GraphKernels,
}

impl fmt::Debug for PreparedGraphRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedGraphRef").field("kernels", &self.kernels.count()).finish()
    }
}

impl<'a> PreparedGraphRef<'a> {
    /// The kernel of node `index`.
    #[must_use]
    pub fn kernel(&self, index: usize) -> Option<&'a dyn OpKernel> {
        self.kernels.kernels.get(index).map(AsRef::as_ref)
    }

    /// The kernel of node `index` of the graph this one was prepared for, which has one kernel per node: the executor
    /// takes `index` from that graph's nodes, as it takes the node itself.
    pub(crate) fn node_kernel(&self, index: usize) -> &'a dyn OpKernel {
        self.kernels.kernels[index].as_ref()
    }

    /// The prepared subgraphs of node `index`, in the order of its attributes.
    pub fn subgraphs(&self, index: usize) -> impl Iterator<Item = PreparedGraphRef<'a>> {
        self.kernels
            .subgraphs
            .get(index)
            .into_iter()
            .flatten()
            .map(|kernels| PreparedGraphRef { kernels })
    }
}

/// A model prepared for the CPU of the node: its graph after the adjustment to the CPU, a kernel per node with the
/// weights it packed, and the constants still read. It borrows the pages of the model file (`'w`), which the node
/// keeps in memory while the model is loaded.
pub struct PreparedModel<'w> {
    model: Model,
    cpu: CpuTarget,
    graph: PreparedGraph,
    constants: Vec<Option<Tensor<'w>>>,
    prepacks: usize,
    released: Vec<u32>,
    memory: usize,
}

impl fmt::Debug for PreparedModel<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedModel")
            .field("graph", &self.model.graph.name)
            .field("cpu", &self.cpu)
            .field("kernels", &self.graph.kernels.count())
            .field("memory", &self.memory)
            .finish_non_exhaustive()
    }
}

impl<'w> PreparedModel<'w> {
    /// The model, after the adjustment to the CPU.
    #[must_use]
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// The main graph, after the adjustment to the CPU.
    #[must_use]
    pub fn graph(&self) -> &Graph {
        &self.model.graph
    }

    /// The CPU the model is prepared for.
    #[must_use]
    pub fn cpu(&self) -> CpuTarget {
        self.cpu
    }

    /// The kernels of the main graph and of its subgraphs.
    #[must_use]
    pub fn prepared_graph(&self) -> &PreparedGraph {
        &self.graph
    }

    /// The kernel of node `index` of the main graph.
    #[must_use]
    pub fn kernel(&self, index: usize) -> Option<&dyn OpKernel> {
        self.graph.kernel(index)
    }

    /// Number of kernels, one per node of the graph and of its subgraphs.
    #[must_use]
    pub fn kernel_count(&self) -> usize {
        self.graph.kernels.count()
    }

    /// The constant that value `value` of the main graph reads, while a kernel still reads it; `None` for a value
    /// that is not a weight and for a weight every reader packed.
    #[must_use]
    pub fn constant(&self, value: u32) -> Option<&Tensor<'w>> {
        let tensor = constant_of(&[&self.model.graph], value)?;
        self.constant_at(tensor)
    }

    /// The constant of index `tensor` of the table, while a kernel still reads it.
    #[must_use]
    pub fn constant_at(&self, tensor: u32) -> Option<&Tensor<'w>> {
        self.constants.get(tensor as usize)?.as_ref()
    }

    /// Number of weights a kernel packed, one per kernel and input.
    #[must_use]
    pub fn prepack_count(&self) -> usize {
        self.prepacks
    }

    /// The tensors of the table of the model file that no kernel reads, by index: the node may let their pages go.
    #[must_use]
    pub fn released_weights(&self) -> &[u32] {
        &self.released
    }

    /// The bytes the prepared model takes: the constants still read and what the kernels keep (FR-121).
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.memory
    }

    /// The memory of the prepared model outside the model file, read-only: the weights the kernels packed and the
    /// constants copied from the file (not aligned, or adjusted to the CPU). With the constants still borrowed from
    /// the file, they are [`PreparedModel::memory_bytes`]; the node locks them in memory as it locks the file's pages.
    #[must_use]
    pub fn heap_buffers(&self) -> Vec<&[u8]> {
        let mut out: Vec<&[u8]> =
            self.constants.iter().flatten().filter_map(Tensor::owned_bytes).collect();
        self.graph.kernels.packed_buffers(&mut out);
        out.retain(|b| !b.is_empty());
        out
    }
}

/// Builds the kernel of each node of `graph` and of its subgraphs for `cpu`. Each kernel sees, while it is built, the
/// constants its node reads ([`crate::exec::kernel::KernelInfo::try_get_constant_input`]): those of its graph and
/// those of the graphs around it that it reads by name, borrowed from `constants` (the original's session state hands
/// its kernels the constant initializers of their graph, augmented with those of the outer scopes in a subgraph).
pub(crate) fn build_kernels<'g>(
    scopes: &mut Vec<&'g Graph>,
    graph: &'g Graph,
    constants: &Constants<'_>,
    registry: &KernelRegistry,
    cpu: CpuTarget,
) -> Result<GraphKernels, PrepareError> {
    scopes.push(graph);
    let mut kernels = Vec::with_capacity(graph.nodes.len());
    let mut subgraphs = Vec::with_capacity(graph.nodes.len());
    for node in &graph.nodes {
        let info = registry.find(graph, node).map_err(PrepareError::Kernel)?;
        let read: Vec<(u32, &Tensor<'_>)> = node
            .inputs
            .iter()
            .flatten()
            .filter_map(|&v| Some((v, constants.get(constant_of(scopes, v)?)?)))
            .collect();
        let kernel = info
            .create_for_with_constants(node, graph, cpu, &read)
            .map_err(|error| PrepareError::Create { node: node.label().to_string(), error })?;
        kernels.push(kernel);
        let subs = node
            .subgraphs()
            .map(|sub| build_kernels(scopes, sub, constants, registry, cpu))
            .collect::<Result<Vec<_>, _>>()?;
        subgraphs.push(subs);
    }
    scopes.pop();
    Ok(GraphKernels { kernels, subgraphs })
}

/// The constants of `model` once adjusted to a CPU that turns the `i8` weights that saturate into `u8` (`converts`)
/// or not, where `registry` has a kernel for the converted node, with their uses.
pub(crate) fn adjusted_constants<'w>(
    model: &mut Model,
    weights: &'w [Weight<'w>],
    converts: bool,
    registry: &KernelRegistry,
) -> Result<Constants<'w>, PrepareError> {
    let weight_error = |(index, error)| PrepareError::Weight { index, error };
    // The copies are as large as the weights of the file they replace, which the load check bounded; the bound of the
    // model is checked on the whole once the kernels packed.
    let mut memory = JobMemory::new(usize::MAX);
    let added = turn_i8_weights_into_u8(&mut model.graph, weights, converts, registry, &mut memory)
        .map_err(weight_error)?;
    Constants::new(weights, added, &model.graph, memory).map_err(weight_error)
}

/// Prepares `model`, which the load check passed with its table of tensors `weights`, for the math kernels of `cpu`
/// with the kernels of `registry`, and checks that it takes no more than `bound` bytes.
///
/// # Errors
///
/// [`PrepareError::Kernel`] for a node without a kernel, [`PrepareError::Create`] and [`PrepareError::PrePack`] for a
/// node or a weight its kernel refuses, [`PrepareError::Weight`] for a weight that cannot be held, and
/// [`PrepareError::OverBound`] for a model over its bound.
pub fn prepare<'w>(
    mut model: Model,
    weights: &'w [Weight<'w>],
    registry: &KernelRegistry,
    cpu: CpuTarget,
    bound: usize,
) -> Result<PreparedModel<'w>, PrepareError> {
    let mut constants =
        adjusted_constants(&mut model, weights, cpu.converts_i8_weights(), registry)?;
    let mut kernels = build_kernels(&mut Vec::new(), &model.graph, &constants, registry, cpu)?;
    constants.pack(&mut Vec::new(), &model.graph, &mut kernels, PackPass::Pack)?;
    let needed = constants.kept_bytes().saturating_add(kernels.packed_bytes());
    if needed > bound {
        return Err(PrepareError::OverBound { bound, needed });
    }
    let (constants, prepacks, released) = constants.into_tensors();
    Ok(PreparedModel {
        model,
        cpu,
        graph: PreparedGraph { kernels },
        constants,
        prepacks,
        released,
        memory: needed,
    })
}
