// Origin: ea7b3ae89f284c3de5948287984bf1ce480ba5bf015299d729246e0a9e570d93
// Origin: 3be33e0c942c5e2bb3ddbc16d00f3cc8d5168dfc0f16d996c4d0c8c5f4cc7d11
//! Expand (026 T244, FR-117), from the original's kernel on the CPU (`expand` of `core/providers/cpu/tensor`): its
//! input broadcast to the shape of its int64 second input. The shape is padded with leading ones to the input's rank;
//! from the last dimension back, a 1 of the shape takes the input's dimension, and a dimension of the input other than
//! 1 must equal the shape's. Each output element is the input element its index broadcasts to. The kernels are
//! registered as the original registers them, one per type and version range (8 to 12, and from 13), for every
//! element type of contracts/graph-runtime.md.

use teseladb_infer::exec::parallel::{TensorOpCost, blocks, degree_of_parallelism};
use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element};

use super::{Range as VersionRange, T, def, shape_of};

const RANGES: &[VersionRange] = &[(8, Some(12)), (13, None)];

/// The kernel of Expand.
struct Expand;

fn create_expand(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Expand))
}

/// The output dimensions of `input` expanded to `shape`, as the original computes them.
fn output_dims(input: &[usize], shape: &[i64]) -> Result<Vec<usize>, KernelError> {
    let invalid = || KernelError::Invalid("invalid expand shape".into());
    let mut out: Vec<usize> = shape
        .iter()
        .map(|&d| usize::try_from(d).map_err(|_| invalid()))
        .collect::<Result<_, _>>()?;
    if input.len() > out.len() {
        out.splice(0..0, std::iter::repeat_n(1, input.len() - out.len()));
    }
    for (o, &i) in out.iter_mut().rev().zip(input.iter().rev()) {
        if *o != i {
            if *o == 1 {
                *o = i;
            } else if i != 1 {
                return Err(invalid());
            }
        }
    }
    Ok(out)
}

/// The tasks of one thread above which the original splits the first copy, and the doubling copies.
const SPLIT_DISTRIBUTE: usize = 4;
const SPLIT_COPY: usize = 20;

/// The groups of dimensions of the original's Expand (`expand.cc:82-111`): from the last dimension back, a group
/// closes where the input broadcasts a dimension of the output and at the first dimension; each keeps the elements
/// of the input and of the output from it to the end and how many times the group repeats what follows it.
struct Groups {
    input: Vec<usize>,
    output: Vec<usize>,
    expand: Vec<usize>,
}

/// The groups of `dims` expanded to `out`, or `None` when the output is empty.
fn groups(dims: &[usize], out: &[usize]) -> Option<Groups> {
    let (mut input, mut output, mut expand) = (Vec::new(), Vec::new(), Vec::new());
    let (mut input_count, mut output_count, mut last_dim_size) = (1usize, 1usize, 1usize);
    for k in (0..out.len()).rev() {
        let input_dim = (k + dims.len()).checked_sub(out.len()).map_or(1, |d| dims[d]);
        input_count *= input_dim;
        output_count *= out[k];
        if input_count == 0 || output_count == 0 {
            return None;
        }
        if (input_dim == 1 && out[k] > 1) || k == 0 {
            let repeat = output_count / input_count / last_dim_size;
            input.push(input_count);
            output.push(output_count);
            expand.push(repeat);
            last_dim_size *= repeat;
        }
    }
    input.reverse();
    output.reverse();
    expand.reverse();
    Some(Groups { input, output, expand })
}

/// Cuts each span `(start, len)` of `spans`, in ascending order and disjoint, out of `out`, and hands it to the block
/// its owner belongs to.
fn carve<'a, E>(
    out: &'a mut [E],
    spans: &[(usize, usize, usize)],
    blocks_count: usize,
) -> Vec<Vec<(usize, &'a mut [E])>> {
    let mut owned: Vec<Vec<(usize, &mut [E])>> = (0..blocks_count).map(|_| Vec::new()).collect();
    let (mut rest, mut at) = (out, 0usize);
    for &(block, start, len) in spans {
        let (_, tail) = std::mem::take(&mut rest).split_at_mut(start - at);
        let (mine, tail) = tail.split_at_mut(len);
        rest = tail;
        at = start + len;
        owned[block].push((start, mine));
    }
    owned
}

