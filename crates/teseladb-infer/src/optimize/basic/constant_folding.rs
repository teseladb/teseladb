// Origin: 628f7eba6072aa7bdf2078ac5fce1cbf579e1feb5282419b35534d675efd677c
// Origin: 83bdeee788c18f5ad1e709881822fae2dfb9537a7cf66ccef4f6ac6ee5712726
// Origin: 1c772de63201004716ef8b3970dd580de5626cbb809f27f09fb15df144c81106
//! Constant folding (026 FR-126), from the original's `ConstantFolding` and the execution frame it runs a node in.
//!
//! The transformer walks the nodes in topological order, first into their subgraphs. A node whose inputs are all
//! constant weights (of this graph or of the graphs around it, none of them excluded), whose operator is
//! deterministic and that holds no subgraph runs on its kernel, and each of its outputs becomes a weight named after
//! the output; the node goes away, and so do the nodes above it whose outputs nothing else reads. A Shape node whose
//! input has a fixed shape becomes the weight of that shape, sliced by `start` and `end`, whatever its input holds. An
//! `If` whose condition is a constant is replaced by the nodes of its branch ([`super::inline_if`]).
//!
//! The kernels come from the caller through [`FoldKernels`]: the operator registry of the kernels crate, which depends
//! on this one. Its kernel is built with the tensors of its constant inputs, as the original's optimizer execution
//! frame builds it with the constant initializers. A node with no kernel, whose kernel refuses to be built or whose
//! kernel fails, stays as it is. Before a node runs, the bytes of its
//! outputs are worked out from the types inference gave them (for ConstantOfShape, from its shape weight); a node whose
//! outputs would take more than the limit, or whose size is unknown, is not run, and the run reserves its outputs from a
//! memory of the job bounded by that limit, so nothing over it is ever allocated. With `skip_dequantize_linear`, a
//! DequantizeLinear is folded only with the node after it and the QuantizeLinear after that, as the unit they form.
//!
//! Once a node of the graph is folded, each node after it that holds no subgraph is inferred again before it is looked
//! at, alone with its values and constant inputs, as the original's `UpdateShapeInference`: a folded input may fix the
//! shapes of its outputs, and so let a Shape after it fold in the same pass.
//!
//! With the node budget of the job that folds ([`ConstantFolding::with_budget`], the executor's budget of FR-122),
//! each node folded, run on its kernel or a Shape replaced, counts against it. When the budget runs out the transformer
//! stops with the reason; every fold before it is whole, so the graph it leaves is valid.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::inline_if::inline_if_subgraph;
use crate::exec::budget::Budget;
use crate::exec::kernel::{KernelContext, KernelOutput, OpKernel, Sequential};
use crate::exec::registry::KernelRegistry;
use crate::model::{AttrValue, Graph, Node, TensorValue, Value, ValueType, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_operation_deterministic, weight_i64s};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::shape::infer::infer_graph;
use crate::tensor::{DataType, Dim, Element, JobMemory, SymbolicShape, Tensor, TensorShape};

