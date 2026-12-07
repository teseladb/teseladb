// Origin: 5ea2d5f9e348ff97e2ff5b9b04e42fe6c30d24150ddbf123a9d3fdfc1afd2657
//! The reductions and the cumulative operators (026 T248, FR-117), from the original's kernels on the CPU
//! (`reduction_ops` of `core/providers/cpu/reduction`, `cumsum` and `cumprod` of `math`): ReduceL1, ReduceL2,
//! ReduceLogSum, ReduceLogSumExp, ReduceMax, ReduceMean, ReduceMin, ReduceProd, ReduceSum, ReduceSumSquare, ArgMax and
//! ArgMin here, CumSum and CumProd in `cumulative`.
//!
//! A reduction combines the elements along its axes (all of them when none is given, none with
//! `noop_with_empty_axes`), keeping each reduced dimension as 1 with `keepdims` (the default) or dropping it. The axes
//! are an attribute up to opset 17 (12 for ReduceSum) and the second input from 18 (13). The shape is first folded as
//! the original's `OptimizeShapeForFastReduce` folds it; a reduction of every element runs as the original's
//! `aggall`, the others group by group in the order of the elements. An empty input gives the value of an empty set
//! for each output element; reducing a dimension of 0 without `keepdims` is refused unless it is the only element.
//!
//! The groups split over the job's threads as the original splits its outputs (026 T280): each output is computed by
//! one task, so the split leaves the bits as on one thread; the units and their cost are those of the original's fast
//! path or `NoTransposeReduce` loop for the case ([`split_of`]). A reduction of every element stays on the calling
//! thread, as the original's `aggall`.

use teseladb_infer::exec::parallel::{TensorOpCost, degree_of_parallelism, try_parallel_for};
use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Tensor, TensorError, TensorShape};

use aggregate::{Aggregator, Op};
use value::Value;

mod aggregate;
mod cumulative;
mod value;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

/// A version range as the original registers it: closed, or open at its end (`None`).
type Range = (i64, Option<i64>);

/// The type constraint of the data input.
const T: &str = "T";

/// How the original's `OptimizeShapeForFastReduce` folds a reduction: `R` a reduced run, `K` a kept one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastReduceKind {
    /// More than three runs: no fast path.
    None,
    /// A scalar input or a reduced dimension of 0.
    Empty,
    /// One reduced run.
    R,
    /// One kept run.
    K,
    /// A kept run, then a reduced one.
    Kr,
    /// A reduced run, then a kept one.
    Rk,
    /// Kept, reduced, kept.
    Krk,
    /// Reduced, kept, reduced.
    Rkr,
}

/// The folded shape of a reduction: its kind, the folded input shape, the output shape and the reduced axes of the
/// folded shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FastReduce {
    /// The kind.
    pub kind: FastReduceKind,
    /// The folded input shape.
    pub shape: Vec<i64>,
    /// The output shape.
    pub output_shape: Vec<i64>,
    /// The reduced axes of the folded shape.
    pub axes: Vec<i64>,
}

