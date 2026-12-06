// Origin: 8010887f73b8d72ddb1971221237809766b4502f8fd442d215779fc0f972dfdb
// Origin: 728a5409f5ac8621c9781cfa72c3d5b6e12b540234983750a5ecd07319075c7b
// Origin: 50233a6e6e4502ab319158223f868131f95c578a03747f7324a49d9f62746d90
// Origin: 1db445d668af344758d5e54daf38d7e85602ddca30f9907b256474bac86a726a
//! Slice (026 T244, FR-117), from the original's kernel on the CPU (`slice`, `slice_helper` and
//! `slice_compute_metadata` of `core/providers/cpu/tensor`). Up to opset 9 the starts, ends and optional axes are
//! attributes; from opset 10 they are inputs of int32 or int64, with optional axes and steps. Each axis not named keeps
//! its whole dimension. A negative axis counts from the rank; an axis out of the rank or named twice is refused. A
//! negative start or end counts from the dimension and both are clamped to it, a start to `dim - 1` and an end to -1
//! when the step is negative, and an end of the int32 or int64 maximum means the end of the dimension in the step's
//! direction. A step of 0 is refused and a step beyond the dimension is clamped to it. Each output dimension is
//! `ceil((end - start) / step)`, 0 when negative, and every input index the output reads is checked against its axis
//! before the copy (contracts/graph-runtime.md, «Ejecución»). The original coalesces axes copied whole and copies the
//! innermost contiguous run at once; the copy here walks the output's index with the innermost axis as a strided run.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, T, def, shape_of};

/// The type constraint of the bounds from opset 10.
const TIND: &str = "Tind";

const DYNAMIC_RANGES: &[Range] = &[(10, Some(10)), (11, Some(12)), (13, None)];

/// Where a slice starts on each axis, its step and its output dimension.
pub(super) struct Plan {
    pub(super) starts: Vec<i64>,
    pub(super) steps: Vec<i64>,
    pub(super) out: Vec<usize>,
}

/// The axes of the bounds: `raw` or, when empty, the first `count` axes.
fn axes_of(raw: &[i64], count: usize) -> Vec<i64> {
    if raw.is_empty() { (0..count as i64).collect() } else { raw.to_vec() }
}

/// The axis `axis` counted from `rank` when negative, refused out of the rank or when already in `seen`.
fn checked_axis(
    axis: i64,
    rank: usize,
    seen: &mut [bool],
    message: impl Fn() -> String,
) -> Result<usize, KernelError> {
    let rank_i = rank as i64;
    let axis = if axis < 0 { axis + rank_i } else { axis };
    if axis < 0 || axis >= rank_i {
        return Err(KernelError::Invalid(message()));
    }
    let axis = axis as usize;
    if seen[axis] {
        return Err(KernelError::Invalid("'axes' has duplicates".into()));
    }
    seen[axis] = true;
    Ok(axis)
}

/// The plan of Slice up to opset 9 (the original's `PrepareForComputeHelper` without steps).
fn plan_without_steps(
    dims: &[usize],
    starts: &[i64],
    ends: &[i64],
    axes: &[i64],
) -> Result<Plan, KernelError> {
    let rank = dims.len();
    let mut plan = Plan { starts: vec![0; rank], steps: vec![1; rank], out: dims.to_vec() };
    let mut seen = vec![false; rank];
    for (k, &raw_axis) in axes_of(axes, starts.len()).iter().enumerate() {
        let r = rank as i64;
        let axis = checked_axis(raw_axis, rank, &mut seen, || {
            format!("axis {raw_axis} is not in valid range [-{r},{}]", r - 1)
        })?;
        // Every dimension of a tensor fits in int64.
        let dim = dims[axis] as i64;
        let start = if starts[k] < 0 { starts[k].saturating_add(dim) } else { starts[k] };
        let end = if ends[k] < 0 { ends[k].saturating_add(dim) } else { ends[k] };
        let (start, end) = (start.clamp(0, dim), end.clamp(0, dim));
        plan.starts[axis] = start;
        plan.out[axis] = (end - start).max(0) as usize;
    }
    Ok(plan)
}