/// The kernels constant folding runs nodes with, which its caller gives.
pub trait FoldKernels {
    /// The kernel of `node`, whose values are those of `graph`, built with `constants`, the tensors of its constant
    /// inputs by value of `graph` (borrowed views), as the original's optimizer execution frame builds it with its
    /// constant initializers; `None` when there is none or it refuses to be built.
    fn kernel(
        &self,
        graph: &Graph,
        node: &Node,
        constants: &[(u32, &Tensor<'_>)],
    ) -> Option<Box<dyn OpKernel>>;
}

impl FoldKernels for KernelRegistry {
    fn kernel(
        &self,
        graph: &Graph,
        node: &Node,
        constants: &[(u32, &Tensor<'_>)],
    ) -> Option<Box<dyn OpKernel>> {
        self.find(graph, node).ok()?.create_with_constants(node, graph, constants).ok()
    }
}

/// The bytes the outputs of one folded node may take by default: 1 GiB, as the original's.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1 << 30;

/// The name of the transformer, in its errors.
const NAME: &str = "ConstantFolding";
const SHAPE: &str = "Shape";
const IF: &str = "If";
const UNIQUE: &str = "Unique";
const IDENTITY: &str = "Identity";
const CONSTANT_OF_SHAPE: &str = "ConstantOfShape";
const DEQUANTIZE_LINEAR: &str = "DequantizeLinear";
const QUANTIZE_LINEAR: &str = "QuantizeLinear";

/// The transformer that folds constants.
pub struct ConstantFolding<'k> {
    kernels: &'k dyn FoldKernels,
    skip_dequantize_linear: bool,
    max_output_bytes: usize,
    excluded_initializers: BTreeSet<String>,
    budget: Option<&'k RefCell<Budget<'k>>>,
}

impl<'k> ConstantFolding<'k> {
    /// With the node budget of the job that folds: each folded node counts against it.
    #[must_use]
    pub fn with_budget(self, budget: &'k RefCell<Budget<'k>>) -> ConstantFolding<'k> {
        ConstantFolding { budget: Some(budget), ..self }
    }

    /// Constant folding with `kernels`; with `skip_dequantize_linear`, a DequantizeLinear is folded only within its
    /// whole unit of dequantize, node and quantize.
    #[must_use]
    pub fn new(kernels: &'k dyn FoldKernels, skip_dequantize_linear: bool) -> ConstantFolding<'k> {
        ConstantFolding {
            kernels,
            skip_dequantize_linear,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            excluded_initializers: BTreeSet::new(),
            budget: None,
        }
    }

    /// With another limit of the bytes of the outputs of one folded node; 0 for none.
    #[must_use]
    pub fn with_max_output_bytes(mut self, bytes: usize) -> ConstantFolding<'k> {
        self.max_output_bytes = bytes;
        self
    }

    /// With weights that are never taken as constants.
    #[must_use]
    pub fn with_excluded_initializers(mut self, names: &[&str]) -> ConstantFolding<'k> {
        self.excluded_initializers = names.iter().map(|n| (*n).to_string()).collect();
        self
    }

    /// The tensors of the constant weights node `index` reads, by input; `None` when one input is not one.
    fn constant_inputs(&self, graph: &Editor, index: usize) -> Option<Vec<Option<u32>>> {
        let node = graph.node(index)?;
        if !graph.input_edges(index).is_empty() {
            return None;
        }
        node.inputs
            .iter()
            .map(|&v| match v {
                None => Some(None),
                Some(v) => {
                    let name = graph.value_name(v);
                    if self.excluded_initializers.contains(name) {
                        return None;
                    }
                    graph.constant_initializer(name, true).map(Some)
                }
            })
            .collect()
    }

    /// Whether node `index` is of a kind that can be folded once its inputs are constants: deterministic and
    /// without subgraphs.
    fn can_fold(graph: &Editor, index: usize) -> bool {
        graph.node(index).is_some_and(|n| {
            is_operation_deterministic(&n.domain, &n.op_type) && n.subgraphs().next().is_none()
        })
    }

    /// Whether a DequantizeLinear at `index` can be folded with the unit it opens: it feeds one node of one input and
    /// one output, which feeds one QuantizeLinear, none of them writing a graph output.
    fn can_fold_qdq_node_unit(&self, graph: &Editor, index: usize) -> bool {
        let single = |i: usize| {
            let edges = graph.output_edges(i);
            (edges.len() == 1 && !graph.node_produces_graph_output(i)).then(|| edges[0].dst)
        };
        let Some((x, node_x)) = single(index).and_then(|x| Some((x, graph.node(x)?))) else {
            return false;
        };
        if node_x.inputs.len() != 1 || node_x.outputs.len() != 1 {
            return false;
        }
        let Some(q) = single(x) else { return false };
        graph.node(q).is_some_and(|n| n.op_type == QUANTIZE_LINEAR)
            && Self::can_fold(graph, x)
            && Self::can_fold(graph, q)
    }

    /// Whether the outputs of node `index` fit in the limit, as worked out before it runs.
    fn fits(&self, graph: &Editor, weights: &[Weight<'_>], index: usize) -> bool {
        if self.max_output_bytes == 0 {
            return true;
        }
        estimate_output_bytes(graph, weights, index).is_some_and(|b| b <= self.max_output_bytes)
    }

    /// Runs node `index` on its kernel and replaces it by weights of its outputs; whether it did.
    fn fold_node(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        index: usize,
        tensors: &[Option<u32>],
    ) -> Result<bool, OptimizeError> {
        let node = graph.found_node(index, NAME)?;
        let (mini, mini_node) = node_graph(graph, node);
        let mut inputs: Vec<Option<Tensor<'static>>> = Vec::with_capacity(tensors.len());
        for &t in tensors {
            match t {
                None => inputs.push(None),
                Some(t) => match weights.get(t as usize).and_then(|w| weight_tensor(w).ok()) {
                    Some(tensor) => inputs.push(Some(tensor)),
                    None => return Ok(false),
                },
            }
        }
        // Every input is a constant: the kernel sees each one by its value in the node's own graph.
        let constants: Vec<(u32, &Tensor<'_>)> = mini_node
            .inputs
            .iter()
            .zip(&inputs)
            .filter_map(|(&v, t)| Some((v?, t.as_ref()?)))
            .collect();
        let Some(kernel) = self.kernels.kernel(&mini, &mini_node, &constants) else {
            return Ok(false);
        };
        let mut slots: Vec<KernelOutput> = Vec::with_capacity(node.outputs.len());
        for &out in &node.outputs {
            match out {
                None => slots.push(KernelOutput::unused()),
                Some(v) => match graph.value(v).and_then(|v| v.ty.as_ref()) {
                    Some(t) => slots.push(KernelOutput::new(t.dtype)),
                    None => return Ok(false),
                },
            }
        }
        let limit = if self.max_output_bytes == 0 { usize::MAX } else { self.max_output_bytes };
        let mut memory = JobMemory::new(limit);
        let refs: Vec<Option<&Tensor<'_>>> = inputs.iter().map(Option::as_ref).collect();
        self.count_node()?;
        let ran = {
            let mut ctx =
                KernelContext::new(&mini_node, &refs, &mut slots, &mut memory, &Sequential);
            kernel.compute(&mut ctx)
        };
        if ran.is_err() {
            return Ok(false);
        }
        let outputs = node.outputs.clone();
        let mut results = Vec::with_capacity(outputs.len());
        for (k, out) in outputs.iter().enumerate() {
            let Some(value) = *out else { continue };
            let Some(tensor) = slots[k].take() else { return Ok(false) };
            results.push((value, tensor));
        }
        for (value, tensor) in results {
            set_weight(graph, weights, value, &tensor)?;
        }
        remove_folded(graph, index);
        Ok(true)
    }

    /// Counts one folded node against the node budget of the job, when there is one.
    fn count_node(&self) -> Result<(), OptimizeError> {
        match self.budget {
            Some(budget) => budget.borrow_mut().before_node().map_err(folding_error),
            None => Ok(()),
        }
    }

    /// Replaces a Shape node whose input has a fixed shape by the weight of that shape, sliced by `start` and `end`,
    /// as the original's `ConstantFoldShapeNode`; whether it did.
    fn fold_shape_node(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        index: usize,
    ) -> Result<bool, OptimizeError> {
        let node = graph.found_node(index, NAME)?;
        let int = |name: &str| match node.attribute(name).map(|a| &a.value) {
            Some(AttrValue::Int(v)) => Some(*v),
            _ => None,
        };
        let (start, end) = (int("start").unwrap_or(0), int("end").unwrap_or(i64::MAX));
        let Some(input) = node.inputs.first().copied().flatten() else { return Ok(false) };
        let Some(output) = node.outputs.first().copied().flatten() else { return Ok(false) };
        let shape = graph.value(input).and_then(|v| v.ty.as_ref()).and_then(|t| t.shape.as_ref());
        let Some(dims) = shape.and_then(SymbolicShape::fixed) else { return Ok(false) };
        let dims: Vec<i64> =
            dims.dims().iter().map(|&d| i64::try_from(d).unwrap_or(i64::MAX)).collect();
        let rank = i64::try_from(dims.len()).unwrap_or(i64::MAX);
        let clamp = |v: i64| (if v < 0 { v + rank } else { v }).clamp(0, rank);
        let (start, end) = (clamp(start), clamp(end));
        let start = usize::try_from(start).unwrap_or(0);
        let end = usize::try_from(end).unwrap_or(0).max(start);
        let slice = &dims[start..end];
        let data: Vec<u8> = slice.iter().flat_map(|d| d.to_le_bytes()).collect();
        self.count_node()?;
        set_weight_bytes(graph, weights, output, DataType::I64, vec![slice.len()], data);
        remove_folded(graph, index);
        Ok(true)
    }
}

/// Infers node `index` again, alone in a graph of its values and its constant inputs, as the original's
/// `Graph::UpdateShapeInference`: the types of its outputs take what a folded input now tells. The node is inferred
/// without the types its outputs have, and each inferred shape is merged into the one there as the original's
/// `InferAndVerifyTypeMatch` with inference not strict (the default of its session).
fn update_shape_inference(
    graph: &mut Editor,
    weights: &[Weight<'_>],
    index: usize,
) -> Result<(), OptimizeError> {
    let node = graph.found_node(index, NAME)?;
    let (mut mini, mini_node) = node_graph(graph, node);
    for (&v, &m) in node.inputs.iter().zip(&mini_node.inputs) {
        let (Some(v), Some(m)) = (v, m) else { continue };
        if mini.initializers.iter().any(|i| i.value == m) {
            continue;
        }
        if let Some(tensor) = graph.constant_initializer(graph.value_name(v), true) {
            mini.initializers.push(crate::model::Initializer { value: m, tensor });
        }
    }
    // `node_graph` gives each output of the node a value of the mini graph.
    for m in mini_node.outputs.iter().flatten() {
        mini.values[*m as usize].ty = None;
    }
    let inferred = infer_graph(&mini, weights).map_err(folding_error)?;
    let outputs: Vec<(u32, u32)> =
        node.outputs.iter().zip(&mini_node.outputs).filter_map(|(&v, &m)| Some((v?, m?))).collect();
    for (v, m) in outputs {
        // `v` is an output of a node of the graph, so a value of it.
        if let Some(ty) = inferred.value(m).and_then(|x| x.ty.clone()) {
            let value = &mut graph.values[v as usize];
            let shape = match value.ty.as_ref().and_then(|t| t.shape.as_ref()) {
                Some(existing) => merge_shape_info(ty.shape.as_ref(), existing),
                None => ty.shape,
            };
            value.ty = Some(ValueType { dtype: ty.dtype, shape });
        }
    }
    Ok(())
}

/// An inferred shape merged into the existing one, as the format's `mergeInShapeInfo`: of the same rank, each size the
/// inferred one fixes is taken, a name fills a dimension that has nothing, and an inferred shape of no rank leaves the
/// existing one. When they disagree (another rank, or two different sizes) the result is their union, as the original's
/// lenient `MergeShapeInfo` (`UnionShapeInfo`): no shape for another rank, an unknown size for each dimension that
/// differs.
fn merge_shape_info(
    inferred: Option<&SymbolicShape>,
    existing: &SymbolicShape,
) -> Option<SymbolicShape> {
    let Some(inferred) = inferred else { return Some(existing.clone()) };
    let (source, target) = (inferred.dims(), existing.dims());
    if source.len() != target.len() {
        return None;
    }
    let conflict = source
        .iter()
        .zip(target)
        .any(|pair| matches!(pair, (Dim::Value(a), Dim::Value(b)) if a != b));
    let dims: Vec<Dim> = source
        .iter()
        .zip(target)
        .map(|(s, t)| match (s, t) {
            _ if conflict => {
                if s == t {
                    t.clone()
                } else {
                    Dim::Unknown
                }
            }
            (Dim::Value(_), _) | (Dim::Param(_), Dim::Unknown) => s.clone(),
            _ => t.clone(),
        })
        .collect();
    SymbolicShape::new(dims).ok()
}

/// The node alone in a graph of its own values, for its kernel.
fn node_graph(graph: &Editor, node: &Node) -> (Graph, Node) {
    let mut values: Vec<Value> = Vec::new();
    let mut ids: BTreeMap<u32, u32> = BTreeMap::new();
    let mut map = |v: Option<u32>| {
        v.map(|v| {
            *ids.entry(v).or_insert_with(|| {
                values.push(
                    graph.value(v).cloned().unwrap_or(Value { name: String::new(), ty: None }),
                );
                u32::try_from(values.len() - 1).unwrap_or(u32::MAX)
            })
        })
    };
    let mut mini_node = node.clone();
    mini_node.inputs = node.inputs.iter().map(|&v| map(v)).collect();
    mini_node.outputs = node.outputs.iter().map(|&v| map(v)).collect();
    let mini = Graph { values, nodes: vec![mini_node.clone()], ..Graph::default() };
    (mini, mini_node)
}

macro_rules! by_type {
    ($dtype:expr, $f:ident, $($arg:expr),*) => {
        match $dtype {
            DataType::Bool => $f::<bool>($($arg),*),
            DataType::I8 => $f::<i8>($($arg),*),
            DataType::U8 => $f::<u8>($($arg),*),
            DataType::I16 => $f::<i16>($($arg),*),
            DataType::U16 => $f::<u16>($($arg),*),
            DataType::I32 => $f::<i32>($($arg),*),
            DataType::U32 => $f::<u32>($($arg),*),
            DataType::I64 => $f::<i64>($($arg),*),
            DataType::U64 => $f::<u64>($($arg),*),
            DataType::F32 => $f::<f32>($($arg),*),
            DataType::F64 => $f::<f64>($($arg),*),
        }
    };
}

/// An error of the folding: a budget it runs out of, a type the inference refuses or a tensor it cannot build.
fn folding_error(e: impl std::fmt::Display) -> OptimizeError {
    OptimizeError::new(NAME, &e.to_string())
}

fn decode<T: Element>(shape: TensorShape, data: &[u8]) -> Result<Tensor<'static>, OptimizeError> {
    let size = T::DATA_TYPE.size();
    let values: Vec<T> = data.chunks_exact(size).map(T::read_le).collect();
    let mut unbounded = JobMemory::new(usize::MAX);
    Tensor::from_vec(shape, values, &mut unbounded).map_err(folding_error)
}

/// The tensor of a weight, its elements copied out of the file's bytes.
fn weight_tensor(w: &Weight<'_>) -> Result<Tensor<'static>, OptimizeError> {
    let shape = TensorShape::new(&w.dims).map_err(folding_error)?;
    by_type!(w.dtype, decode, shape, &w.data)
}

fn encode<T: Element>(t: &Tensor<'_>) -> Result<Vec<u8>, OptimizeError> {
    let values = t.as_slice::<T>().map_err(folding_error)?;
    let size = T::DATA_TYPE.size();
    let mut out = vec![0u8; values.len() * size];
    for (v, chunk) in values.iter().zip(out.chunks_exact_mut(size)) {
        v.write_le(chunk);
    }
    Ok(out)
}

/// Value `value` becomes a weight of `data` with `dims`, its type fixed to them.
fn set_weight_bytes(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    value: u32,
    dtype: DataType,
    dims: Vec<usize>,
    data: Vec<u8>,
) {
    let name = graph.value_name(value).to_string();
    let shape = SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).ok();
    // `value` is an output of a node of the graph.
    graph.values[value as usize].ty = Some(ValueType { dtype, shape });
    let tensor = u32::try_from(weights.len()).unwrap_or(u32::MAX);
    weights.push(Weight { name, dtype, dims, data: data.into() });
    graph.initializers.push(crate::model::Initializer { value, tensor });
}

fn set_weight(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    value: u32,
    tensor: &Tensor<'_>,
) -> Result<(), OptimizeError> {
    let data = by_type!(tensor.dtype(), encode, tensor)?;
    set_weight_bytes(graph, weights, value, tensor.dtype(), tensor.shape().dims().to_vec(), data);
    Ok(())
}

/// Removes the folded node `index` and, from each node that writes one of its inputs, the nodes above that nothing
/// else reads, as the original's `RemoveNodesWithOneOutputBottomUp`.
fn remove_folded(graph: &mut Editor, index: usize) {
    let starts: Vec<usize> = graph.input_edges(index).iter().map(|e| e.src).collect();
    for start in starts {
        remove_bottom_up(graph, start);
    }
    graph.remove_node(index);
}

fn remove_bottom_up(graph: &mut Editor, start: usize) {
    let mut queue = std::collections::VecDeque::from([start]);
    while let Some(current) = queue.pop_front() {
        let Some(node) = graph.node(current) else { continue };
        // The edges of the start node include the one to the folded node, which is still in the graph.
        let edge_count = graph.output_edges(current).len();
        if edge_count > 1 || graph.node_produces_graph_output(current) {
            continue;
        }
        let inputs = node.inputs.clone();
        for v in inputs.into_iter().flatten() {
            if graph.initializer_tensor(v).is_some() || graph.is_graph_input(v) {
                continue;
            }
            if let Some((parent, _)) = graph.producer(v) {
                queue.push_back(parent);
            }
        }
        if current == start || edge_count == 0 {
            graph.remove_node(current);
        }
    }
}

/// The bytes of `count` elements of `dtype`.
fn bytes_of(dtype: DataType, count: usize) -> Option<usize> {
    count.checked_mul(dtype.size())
}

/// The elements of a fixed shape; `None` for an unknown size or one that overflows.
fn element_count(shape: &SymbolicShape) -> Option<usize> {
    shape.dims().iter().try_fold(1usize, |acc, d| match d {
        Dim::Value(v) => acc.checked_mul(*v),
        Dim::Param(_) | Dim::Unknown => None,
    })
}

fn value_bytes(graph: &Editor, value: u32) -> Option<usize> {
    let ty = graph.value(value)?.ty.as_ref()?;
    bytes_of(ty.dtype, element_count(ty.shape.as_ref()?)?)
}

/// The bytes of the outputs of node `index`, as the original's `EstimateNodeOutputSizeInBytes`; `None` when unknown.
fn estimate_output_bytes(graph: &Editor, weights: &[Weight<'_>], index: usize) -> Option<usize> {
    let node = graph.node(index)?;
    let standard = node.domain.is_empty();
    if standard && node.op_type == IDENTITY {
        return value_bytes(graph, node.inputs.first().copied().flatten()?);
    }
    if standard && node.op_type == UNIQUE {
        let input = node.inputs.first().copied().flatten()?;
        let ty = graph.value(input)?.ty.as_ref()?;
        let count = element_count(ty.shape.as_ref()?)?;
        let mut total = 0usize;
        for (k, out) in node.outputs.iter().enumerate() {
            if out.is_some() {
                let dtype = if k == 0 { ty.dtype } else { DataType::I64 };
                total = total.checked_add(bytes_of(dtype, count)?)?;
            }
        }
        return Some(total);
    }
    if standard
        && node.op_type == CONSTANT_OF_SHAPE
        && let Some(bytes) = constant_of_shape_bytes(graph, weights, node)
    {
        return Some(bytes);
    }
    node.outputs
        .iter()
        .flatten()
        .try_fold(0usize, |acc, &v| acc.checked_add(value_bytes(graph, v)?))
}

/// The bytes of a ConstantOfShape worked out from its shape weight, as the original's
/// `EstimateConstantOfShapeOutputSizeInBytes`.
fn constant_of_shape_bytes(graph: &Editor, weights: &[Weight<'_>], node: &Node) -> Option<usize> {
    let shape = node.inputs.first().copied().flatten()?;
    let tensor = graph.constant_initializer(graph.value_name(shape), true)?;
    let weight = weights.get(tensor as usize)?;
    if weight.dtype != DataType::I64 {
        return None;
    }
    let mut count = 1usize;
    for d in weight_i64s(weight)? {
        count = count.checked_mul(usize::try_from(d).ok()?)?;
    }
    let dtype = match node.attribute("value").map(|a| &a.value) {
        Some(AttrValue::Tensor(TensorValue::Inline { dtype, .. })) => *dtype,
        _ => DataType::F32,
    };
    bytes_of(dtype, count)
}

/// Inlines an `If` whose condition is a constant of one element; whether it did.
fn fold_if_node(
    graph: &mut Editor,
    weights: &[Weight<'_>],
    index: usize,
) -> Result<bool, OptimizeError> {
    let node = graph.found_node(index, NAME)?;
    let Some(tensor) = graph.constant_value(node.inputs.first().copied().flatten()) else {
        return Ok(false);
    };
    let weight = weights.get(tensor as usize);
    let Some(&first) =
        weight.filter(|w| w.dims.iter().product::<usize>() == 1).and_then(|w| w.data.first())
    else {
        return Err(OptimizeError::new(
            "ConstantFolding",
            &format!(
                "If node condition initializer: '{}' is expected to have a single boolean element",
                weight.map_or("", |w| w.name.as_str())
            ),
        ));
    };
    Ok(inline_if_subgraph(graph, index, first != 0))
}

impl GraphTransformer for ConstantFolding<'_> {
    fn name(&self) -> &str {
        "ConstantFolding"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        let mut have_updated_nodes = false;
        // A fold removes its node and nodes above it alone, so the nodes after it in the order are all still there.
        let order: Vec<(usize, String, bool)> = graph
            .topological_order()
            .into_iter()
            .filter_map(|index| {
                let node = graph.node(index)?;
                Some((index, node.op_type.clone(), node.subgraphs().next().is_some()))
            })
            .collect();
        for (index, op_type, has_subgraph) in order {
            modified |= recurse(self, graph, weights, index, level)?;
            // A fold may let inference tell more of the nodes after it; control flow nodes are left as they are.
            if have_updated_nodes && !has_subgraph {
                update_shape_inference(graph, weights, index)?;
            }
            let folded = if op_type == IF {
                fold_if_node(graph, weights, index)?
            } else if op_type == SHAPE {
                self.fold_shape_node(graph, weights, index)?
            } else {
                if !Self::can_fold(graph, index) {
                    continue;
                }
                let Some(tensors) = self.constant_inputs(graph, index) else { continue };
                if self.skip_dequantize_linear
                    && op_type == DEQUANTIZE_LINEAR
                    && !self.can_fold_qdq_node_unit(graph, index)
                {
                    continue;
                }
                if !self.fits(graph, weights, index) {
                    continue;
                }
                self.fold_node(graph, weights, index, &tensors)?
            };
            modified |= folded;
            have_updated_nodes |= folded;
        }
        Ok(modified)
    }
}