/// The original's `OptimizeShapeForFastReduce`: adjacent dimensions both reduced or both kept fold into one. The
/// axes are already within `[-rank, rank)`.
#[must_use]
pub fn optimize_shape_for_fast_reduce(
    input_shape: &[i64],
    reduced_axes: &[i64],
    keep_dims: bool,
    noop_with_empty_axes: bool,
) -> FastReduce {
    let empty = |output_shape| FastReduce {
        kind: FastReduceKind::Empty,
        shape: Vec::new(),
        output_shape,
        axes: Vec::new(),
    };
    if input_shape.is_empty() {
        return empty(Vec::new());
    }
    let rank = input_shape.len() as i64;
    let reduce: Vec<bool> = (0..rank)
        .map(|i| {
            (reduced_axes.is_empty() && !noop_with_empty_axes)
                || reduced_axes.iter().any(|&a| (if a < 0 { a + rank } else { a }) == i)
        })
        .collect();
    let mut output_shape = Vec::with_capacity(input_shape.len());
    let mut empty_reduce = false;
    for (&d, &r) in input_shape.iter().zip(&reduce) {
        if r {
            empty_reduce |= d == 0;
            if keep_dims {
                output_shape.push(if d > 0 { 1 } else { 0 });
            }
        } else {
            output_shape.push(d);
        }
    }
    if empty_reduce {
        return empty(output_shape);
    }
    let total: i64 = input_shape.iter().product();
    if reduced_axes.is_empty() {
        if noop_with_empty_axes {
            return FastReduce {
                kind: FastReduceKind::K,
                shape: vec![total],
                output_shape: input_shape.to_vec(),
                axes: Vec::new(),
            };
        }
        let output_shape = if keep_dims { vec![1; input_shape.len()] } else { Vec::new() };
        return FastReduce {
            kind: FastReduceKind::R,
            shape: vec![total],
            output_shape,
            axes: vec![0],
        };
    }
    let mut shape = vec![input_shape[0]];
    let mut axes = if reduce[0] { vec![0] } else { Vec::new() };
    for i in 1..input_shape.len() {
        if reduce[i] == reduce[i - 1] {
            *shape.last_mut().expect("one dimension at least") *= input_shape[i];
        } else {
            if reduce[i] {
                axes.push(shape.len() as i64);
            }
            shape.push(input_shape[i]);
        }
    }
    let kind = match (shape.len(), reduce[0]) {
        (1, true) => FastReduceKind::R,
        (1, false) => FastReduceKind::K,
        (2, true) => FastReduceKind::Rk,
        (2, false) => FastReduceKind::Kr,
        (3, true) => FastReduceKind::Rkr,
        (3, false) => FastReduceKind::Krk,
        _ => FastReduceKind::None,
    };
    FastReduce { kind, shape, output_shape, axes }
}

/// Operations a unit of the fast paths and of `NoTransposeReduce1Loop` counts per byte.
const ONE_LOOP_OPS: usize = 6;
/// Operations a unit of `NoTransposeReduce2Loops` (ReduceLogSumExp) counts per byte.
const TWO_LOOPS_OPS: usize = 8;
/// Rows per thread the first axis of a fast reduction of kind RK passes before it is taken.
const RK_ROWS_PER_THREAD: usize = 16;
/// Elements per thread the larger run of a fast reduction of kind RK passes before it is taken.
const RK_RUN_PER_THREAD: usize = 256;

/// The original's `ParallelReduceFastCost` (`reduction_ops.h:47-51`): `rows · cols` elements of `element` bytes read,
/// `rows` written, `ops` operations a byte.
fn reduce_fast_cost(rows: usize, cols: usize, element: usize, ops: usize) -> TensorOpCost {
    TensorOpCost {
        bytes_loaded: (rows * cols * element) as f64,
        bytes_stored: (rows * element) as f64,
        compute_cycles: (rows * cols * element * ops) as f64,
    }
}

