// Origin: 03e928d2f24c2c2cebb0d671454fc1f79b31c29f9c332261c80295041f28919e
// Origin: 826c07268590e00c8333288c7ec29cfefbf9f0c1ce993c639e1bf6e19ce178de
// Origin: 293fb288436290407f29aaec4b6ec974b90221b5ad891cf5bc43dca146bfeaa0
// Origin: 221326bf2d550233f38e0fdf6c32539573fc95b2c1c77510cf5f3b5e123a1020
//! Control flow (026 FR-117, FR-122), from the original's `core/providers/cpu/controlflow`: `If`, `Loop` and `Scan`.
//!
//! Each kernel runs the subgraphs of its node through [`KernelContext::run_subgraph`], which the executor of the job
//! answers: the subgraph runs with the budget of nodes, the deadline, the cancellation and the memory of the job that
//! holds it, and reads by name the values of the graphs around it (the original's implicit inputs). An endless `Loop`
//! therefore stops at the budget of its job, between two nodes of its body.
//!
//! - [`if_op`], `If`.
//! - [`loop_op`], `Loop`.
//! - [`scan`], `Scan` of opset 8, with a batch dimension, and of opset 9 and later.
//!
//! The helpers here slice, place and transpose tensors of any element type, as the original's `OrtValueTensorSlicer`
//! and its device helpers do on the CPU.

pub mod if_op;
pub mod loop_op;
pub mod scan;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use super::kernel::{KernelContext, KernelError, KernelInfo};
use super::registry::{KernelCreateFn, KernelDef, KernelRegistry, KernelRegistryError, OPEN_END};
use crate::model::{AttrValue, Graph, Node};
use crate::tensor::{DataType, Dim, Element, JobMemory, Tensor, TensorError, TensorShape};

/// The version ranges the original registers on the CPU, as `import/runtime-ops.tsv` lists them.
const IF_VERSIONS: [(i64, i64); 9] =
    [(1, 10), (11, 12), (13, 15), (16, 18), (19, 20), (21, 22), (23, 23), (24, 24), (25, OPEN_END)];
const LOOP_VERSIONS: [(i64, i64); 9] = IF_VERSIONS;
const SCAN_VERSIONS: [(i64, i64); 9] =
    [(9, 10), (11, 15), (16, 18), (19, 20), (21, 22), (23, 23), (24, 24), (25, OPEN_END), (8, 8)];

/// Registers `If`, `Loop` and `Scan` for every version the original registers on the CPU.
///
/// # Errors
///
/// [`KernelRegistryError`] for a kernel that conflicts with one already there.
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let families: [(&'static str, &[(i64, i64)], KernelCreateFn); 3] = [
        ("If", &IF_VERSIONS, if_op::create),
        ("Loop", &LOOP_VERSIONS, loop_op::create),
        ("Scan", &SCAN_VERSIONS, scan::create),
    ];
    for (op, versions, create) in families {
        for &(start, end) in versions {
            let def = if end == OPEN_END {
                KernelDef::builder(op).since_version(start).build()
            } else {
                KernelDef::builder(op).since_versions(start, end).build()
            };
            registry.register(def, create)?;
        }
    }
    Ok(())
}

/// The subgraph of attribute `name` of `node`.
fn subgraph<'n>(node: &'n Node, name: &str) -> Result<&'n Graph, KernelError> {
    match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Graph(g)) => Ok(g),
        _ => Err(KernelError::MissingAttribute { name: name.to_string() }),
    }
}

/// The subgraph of attribute `name` of the node `info` builds a kernel for.
fn info_subgraph<'i>(info: &KernelInfo<'i>, name: &str) -> Result<&'i Graph, KernelError> {
    subgraph(info.node(), name)
}

/// The original's check of `OuterScopeNodeArgLocationAccumulator` for a Loop and a Scan from opset 9, whose inputs map
/// one to one onto the body's: the body has as many inputs that are not also its weights as the node has inputs.
fn check_body_inputs(info: &KernelInfo<'_>, body: &Graph) -> Result<(), KernelError> {
    let parent = info.input_count();
    let is_weight = |v: &u32| body.initializers.iter().any(|i| i.value == *v);
    let plain = body.inputs.iter().filter(|v| !is_weight(v)).count();
    if plain == parent {
        return Ok(());
    }
    let hint = if plain == body.inputs.len() {
        ""
    } else {
        " The subgraph declares a graph input that is also one of its initializers, which is not supported for the \
         body of a Loop or Scan node."
    };
    let node = info.node();
    Err(KernelError::Invalid(format!(
        "Subgraph input count does not match the number of inputs provided by the parent node '{}' (OpType: {}). \
         Parent provides {parent} inputs but the subgraph has {plain} inputs that are not also initializers.{hint}",
        node.name, node.op_type
    )))
}

fn shape(dims: &[usize]) -> Result<TensorShape, KernelError> {
    TensorShape::new(dims).map_err(|e| KernelError::Tensor(TensorError::from(e)))
}

/// The dimensions a subgraph value declares, a size not known as 0, as the original sizes an empty output; `None`
/// without a shape.
fn declared_dims(graph: &Graph, v: u32) -> Option<Vec<usize>> {
    let shape = graph.value(v)?.ty.as_ref()?.shape.as_ref()?;
    Some(
        shape
            .dims()
            .iter()
            .map(|d| match d {
                Dim::Value(n) => *n,
                Dim::Param(_) | Dim::Unknown => 0,
            })
            .collect(),
    )
}

/// The rank a subgraph value declares, `None` without a shape.
fn declared_rank(graph: &Graph, v: u32) -> Option<usize> {
    graph.value(v)?.ty.as_ref()?.shape.as_ref().map(|s| s.rank())
}

