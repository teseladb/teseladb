// Origin: e08ad90d6edf36bc68b08a803b84bbc9b87df7d8ed3652be487c7109e44a6e75
// Origin: eb4da8ed634a877b9f464be71fa28fdeeea23d8a276b01101d263cb640e42e4c
//! OneHot (026 T244, FR-117), from the original's kernel on the CPU (`onehot` of `core/providers/cpu/tensor`): for
//! indices of rank 1 or more, a scalar depth (or a vector of one element) and two values, off and on, the output adds a
//! dimension of `depth` at `axis` (-1 by default, counted from the end of the output's rank) and holds the on value
//! where the index equals the position along it and the off value elsewhere. A negative index counts from `depth`; an
//! index out of range gives the off value. A depth below 1 is refused, and so is an output whose number of elements
//! overflows int64, before it is allocated. The original computes the output with an Eigen generator; here it is a
//! loop over the prefix, depth and suffix of the axis. The kernels are those of the original's registration, one per
//! combination of the types of indices, values and depth, strings out.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, def, shape_of};

const RANGES: &[Range] = &[(9, Some(10)), (11, None)];

/// The combinations of the original's registration: indices, values (the output) and depth.
const TYPES: &[(DataType, DataType, DataType)] = &[
    (DataType::I64, DataType::I64, DataType::I64),
    (DataType::F32, DataType::I64, DataType::I64),
    (DataType::I64, DataType::F32, DataType::I64),
    (DataType::I32, DataType::F32, DataType::I32),
    (DataType::I32, DataType::F32, DataType::F32),
    (DataType::F32, DataType::F32, DataType::F32),
    (DataType::I64, DataType::I32, DataType::F32),
    (DataType::I64, DataType::F32, DataType::F32),
    (DataType::I64, DataType::F32, DataType::I32),
];

/// An element type of the indices: adjusted by depth when negative and compared with a position along the depth, as
/// the original compares them in its generator.
trait OneHotIndex: Element {
    fn adjusted(self, depth: i64) -> Self;
    fn is_position(self, position: i64) -> bool;
}

impl OneHotIndex for i64 {
    fn adjusted(self, depth: i64) -> i64 {
        if self < 0 { self.wrapping_add(depth) } else { self }
    }
    fn is_position(self, position: i64) -> bool {
        self == position
    }
}

impl OneHotIndex for i32 {
    fn adjusted(self, depth: i64) -> i32 {
        // The original adds the depth cast to the type of the indices.
        if self < 0 { self.wrapping_add(depth as i32) } else { self }
    }
    fn is_position(self, position: i64) -> bool {
        i64::from(self) == position
    }
}

impl OneHotIndex for f32 {
    fn adjusted(self, depth: i64) -> f32 {
        if self < 0.0 { self + depth as f32 } else { self }
    }
    fn is_position(self, position: i64) -> bool {
        // The original compares the float with the position converted to float.
        self == position as f32
    }
}

/// The depth as int64, cast as the original casts a depth of another type.
fn depth_of(depth: &Tensor<'_>) -> Result<i64, KernelError> {
    Ok(match depth.dtype() {
        DataType::I64 => depth.as_slice::<i64>()?[0],
        DataType::I32 => i64::from(depth.as_slice::<i32>()?[0]),
        _ => depth.as_slice::<f32>()?[0] as i64,
    })
}

/// The kernel of OneHot: its attribute `axis`.
struct OneHot {
    axis: i64,
}

fn create_one_hot(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(OneHot { axis: info.attr_int_or("axis", -1)? }))
}

/// The original's `ValidateInputs`: a scalar depth (rank 0, or one dimension of 1) and a vector of two values.
fn validate(depth: &Tensor<'_>, values: &Tensor<'_>) -> Result<(), KernelError> {
    let depth_dims = depth.shape().dims();
    if !(depth_dims.is_empty() || depth_dims == [1]) {
        return Err(KernelError::Invalid("Invalid argument for depth; it's not a scalar.".into()));
    }
    if !(values.shape().rank() == 1 && values.len() == 2) {
        return Err(KernelError::Invalid(
            "Invalid argument for values; either it's rank is more than 1 or it has more than 2 elements".into(),
        ));
    }
    Ok(())
}