/// How the original splits the outputs of a reduction of `op` over the folded shape `folded` of kind `kind`, with
/// `reduced` elements per output of `element` bytes, over `threads` threads: the outputs of a unit and its cost.
///
/// ReduceSum, ReduceMean, ReduceMax and ReduceMin have the fast paths of `reduction_ops.h:304-1081`, taken under the
/// conditions of `CommonFastReduceSwitch` (`reduction_ops.cc:798-843`): KR over the rows, RK over the columns when
/// the rows pass 16 per thread and the larger run 256 per thread, KRK over the outer rows (a unit is one row of the
/// last run) when there is one per thread and two at least, RKR over the middle positions under the same condition.
/// Every other case is `NoTransposeReduce1Loop` (`NoTransposeReduce2Loops` for ReduceLogSumExp) over the outputs
/// (`reduction_ops.cc:554-557, 626-629`).
fn split_of(
    op: Op,
    (kind, folded): (FastReduceKind, &[usize]),
    reduced: usize,
    element: usize,
    threads: usize,
) -> (usize, TensorOpCost) {
    let cost = |rows: usize, cols: usize| reduce_fast_cost(rows, cols, element, ONE_LOOP_OPS);
    if matches!(op, Op::Sum | Op::Mean | Op::Max | Op::Min) {
        match kind {
            FastReduceKind::Kr => return (1, cost(1, folded[1])),
            FastReduceKind::Rk
                if folded[0] > threads * RK_ROWS_PER_THREAD
                    && folded[0].max(folded[1]) > threads * RK_RUN_PER_THREAD =>
            {
                return (1, cost(1, folded[0]));
            }
            FastReduceKind::Krk if folded[0] >= threads.max(2) => {
                return (folded[2], cost(folded[1], folded[2]));
            }
            FastReduceKind::Rkr if folded[1] >= threads.max(2) => {
                return (1, cost(folded[1], folded[0] * folded[2]));
            }
            _ => {}
        }
    }
    let ops = if op.two_passes() { TWO_LOOPS_OPS } else { ONE_LOOP_OPS };
    (1, reduce_fast_cost(1, reduced, element, ops))
}

/// The shape of `dims`.
fn shape_of(dims: &[usize]) -> Result<TensorShape, KernelError> {
    TensorShape::new(dims).map_err(TensorError::from).map_err(KernelError::Tensor)
}

/// The original's `HandleNegativeAxis`, refusing an axis outside `[-rank, rank)`.
fn handle_negative_axis(axis: i64, rank: usize) -> Result<usize, KernelError> {
    let rank = rank as i64;
    if axis < -rank || axis > rank - 1 {
        return Err(KernelError::Invalid(format!(
            "axis {axis} is not in valid range [-{rank},{}]",
            rank - 1
        )));
    }
    Ok((if axis < 0 { axis + rank } else { axis }) as usize)
}

/// `dims` as the original prints a shape: `{d0,d1,...}`.
fn shape_text(dims: &[usize]) -> String {
    let dims: Vec<String> = dims.iter().map(ToString::to_string).collect();
    format!("{{{}}}", dims.join(","))
}

/// The kernel of a reduction: its operator and attributes.
struct Reduce {
    op: Op,
    axes: Vec<i64>,
    keepdims: bool,
    noop_with_empty_axes: bool,
    /// Whether the axes come from the second input (opset 18, 13 for ReduceSum).
    axes_input: bool,
}

/// The output of an ArgMax or ArgMin, or of another reduction.
enum Out<'a, T> {
    Values(&'a mut [T]),
    Indices(&'a mut [i64]),
}

impl<T: Value> Out<'_, T> {
    fn set(&mut self, at: usize, agg: &Aggregator<T>) {
        match self {
            Out::Values(v) => v[at] = agg.value(),
            Out::Indices(i) => i[at] = agg.arg(),
        }
    }
}

impl Reduce {
    fn is_arg(&self) -> bool {
        matches!(self.op, Op::ArgMax { .. } | Op::ArgMin { .. })
    }

    /// The axes of the reduction: the second input when the node takes it and gives it, else the attribute.
    fn axes(&self, ctx: &KernelContext<'_>) -> Result<Vec<i64>, KernelError> {
        if self.axes_input
            && let Some(t) = ctx.input(1)
        {
            if t.shape().dims().len() != 1 {
                return Err(KernelError::Invalid("An axes tensor must be a vector tensor.".into()));
            }
            return Ok(t.as_slice::<i64>()?.to_vec());
        }
        Ok(self.axes.clone())
    }

