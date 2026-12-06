// Origin: 87e3649380782bd67edfcb5c8e1a58e96f2c541a18cc1c4400a4b8160c199072
// Origin: 497713a73793ab273afd8e0c71411458345f14feaab067b14fa02121d3a209d8
// Origin: 393bbca1848c8d132204ecdf2193f769a7e727f6936938379fbaf1b35d76c269
// Origin: bb0be0035c48729d68718c090f19ea8557c31acc2b3fb3f7e4b3623306a0164a
// Origin: fe38c97116f1f2c6d9868649a094b029ded299dbf2aa423eaf6c4cb791cb189c
//! The constant weights of a model being prepared and their packing (026 FR-121), from the original's packed weights,
//! their container and the packing of constant weights its session state does.
//!
//! Each tensor of the table of the model file, and each one the adjustment to the CPU added after it, is a constant
//! that the kernels read by its index. A constant counts its uses: every node input it feeds, in the graph that holds
//! it or in a subgraph that reads it by name, and every graph output it is. Before the first run each kernel is
//! offered, input by input, the constants it reads ([`crate::exec::kernel::OpKernel::pre_pack`]); one it keeps in its
//! own layout drops a use, and a constant left with no use is released: its pages of the file can go, or its copy is
//! freed. A constant nothing reads after the adjustment is released at once.
//!
//! The original keeps the packed buffers in a container that sessions may share, keyed by a hash of their bytes. Here
//! the node prepares a model once per process and every inference thread shares it (D-236), so each kernel owns what it
//! packed, as the original's kernels that mark their packed weights as their own, and there is no container.
//!
//! To work out the bound of the memory at import, the same pass asks each kernel the bytes its packing would take with
//! the instruction set that takes the most ([`crate::exec::kernel::OpKernel::pre_pack_bound`]) instead of packing.

use crate::exec::kernel::{KernelError, OpKernel};
use crate::model::{Graph, Weight};
use crate::tensor::{DataType, Element, JobMemory, Tensor, TensorError, TensorShape};

/// What a pass over the kernels does with the constants they read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PackPass {
    /// Each kernel packs them for the CPU of the node.
    Pack,
    /// Each kernel gives the bytes its packing takes with the instruction set that takes the most.
    Bound,
}

/// A kernel that refuses a constant it packs: the node, the input and why.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PackFailure {
    pub(crate) node: String,
    pub(crate) input: usize,
    pub(crate) error: KernelError,
}

/// The kernels of a graph and of the subgraphs of each of its nodes, in the order of the nodes.
pub(crate) struct GraphKernels {
    pub(crate) kernels: Vec<Box<dyn OpKernel>>,
    pub(crate) subgraphs: Vec<Vec<GraphKernels>>,
}

impl GraphKernels {
    /// Number of kernels, those of the subgraphs included.
    pub(crate) fn count(&self) -> usize {
        self.kernels.len() + self.subgraphs.iter().flatten().map(GraphKernels::count).sum::<usize>()
    }

    /// The bytes every kernel keeps after packing.
    pub(crate) fn packed_bytes(&self) -> usize {
        let own: usize = self.kernels.iter().map(|k| k.packed_bytes()).sum();
        own + self.subgraphs.iter().flatten().map(GraphKernels::packed_bytes).sum::<usize>()
    }

    /// The buffers every kernel keeps after packing, added to `out`.
    pub(crate) fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        for kernel in &self.kernels {
            kernel.packed_buffers(out);
        }
        for sub in self.subgraphs.iter().flatten() {
            sub.packed_buffers(out);
        }
    }
}

/// The tensor of the table that value `value` of the innermost graph of `scopes` reads, if it reads a constant: a
/// weight of that graph, or a value it reads by name from the graphs around it that is a weight there. A graph input
/// and a value a node computes read no constant.
pub(crate) fn constant_of(scopes: &[&Graph], value: u32) -> Option<u32> {
    let (graph, outer) = scopes.split_last()?;
    if let Some(init) = graph.initializers.iter().find(|i| i.value == value) {
        return Some(init.tensor);
    }
    let computed = graph.nodes.iter().any(|n| n.outputs.contains(&Some(value)));
    if computed || graph.inputs.contains(&value) {
        return None;
    }
    let name = &graph.value(value)?.name;
    let outer_value = outer.last()?.value_id(name)?;
    constant_of(outer, outer_value)
}