/// The original's `PrepareOutputShape`: the output dimensions, and the number of indices from the axis on (the
/// suffix), 0 when a dimension before the axis is 0.
fn output_shape(dims: &[usize], depth: i64, axis: i64) -> Result<(Vec<usize>, usize), KernelError> {
    if dims.is_empty() {
        return Err(KernelError::Invalid("OneHot: indices tensor must have rank >= 1.".into()));
    }
    let rank = dims.len() as i64 + 1;
    if axis < -rank || axis >= rank {
        return Err(KernelError::Invalid(format!(
            "axis {axis} is not in valid range [-{rank},{}]",
            rank - 1
        )));
    }
    let axis = if axis < 0 { axis + rank } else { axis } as usize;
    // Every dimension of a tensor fits in int64.
    let mut out: Vec<i64> = dims.iter().map(|&d| d as i64).collect();
    out.insert(axis, depth);
    let mut total: i64 = 1;
    for &dim in &out {
        if dim > 0 && total > i64::MAX / dim {
            return Err(KernelError::Invalid(format!(
                "OneHot: output tensor size would overflow for the given indices shape and depth \
                 value ({depth})."
            )));
        }
        total *= dim;
    }
    let prefix: usize = dims[..axis].iter().product();
    let suffix = dims.iter().product::<usize>().checked_div(prefix).unwrap_or(0);
    // Within int64 and positive, as the product of all of them is.
    Ok((out.iter().map(|&d| d as usize).collect(), suffix))
}

/// Writes the output of `prefix` by `depth` by `suffix`: on where the adjusted index equals the depth position.
fn one_hot<I: OneHotIndex, V: Element>(
    indices: &Tensor<'_>,
    values: &Tensor<'_>,
    output: &mut Tensor<'static>,
    depth: usize,
    suffix: usize,
) -> Result<(), KernelError> {
    let adjusted: Vec<I> =
        indices.as_slice::<I>()?.iter().map(|&i| i.adjusted(depth as i64)).collect();
    let values = values.as_slice::<V>()?;
    let (off, on) = (values[0], values[1]);
    let output = output.as_mut_slice::<V>()?;
    if suffix == 0 {
        return Ok(());
    }
    for (block, out) in output.chunks_exact_mut(depth * suffix).enumerate() {
        let row = &adjusted[block * suffix..(block + 1) * suffix];
        for (position, line) in out.chunks_exact_mut(suffix).enumerate() {
            for (value, &index) in line.iter_mut().zip(row) {
                *value = if index.is_position(position as i64) { on } else { off };
            }
        }
    }
    Ok(())
}

/// [`one_hot`] for indices `I` and the element type of the values.
fn one_hot_of<I: OneHotIndex>(
    indices: &Tensor<'_>,
    values: &Tensor<'_>,
    output: &mut Tensor<'static>,
    depth: usize,
    suffix: usize,
) -> Result<(), KernelError> {
    match values.dtype() {
        DataType::I64 => one_hot::<I, i64>(indices, values, output, depth, suffix),
        DataType::I32 => one_hot::<I, i32>(indices, values, output, depth, suffix),
        _ => one_hot::<I, f32>(indices, values, output, depth, suffix),
    }
}

impl OpKernel for OneHot {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let indices = ctx.required_input(0)?;
        let (depth, values) = (ctx.required_input(1)?, ctx.required_input(2)?);
        validate(depth, values)?;
        let depth = depth_of(depth)?;
        if depth <= 0 {
            return Err(KernelError::Invalid("Depth is negative.".into()));
        }
        let (out, suffix) = output_shape(indices.shape().dims(), depth, self.axis)?;
        let output = ctx.required_output(0, shape_of(&out)?)?;
        // Within the output's dimensions, so within usize.
        let depth = depth as usize;
        match indices.dtype() {
            DataType::I64 => one_hot_of::<i64>(indices, values, output, depth, suffix),
            DataType::I32 => one_hot_of::<i32>(indices, values, output, depth, suffix),
            _ => one_hot_of::<f32>(indices, values, output, depth, suffix),
        }
    }
}

/// Registers the kernels of OneHot.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        for &(indices, values, depth) in TYPES {
            let constraints: &[(&str, &[DataType])] =
                &[("T1", &[indices]), ("T2", &[depth]), ("T3", &[values])];
            registry.register(def("OneHot", range, constraints), create_one_hot)?;
        }
    }
    Ok(())
}