    fn run<V: Value + Send + Sync>(
        &self,
        ctx: &mut KernelContext<'_>,
        input: &Tensor<'_>,
    ) -> Result<(), KernelError> {
        let parallel = ctx.parallel();
        let dims = input.shape().dims();
        let axes = self.axes(ctx)?;
        for &a in &axes {
            handle_negative_axis(a, dims.len().max(1))?;
        }
        let x = input.as_slice::<V>()?;
        // As the original of 1.31.1, `noop_with_empty_axes` with no axes wins over the empty-set reduction.
        if x.is_empty() && !(axes.is_empty() && self.noop_with_empty_axes && !self.is_arg()) {
            return self.empty_set::<V>(ctx, dims, &axes);
        }
        if axes.is_empty() && self.noop_with_empty_axes && !self.is_arg() {
            let out = ctx.required_output(0, *input.shape())?.as_mut_slice::<V>()?;
            for (y, &v) in out.iter_mut().zip(x) {
                let mut agg = Aggregator::new(self.op, 1, v);
                agg.update0(v);
                agg.update(v);
                *y = agg.value();
            }
            return Ok(());
        }
        let shape: Vec<i64> = dims.iter().map(|&d| d as i64).collect();
        let fast =
            optimize_shape_for_fast_reduce(&shape, &axes, self.keepdims, self.noop_with_empty_axes);
        let out_dims: Vec<usize> = fast.output_shape.iter().map(|&d| d as usize).collect();
        let shape = shape_of(&out_dims)?;
        let mut out = if self.is_arg() {
            Out::Indices(ctx.required_output(0, shape)?.as_mut_slice::<i64>()?)
        } else {
            Out::Values(ctx.required_output(0, shape)?.as_mut_slice::<V>()?)
        };
        if fast.kind == FastReduceKind::Empty {
            // A scalar input: its one element.
            let mut agg = Aggregator::new(self.op, 1, x[0]);
            agg.update0(x[0]);
            agg.update(x[0]);
            out.set(0, &agg);
            return Ok(());
        }
        let folded: Vec<usize> = fast.shape.iter().map(|&d| d as usize).collect();
        if fast.axes.len() == folded.len() && !self.is_arg() {
            if let Out::Values(v) = &mut out {
                v[0] = Aggregator::aggall(self.op, x);
            }
            return Ok(());
        }
        self.groups(parallel, x, (fast.kind, &folded), &fast.axes, &mut out);
        Ok(())
    }

    /// Reduces each group of the folded shape `folded` of kind `kind`, whose axes `axes` are reduced, in the order of
    /// the elements; the groups split over the job's threads as the original splits its outputs ([`split_of`]).
    fn groups<V: Value + Send + Sync>(
        &self,
        parallel: &dyn Parallel,
        x: &[V],
        (kind, folded): (FastReduceKind, &[usize]),
        axes: &[i64],
        out: &mut Out<'_, V>,
    ) {
        let reduced: Vec<bool> = (0..folded.len()).map(|d| axes.contains(&(d as i64))).collect();
        let mut strides = vec![1usize; folded.len()];
        for d in (1..folded.len()).rev() {
            strides[d - 1] = strides[d] * folded[d];
        }
        // The offsets of the kept positions (`keep`) or of the reduced ones within a group, in row-major order.
        let offsets = |keep: bool| -> Vec<usize> {
            let mut offsets = vec![0usize];
            for d in 0..folded.len() {
                if reduced[d] != keep {
                    let stride = strides[d];
                    offsets = offsets
                        .iter()
                        .flat_map(|&o| (0..folded[d]).map(move |i| o + i * stride))
                        .collect();
                }
            }
            offsets
        };
        let (bases, within) = (offsets(true), offsets(false));
        let one = |at: usize| {
            let base = bases[at];
            let mut agg = Aggregator::new(self.op, within.len(), x[base + within[0]]);
            if self.op.two_passes() {
                for &w in &within {
                    agg.update0(x[base + w]);
                }
            }
            for &w in &within {
                agg.update(x[base + w]);
            }
            agg
        };
        let element = size_of::<V>();
        let threads = degree_of_parallelism(parallel);
        let (unit, cost) = split_of(self.op, (kind, folded), within.len(), element, threads);
        match out {
            Out::Values(values) => try_parallel_for(parallel, values, unit, &cost, |units, y| {
                for (i, y) in y.iter_mut().enumerate() {
                    *y = one(units.start * unit + i).value();
                }
            }),
            Out::Indices(indices) => {
                try_parallel_for(parallel, indices, unit, &cost, |units, y| {
                    for (i, y) in y.iter_mut().enumerate() {
                        *y = one(units.start * unit + i).arg();
                    }
                })
            }
        }
    }