/// Runs `f` on every span of each block, the blocks at once on the job's threads, or in turn on the calling thread
/// for one block.
fn run_blocks<E: Send>(
    parallel: &dyn Parallel,
    owned: Vec<Vec<(usize, &mut [E])>>,
    f: &(dyn Fn(usize, &mut [E]) + Sync),
) {
    let mut tasks: Vec<_> = owned
        .into_iter()
        .map(|mut list| {
            move || {
                for (start, span) in &mut list {
                    f(*start, span);
                }
            }
        })
        .collect();
    if tasks.len() <= 1 {
        tasks.iter_mut().for_each(|task| task());
        return;
    }
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
}

/// The blocks of `count` units of `cost` when the original splits them, else one.
fn split_when(
    parallel: &dyn Parallel,
    split: bool,
    count: usize,
    cost: &TensorOpCost,
) -> Vec<std::ops::Range<usize>> {
    if split {
        blocks(count, cost, degree_of_parallelism(parallel))
    } else {
        std::iter::once(0..count).collect()
    }
}

/// The original's Expand (`expand.cc:82-185`): each run of the input's last group copied to its first place in the
/// output, with `TryParallelFor` at its bytes as cycles when each thread gets more than 4 runs; then, group by group
/// from the last, each group's first part doubled across the group, with `TryParallelFor` when each thread gets more
/// than 20 runs. Every block writes its spans in place, cut out of the output in their order.
fn broadcast<E: Element + Send + Sync>(
    parallel: &dyn Parallel,
    x: &[E],
    dims: &[usize],
    y: &mut [E],
    out: &[usize],
) {
    if out.is_empty() {
        y[0] = x[0];
        return;
    }
    let Some(g) = groups(dims, out) else {
        return;
    };
    let last = g.input.len() - 1;
    let copy_len = g.input[last];
    let distribute_count = g.input[0] / copy_len;
    let offset_of = |i: usize| {
        let (mut remains, mut offset) = (i * copy_len, 0);
        for j in 1..g.input.len() {
            offset += remains / g.input[j] * g.output[j];
            remains %= g.input[j];
        }
        offset
    };
    let offsets: Vec<usize> = (0..distribute_count).map(offset_of).collect();
    let per_thread = distribute_count / degree_of_parallelism(parallel);
    let cost = TensorOpCost::cycles((copy_len * std::mem::size_of::<E>()) as f64);
    let ranges = split_when(parallel, per_thread > SPLIT_DISTRIBUTE, distribute_count, &cost);
    let spans: Vec<(usize, usize, usize)> = ranges
        .iter()
        .enumerate()
        .flat_map(|(b, r)| r.clone().map(move |i| (b, i)))
        .map(|(b, i)| (b, offsets[i], copy_len))
        .collect();
    run_blocks(parallel, carve(y, &spans, ranges.len()), &|start, span| {
        let from = offsets.partition_point(|&o| o < start) * copy_len;
        span.copy_from_slice(&x[from..from + copy_len]);
    });
    let ranges = split_when(parallel, per_thread > SPLIT_COPY, distribute_count, &cost);
    for level in (0..=last).rev() {
        let group = g.output[level];
        let first = group / g.expand[level];
        let spans: Vec<(usize, usize, usize)> = ranges
            .iter()
            .enumerate()
            .flat_map(|(b, r)| r.clone().map(move |j| (b, j)))
            .filter(|&(_, j)| offsets[j].is_multiple_of(group))
            .map(|(b, j)| (b, offsets[j], group))
            .collect();
        run_blocks(parallel, carve(y, &spans, ranges.len()), &|_, span| double(span, first));
    }
}

/// The original's doubling copy of one group: the first `len` elements copied after themselves, the copy doubling
/// while it fits, then halving down to the end.
fn double<E: Copy>(span: &mut [E], first: usize) {
    let end = span.len();
    let (mut len, mut at) = (first, first);
    while len > 0 && at + len <= end {
        span.copy_within(0..len, at);
        at += len;
        len <<= 1;
    }
    while len > 0 && at < end {
        if at + len <= end {
            span.copy_within(0..len, at);
            at += len;
        } else {
            len >>= 1;
        }
    }
}

impl OpKernel for Expand {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let shape = ctx.required_input(1)?.as_slice::<i64>()?;
        let dims = x.shape().dims().to_vec();
        let out = output_dims(&dims, shape)?;
        let dtype = x.dtype();
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, shape_of(&out)?)?;
        if y.is_empty() {
            return Ok(());
        }
        with_element!(dtype, E => {
            broadcast::<E>(parallel, x.as_slice::<E>()?, &dims, y.as_mut_slice::<E>()?, &out);
            Ok(())
        })
    }
}

/// Registers the kernels of Expand.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        for dtype in DataType::ALL {
            registry.register(def("Expand", range, &[(T, &[dtype])]), create_expand)?;
        }
    }
    Ok(())
}