/// The plan of Slice from opset 10 (the original's `PrepareForComputeHelper` with steps).
fn plan_with_steps(
    dims: &[usize],
    starts: &[i64],
    ends: &[i64],
    axes: &[i64],
    steps: &[i64],
) -> Result<Plan, KernelError> {
    let rank = dims.len();
    let mut plan = Plan { starts: vec![0; rank], steps: vec![1; rank], out: dims.to_vec() };
    let mut seen = vec![false; rank];
    for (k, &raw_axis) in axes_of(axes, starts.len()).iter().enumerate() {
        let axis = checked_axis(raw_axis, rank, &mut seen, || {
            "'axes' has an axis outside of the tensor dimension count".into()
        })?;
        let step = steps.get(k).copied().unwrap_or(1);
        if step == 0 {
            return Err(KernelError::Invalid("'step' value cannot be 0".into()));
        }
        let dim = dims[axis] as i64;
        if dim == 0 {
            plan.steps[axis] = step;
            plan.out[axis] = 0;
            continue;
        }
        let step = step.clamp(-dim, dim);
        plan.steps[axis] = step;
        let start = if starts[k] < 0 { starts[k].saturating_add(dim) } else { starts[k] };
        let start = if step < 0 { start.clamp(0, dim - 1) } else { start.clamp(0, dim) };
        let end = ends[k];
        let end = if end == i64::from(i32::MAX) || end == i64::MAX {
            if step < 0 { -1 } else { dim }
        } else {
            let end = if end < 0 { end.saturating_add(dim) } else { end };
            if step < 0 { end.clamp(-1, dim) } else { end.clamp(0, dim) }
        };
        plan.starts[axis] = start;
        // ceil((end - start) / step) in integers, as -floor(-n / d) with d > 0: end and start differ by at most
        // dim + 1, so nothing overflows.
        let (n, d) = if step > 0 { (end - start, step) } else { (start - end, -step) };
        let count = -(-n).div_euclid(d);
        plan.out[axis] = count.max(0) as usize;
    }
    Ok(plan)
}

/// Checks every index the plan reads against its axis: the first and the last of each axis with an output.
pub(super) fn check_indices(dims: &[usize], plan: &Plan) -> Result<(), KernelError> {
    for (axis, &count) in plan.out.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let (first, step) = (plan.starts[axis], plan.steps[axis]);
        let last = first + (count as i64 - 1) * step;
        let dim = dims[axis] as i64;
        if !(0..dim).contains(&first) || !(0..dim).contains(&last) {
            return Err(KernelError::Invalid(format!(
                "Slice: index {last} of axis {axis} is outside its dimension {dim}"
            )));
        }
    }
    Ok(())
}

/// Copies the elements the plan selects from `x` of `dims` into `y`.
fn slice<E: Element>(
    x: &Tensor<'_>,
    dims: &[usize],
    plan: &Plan,
    y: &mut Tensor<'static>,
) -> Result<(), KernelError> {
    let (x, y) = (x.as_slice::<E>()?, y.as_mut_slice::<E>()?);
    let rank = dims.len();
    if y.is_empty() {
        return Ok(());
    }
    let mut strides = vec![1i64; rank];
    for k in (0..rank - 1).rev() {
        strides[k] = strides[k + 1] * dims[k + 1] as i64;
    }
    let inner = plan.out[rank - 1];
    let inner_step = plan.steps[rank - 1];
    let mut index = vec![0usize; rank - 1];
    for row in y.chunks_exact_mut(inner) {
        let base: i64 = (0..rank)
            .map(|k| {
                let i = if k < rank - 1 { index[k] as i64 } else { 0 };
                (plan.starts[k] + i * plan.steps[k]) * strides[k]
            })
            .sum();
        // Checked against each axis by check_indices, so every offset is within the input.
        for (j, value) in row.iter_mut().enumerate() {
            *value = x[(base + j as i64 * inner_step) as usize];
        }
        for k in (0..rank - 1).rev() {
            index[k] += 1;
            if index[k] < plan.out[k] {
                break;
            }
            index[k] = 0;
        }
    }
    Ok(())
}

/// Runs the plan on input 0 of `ctx`.
fn run(ctx: &mut KernelContext<'_>, dims: &[usize], plan: &Plan) -> Result<(), KernelError> {
    check_indices(dims, plan)?;
    let x = ctx.required_input(0)?;
    let dtype = x.dtype();
    let y = ctx.required_output(0, shape_of(&plan.out)?)?;
    with_element!(dtype, E => slice::<E>(x, dims, plan, y))
}