/// The constants of a model being prepared, by their index in the table, with their uses.
pub(crate) struct Constants<'w> {
    tensors: Vec<Option<Tensor<'w>>>,
    uses: Vec<usize>,
    file_len: usize,
    released: Vec<u32>,
    prepacks: usize,
    bound: usize,
    memory: JobMemory,
}

impl<'w> Constants<'w> {
    /// The tensors of the table of the file followed by those the adjustment to the CPU added, with the uses the
    /// nodes and outputs of `graph` and its subgraphs make of them. A tensor of the file is borrowed when its bytes
    /// are aligned to its element and copied otherwise; one nothing reads is released at once.
    pub(crate) fn new(
        weights: &'w [Weight<'w>],
        added: Vec<Tensor<'static>>,
        graph: &Graph,
        memory: JobMemory,
    ) -> Result<Constants<'w>, (u32, TensorError)> {
        let file_len = weights.len();
        let mut uses = vec![0; file_len + added.len()];
        count_uses(&mut Vec::new(), graph, &mut uses);
        let mut constants = Constants {
            tensors: Vec::with_capacity(uses.len()),
            uses,
            file_len,
            released: Vec::new(),
            prepacks: 0,
            bound: 0,
            memory,
        };
        for (index, w) in weights.iter().enumerate() {
            let tensor = if constants.uses[index] == 0 {
                constants.released.push(table_index(index));
                None
            } else {
                Some(file_tensor(w, &mut constants.memory).map_err(|e| (table_index(index), e))?)
            };
            constants.tensors.push(tensor);
        }
        for (offset, tensor) in added.into_iter().enumerate() {
            let kept = constants.uses[file_len + offset] > 0;
            if !kept {
                constants.memory.release(tensor.size_in_bytes());
            }
            constants.tensors.push(kept.then_some(tensor));
        }
        Ok(constants)
    }

    /// The constant of index `index`, while something reads it.
    pub(crate) fn get(&self, index: u32) -> Option<&Tensor<'w>> {
        self.tensors.get(index as usize)?.as_ref()
    }

    /// The tensors of the file nothing reads any more, by index.
    pub(crate) fn released(&self) -> Vec<u32> {
        let mut released = self.released.clone();
        released.sort_unstable();
        released
    }

    /// The bytes of the constants still read.
    pub(crate) fn kept_bytes(&self) -> usize {
        self.tensors.iter().flatten().map(Tensor::size_in_bytes).sum()
    }

    /// The bytes the packings would take, after a [`PackPass::Bound`].
    pub(crate) fn bound_bytes(&self) -> usize {
        self.bound
    }

    /// Every constant within its tensor table and the parts of it no kernel needs.
    pub(crate) fn into_tensors(self) -> (Vec<Option<Tensor<'w>>>, usize, Vec<u32>) {
        let released = self.released();
        (self.tensors, self.prepacks, released)
    }

    /// Offers each kernel of `graph` (and of its subgraphs) the constants its node reads, in the order of the nodes
    /// and of their inputs, as the original's session state does, and releases those every reader packed.
    pub(crate) fn pack<'g>(
        &mut self,
        scopes: &mut Vec<&'g Graph>,
        graph: &'g Graph,
        kernels: &mut GraphKernels,
        pass: PackPass,
    ) -> Result<(), PackFailure> {
        scopes.push(graph);
        for (index, node) in graph.nodes.iter().enumerate() {
            let kernel = &mut kernels.kernels[index];
            for (input, value) in node.inputs.iter().enumerate() {
                let Some(tensor) = value.and_then(|v| constant_of(scopes, v)) else { continue };
                let Some(weight) = self.get(tensor) else { continue };
                let packed = match pass {
                    PackPass::Pack => kernel.pre_pack(input, weight).map_err(|error| {
                        PackFailure { node: node.label().to_string(), input, error }
                    })?,
                    PackPass::Bound => match kernel.pre_pack_bound(input, weight) {
                        Some(bytes) => {
                            self.bound = self.bound.saturating_add(bytes);
                            true
                        }
                        None => false,
                    },
                };
                if packed {
                    self.prepacks += 1;
                    self.drop_use(tensor);
                }
            }
            for (sub, sub_kernels) in node.subgraphs().zip(&mut kernels.subgraphs[index]) {
                self.pack(scopes, sub, sub_kernels, pass)?;
            }
        }
        scopes.pop();
        Ok(())
    }

    /// One use of constant `index` fewer; the last one releases it.
    fn drop_use(&mut self, index: u32) {
        let i = index as usize;
        self.uses[i] = self.uses[i].saturating_sub(1);
        if self.uses[i] > 0 {
            return;
        }
        if let Some(tensor) = self.tensors[i].take() {
            if tensor.owns_buffer() {
                self.memory.release(tensor.size_in_bytes());
            }
            if i < self.file_len {
                self.released.push(index);
            }
        }
    }
}