/// Runs `$f::<T>` with the element type `T` of `$dtype`.
macro_rules! by_type {
    ($dtype:expr, $f:ident ( $($arg:expr),* $(,)? )) => {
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

fn slice_typed<T: Element>(
    src: &Tensor<'_>,
    start: usize,
    dims: &[usize],
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, KernelError> {
    let shape = shape(dims)?;
    let len = shape.size().map_err(|e| KernelError::Tensor(TensorError::from(e)))?;
    let data = src.as_slice::<T>()?;
    let part = start
        .checked_add(len)
        .and_then(|end| data.get(start..end))
        .ok_or_else(|| KernelError::Invalid("a slice past the end of its tensor".into()))?;
    Ok(Tensor::from_vec(shape, part.to_vec(), memory)?)
}

/// The elements of `src` from element `start` on, as a tensor of `dims` reserved from `memory`.
fn slice(
    src: &Tensor<'_>,
    start: usize,
    dims: &[usize],
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, KernelError> {
    by_type!(src.dtype(), slice_typed(src, start, dims, memory))
}

/// Entry `index` along axis 0 of `src`, with the other dimensions (the original's `OrtValueTensorSlicer` over axis 0).
fn entry(
    src: &Tensor<'_>,
    index: usize,
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, KernelError> {
    let dims = &src.shape().dims()[1..];
    let len: usize = dims.iter().product();
    slice(src, index * len, dims, memory)
}

fn place_typed<T: Element>(
    dst: &mut Tensor<'static>,
    offset: usize,
    src: &Tensor<'_>,
) -> Result<(), KernelError> {
    let from = src.as_slice::<T>()?;
    let to = dst.as_mut_slice::<T>()?;
    let end = offset
        .checked_add(from.len())
        .filter(|&end| end <= to.len())
        .ok_or_else(|| KernelError::Invalid("a tensor placed past the end of its output".into()))?;
    to[offset..end].copy_from_slice(from);
    Ok(())
}

/// Copies the elements of `src` into `dst` from element `offset` on; both of the same element type.
fn place(dst: &mut Tensor<'static>, offset: usize, src: &Tensor<'_>) -> Result<(), KernelError> {
    if dst.dtype() != src.dtype() {
        return Err(KernelError::Invalid(format!(
            "a tensor of type {} placed into one of type {}",
            src.dtype(),
            dst.dtype()
        )));
    }
    by_type!(src.dtype(), place_typed(dst, offset, src))
}

/// Row-major strides of `dims`.
fn strides(dims: &[usize]) -> Vec<usize> {
    let mut strides = vec![1; dims.len()];
    for i in (0..dims.len().saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * dims[i + 1];
    }
    strides
}

fn transpose_typed<T: Element>(
    src: &Tensor<'_>,
    perm: &[usize],
    dst: &mut Tensor<'static>,
) -> Result<(), KernelError> {
    let in_dims = src.shape().dims();
    let out_dims: Vec<usize> = perm.iter().map(|&p| in_dims[p]).collect();
    let in_strides = strides(in_dims);
    let from = src.as_slice::<T>()?;
    let to = dst.as_mut_slice::<T>()?;
    let mut index = vec![0usize; out_dims.len()];
    for o in to.iter_mut() {
        let at: usize = index.iter().zip(perm).map(|(&i, &p)| i * in_strides[p]).sum();
        *o = from[at];
        for axis in (0..index.len()).rev() {
            index[axis] += 1;
            if index[axis] < out_dims[axis] {
                break;
            }
            index[axis] = 0;
        }
    }
    Ok(())
}

/// `src` with its axes in the order `perm` (the original's `TransposeBase::DoTranspose`), reserved from `memory`.
fn transpose(
    src: &Tensor<'_>,
    perm: &[usize],
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, KernelError> {
    let dims: Vec<usize> = perm.iter().map(|&p| src.shape().dims()[p]).collect();
    let mut dst = Tensor::zeroed(src.dtype(), shape(&dims)?, memory)?;
    if let Err(e) = by_type!(src.dtype(), transpose_typed(src, perm, &mut dst)) {
        dst.release(memory);
        return Err(e);
    }
    Ok(dst)
}

/// Gives back every tensor of `tensors`.
fn release_all(tensors: impl IntoIterator<Item = Tensor<'static>>, memory: &mut JobMemory) {
    for t in tensors {
        t.release(memory);
    }
}

/// Sets the outputs of the node from `first` on to `tensors`, in order; on failure every tensor not yet set is given
/// back.
fn set_outputs(
    ctx: &mut KernelContext<'_>,
    first: usize,
    tensors: Vec<Tensor<'static>>,
) -> Result<(), KernelError> {
    let mut rest = tensors.into_iter();
    let mut index = first;
    while let Some(t) = rest.next() {
        if let Err(e) = ctx.set_output(index, t) {
            release_all(rest, ctx.memory());
            return Err(e);
        }
        index += 1;
    }
    Ok(())
}

/// The one element of `t`, which must hold one.
fn single<T: Element>(t: &Tensor<'_>) -> Result<T, KernelError> {
    match t.as_slice::<T>()? {
        [v] => Ok(*v),
        _ => Err(KernelError::Invalid(format!(
            "a tensor of one element was expected, got shape {}",
            t.shape()
        ))),
    }
}

/// An axis `axis` of a tensor of rank `rank`, negative from the end, or `None` outside the rank.
fn handle_negative_axis(axis: i64, rank: usize) -> Option<usize> {
    let rank = i64::try_from(rank).ok()?;
    let axis = if axis < 0 { axis + rank } else { axis };
    (0..rank).contains(&axis).then_some(axis as usize)
}