/// The dimensions of input 0 of `ctx`, refused for a scalar.
fn input_dims(ctx: &KernelContext<'_>) -> Result<Vec<usize>, KernelError> {
    let dims = ctx.required_input(0)?.shape().dims().to_vec();
    if dims.is_empty() {
        return Err(KernelError::Invalid("Cannot slice scalars".into()));
    }
    Ok(dims)
}

/// The kernel of Slice up to opset 9: its attributes.
struct Slice1 {
    starts: Vec<i64>,
    ends: Vec<i64>,
    axes: Vec<i64>,
}

fn create_slice1(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let missing = || KernelError::Invalid("Missing or invalid starts and ends attribute".into());
    let starts = info.attr_ints("starts").map_err(|_| missing())?.to_vec();
    let ends = info.attr_ints("ends").map_err(|_| missing())?.to_vec();
    if starts.len() != ends.len() {
        return Err(missing());
    }
    let axes = match info.attribute("axes") {
        Some(_) => info.attr_ints("axes")?.to_vec(),
        None => Vec::new(),
    };
    if !axes.is_empty() && axes.len() != starts.len() {
        return Err(KernelError::Invalid(
            "Invalid axes attribute, axes attribute (if present) should have the same size as starts/ends \
             attributes"
                .into(),
        ));
    }
    Ok(Box::new(Slice1 { starts, ends, axes }))
}

impl OpKernel for Slice1 {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dims = input_dims(ctx)?;
        let plan = plan_without_steps(&dims, &self.starts, &self.ends, &self.axes)?;
        run(ctx, &dims, &plan)
    }
}

/// The values of a bound as int64, from int32 or int64.
fn bound_values(tensor: &Tensor<'_>) -> Result<Vec<i64>, KernelError> {
    match tensor.dtype() {
        DataType::I32 => Ok(tensor.as_slice::<i32>()?.iter().map(|&v| i64::from(v)).collect()),
        DataType::I64 => Ok(tensor.as_slice::<i64>()?.to_vec()),
        other => Err(KernelError::Invalid(format!(
            "Data type for starts and ends inputs' is not supported in this build. Got {other}"
        ))),
    }
}

/// The kernel of Slice from opset 10, and of DynamicSlice.
struct Slice10;

/// The kernel of Slice from opset 10 (the original's `Slice10`), which DynamicSlice of the old experimental set also
/// runs.
///
/// # Errors
///
/// None: the kernel reads no attribute.
pub(crate) fn create_slice10(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Slice10))
}

impl OpKernel for Slice10 {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dims = input_dims(ctx)?;
        let (starts, ends) = (ctx.required_input(1)?, ctx.required_input(2)?);
        let (axes, steps) = (ctx.input(3), ctx.input(4));
        let invalid = |m: &str| Err(KernelError::Invalid(m.into()));
        if starts.shape().rank() != 1 {
            return invalid("Starts must be a 1-D array");
        }
        if ends.shape().rank() != 1 {
            return invalid("Ends must be a 1-D array");
        }
        if starts.shape() != ends.shape() {
            return invalid("Starts and ends shape mismatch");
        }
        if axes.is_some_and(|a| a.shape() != starts.shape()) {
            return invalid("Starts and axes shape mismatch");
        }
        if steps.is_some_and(|s| s.shape() != starts.shape()) {
            return invalid("Starts and steps shape mismatch");
        }
        let optional = |t: Option<&Tensor<'_>>| t.map_or(Ok(Vec::new()), bound_values);
        let plan = plan_with_steps(
            &dims,
            &bound_values(starts)?,
            &bound_values(ends)?,
            &optional(axes)?,
            &optional(steps)?,
        )?;
        run(ctx, &dims, &plan)
    }
}

/// Registers the kernels of Slice.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let indices: &[DataType] = &[DataType::I32, DataType::I64];
    registry.register(def("Slice", (1, Some(9)), &[(T, &DataType::ALL)]), create_slice1)?;
    for &range in DYNAMIC_RANGES {
        registry.register(
            def("Slice", range, &[(T, &DataType::ALL), (TIND, indices)]),
            create_slice10,
        )?;
    }
    Ok(())
}