/// The index of a tensor of the table; the table holds fewer than `u32::MAX` tensors, as the graph section reads it.
fn table_index(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// Counts the uses of each constant by the nodes and the outputs of `graph` and of its subgraphs.
fn count_uses<'g>(scopes: &mut Vec<&'g Graph>, graph: &'g Graph, uses: &mut [usize]) {
    scopes.push(graph);
    let mut add = |scopes: &[&Graph], value: u32| {
        if let Some(t) = constant_of(scopes, value)
            && let Some(u) = uses.get_mut(t as usize)
        {
            *u += 1;
        }
    };
    for node in &graph.nodes {
        for value in node.inputs.iter().flatten() {
            add(scopes, *value);
        }
    }
    for value in &graph.outputs {
        add(scopes, *value);
    }
    for node in &graph.nodes {
        for sub in node.subgraphs() {
            count_uses(scopes, sub, uses);
        }
    }
    scopes.pop();
}

/// A tensor of the file over its bytes, or a copy of them reserved from `memory` when they are not aligned to its
/// element.
fn file_tensor<'w>(
    weight: &'w Weight<'w>,
    memory: &mut JobMemory,
) -> Result<Tensor<'w>, TensorError> {
    let shape = TensorShape::new(&weight.dims)?;
    match Tensor::borrowed(weight.dtype, shape, &weight.data) {
        Err(TensorError::Misaligned { .. }) => copy_of(weight.dtype, shape, &weight.data, memory),
        other => other,
    }
}

/// A tensor of `dtype` and `shape` with the elements written little-endian in `bytes`, reserved from `memory`.
pub(crate) fn copy_of(
    dtype: DataType,
    shape: TensorShape,
    bytes: &[u8],
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, TensorError> {
    // The size of an element comes in as a value: the elements are read one by one, whatever their type.
    fn read<T: Element>(
        shape: TensorShape,
        bytes: &[u8],
        size: usize,
        memory: &mut JobMemory,
    ) -> Result<Tensor<'static>, TensorError> {
        let values = bytes.chunks_exact(size).map(T::read_le).collect();
        Tensor::from_vec::<T>(shape, values, memory)
    }
    let size = dtype.size();
    match dtype {
        DataType::Bool => read::<bool>(shape, bytes, size, memory),
        DataType::I8 => read::<i8>(shape, bytes, size, memory),
        DataType::U8 => read::<u8>(shape, bytes, size, memory),
        DataType::I16 => read::<i16>(shape, bytes, size, memory),
        DataType::U16 => read::<u16>(shape, bytes, size, memory),
        DataType::I32 => read::<i32>(shape, bytes, size, memory),
        DataType::U32 => read::<u32>(shape, bytes, size, memory),
        DataType::I64 => read::<i64>(shape, bytes, size, memory),
        DataType::U64 => read::<u64>(shape, bytes, size, memory),
        DataType::F32 => read::<f32>(shape, bytes, size, memory),
        DataType::F64 => read::<f64>(shape, bytes, size, memory),
    }
}