    /// The original's `check_and_reduce_empty_set_input`: an output of the value of an empty set.
    fn empty_set<V: Value>(
        &self,
        ctx: &mut KernelContext<'_>,
        dims: &[usize],
        axes: &[i64],
    ) -> Result<(), KernelError> {
        let out_dims: Vec<usize> = dims
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| {
                if axes.is_empty() || axes.contains(&(i as i64)) {
                    self.keepdims.then_some(1)
                } else {
                    Some(d)
                }
            })
            .collect();
        let count: usize = out_dims.iter().product();
        let shape = shape_of(&out_dims)?;
        if self.is_arg() {
            ctx.required_output(0, shape)?;
            if count != 0 {
                return Err(KernelError::Invalid(format!(
                    "{:?}: an empty input has no index to give, input shape: {}",
                    self.op,
                    shape_text(dims)
                )));
            }
            return Ok(());
        }
        let fill = self.op.empty::<V>().unwrap_or_else(V::zero);
        ctx.required_output(0, shape)?.as_mut_slice::<V>()?.fill(fill);
        Ok(())
    }
}

impl OpKernel for Reduce {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        match input.dtype() {
            DataType::F32 => self.run::<f32>(ctx, input),
            DataType::F64 => self.run::<f64>(ctx, input),
            DataType::I32 => self.run::<i32>(ctx, input),
            DataType::I64 => self.run::<i64>(ctx, input),
            DataType::I8 => self.run::<i8>(ctx, input),
            DataType::U8 => self.run::<u8>(ctx, input),
            DataType::Bool => self.run::<bool>(ctx, input),
            other => {
                Err(KernelError::Invalid(format!("{:?}: type {other} is not supported", self.op)))
            }
        }
    }
}

/// The definition of a kernel of `op` for `range`, with the element types `types`.
fn def(op: &'static str, range: Range, types: &[DataType]) -> KernelDef {
    let builder = KernelDef::builder(op);
    let builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    builder.type_constraint(T, types).build()
}

/// The reduction of operator `name`.
fn op_of(name: &str, info: &KernelInfo<'_>) -> Result<Op, KernelError> {
    let last = info.attr_int_or("select_last_index", 0)? == 1;
    Ok(match name {
        "ReduceL1" => Op::L1,
        "ReduceL2" => Op::L2,
        "ReduceLogSum" => Op::LogSum,
        "ReduceLogSumExp" => Op::LogSumExp,
        "ReduceMax" => Op::Max,
        "ReduceMean" => Op::Mean,
        "ReduceMin" => Op::Min,
        "ReduceProd" => Op::Prod,
        "ReduceSum" => Op::Sum,
        "ReduceSumSquare" => Op::SumSquare,
        "ArgMax" => Op::ArgMax { last },
        "ArgMin" => Op::ArgMin { last },
        other => return Err(KernelError::Invalid(format!("{other} is not a reduction"))),
    })
}

fn create_reduce(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let node = info.node();
    let op = op_of(&node.op_type, info)?;
    let version = node.version;
    let axes_since = if op == Op::Sum { 13 } else { 18 };
    let axes = match op {
        Op::ArgMax { .. } | Op::ArgMin { .. } => vec![info.attr_int_or("axis", 0)?],
        _ if info.attribute("axes").is_some() => info.attr_ints("axes")?.to_vec(),
        _ => Vec::new(),
    };
    Ok(Box::new(Reduce {
        op,
        axes,
        keepdims: info.attr_int_or("keepdims", 1)? == 1,
        noop_with_empty_axes: info.attr_int_or("noop_with_empty_axes", 0)? == 1,
        axes_input: version >= axes_since,
    }))
}

const F_I: &[DataType] = &[DataType::F32, DataType::F64, DataType::I32, DataType::I64];
const F_I_8: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I32, DataType::I64, DataType::I8, DataType::U8];
const F_I_8_B: &[DataType] = &[
    DataType::Bool,
    DataType::F32,
    DataType::F64,
    DataType::I32,
    DataType::I64,
    DataType::I8,
    DataType::U8,
];

/// The kernels of the reductions: operator, version range and element types, as the original registers them.
const KERNELS: &[(&str, Range, &[DataType])] = &[
    ("ReduceL1", (1, Some(10)), F_I),
    ("ReduceL1", (11, Some(12)), F_I),
    ("ReduceL1", (13, Some(17)), F_I),
    ("ReduceL1", (18, None), F_I),
    ("ReduceL2", (1, Some(10)), F_I),
    ("ReduceL2", (11, Some(12)), F_I),
    ("ReduceL2", (13, Some(17)), F_I),
    ("ReduceL2", (18, None), F_I),
    ("ReduceLogSum", (1, Some(10)), F_I),
    ("ReduceLogSum", (11, Some(12)), F_I),
    ("ReduceLogSum", (13, Some(17)), F_I),
    ("ReduceLogSum", (18, None), F_I),
    ("ReduceLogSumExp", (1, Some(10)), F_I),
    ("ReduceLogSumExp", (11, Some(12)), F_I),
    ("ReduceLogSumExp", (13, Some(17)), F_I),
    ("ReduceLogSumExp", (18, None), F_I),
    ("ReduceMax", (1, Some(10)), F_I),
    ("ReduceMax", (11, Some(11)), F_I),
    ("ReduceMax", (12, Some(12)), F_I_8),
    ("ReduceMax", (13, Some(17)), F_I_8),
    ("ReduceMax", (18, Some(19)), F_I_8),
    ("ReduceMax", (20, None), F_I_8_B),
    ("ReduceMean", (1, Some(10)), F_I),
    ("ReduceMean", (11, Some(12)), F_I),
    ("ReduceMean", (13, Some(17)), F_I),
    ("ReduceMean", (18, None), F_I),
    ("ReduceMin", (1, Some(10)), F_I),
    ("ReduceMin", (11, Some(11)), F_I),
    ("ReduceMin", (12, Some(12)), F_I_8),
    ("ReduceMin", (13, Some(17)), F_I_8),
    ("ReduceMin", (18, Some(19)), F_I_8),
    ("ReduceMin", (20, None), F_I_8_B),
    ("ReduceProd", (1, Some(10)), F_I),
    ("ReduceProd", (11, Some(12)), F_I),
    ("ReduceProd", (13, Some(17)), F_I),
    ("ReduceProd", (18, None), F_I),
    ("ReduceSum", (1, Some(10)), F_I),
    ("ReduceSum", (11, Some(12)), F_I),
    ("ReduceSum", (13, None), F_I),
    ("ReduceSumSquare", (1, Some(10)), F_I),
    ("ReduceSumSquare", (11, Some(12)), F_I),
    ("ReduceSumSquare", (13, Some(17)), F_I),
    ("ReduceSumSquare", (18, None), F_I),
    ("ArgMax", (1, Some(10)), F_I_8),
    ("ArgMax", (11, Some(12)), F_I_8),
    ("ArgMax", (13, None), F_I_8),
    ("ArgMin", (1, Some(10)), F_I_8),
    ("ArgMin", (11, Some(12)), F_I_8),
    ("ArgMin", (13, None), F_I_8),
];

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &(op, range, types) in KERNELS {
        registry.register(def(op, range, types), create_reduce)?;
    }
    cumulative::register(registry)
}
