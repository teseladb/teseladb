// Origin: 33f71b7e56bd50ae7dcabeeac82a9c14aebcbd22c1b23347f2df3b1118a52c69
// Origin: 694bf410c82131c2a62d0e83fdb128d04d3a2b1966aa27e0668dff891d894bbd
// Origin: 05cab1cb79e8c191c13fa32be6ea554109bdf9e254f3cadff581a520746a073c
// Origin: d65a6a2ae6ba6922229ba2321992a2e010fcf5ca3e9f710405a63821f23b99f0
// Origin: 47edb06b6d2acf13747003dce1470e78cb5d64fbf8c52568e4c1f5f137cad3ed
//! Concat and Split (026 T244, FR-117), from the original's kernels on the CPU (`concat`, `concatbase` and `split`
//! of `core/providers/cpu/tensor`).
//!
//! Concat joins its inputs along `axis`: the first input with elements sets the rank and the other dimensions, and
//! the inputs without elements are not checked, as the original. Split cuts its input along `axis` into its outputs:
//! by the sizes of `split` (the attribute up to opset 12, the second input from 13), into `num_outputs` parts of the
//! rounded-up size with the rest in the last (from opset 18), or into equal parts.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::reshape::handle_negative_axis;
use super::{Range, T, as_i64, def, shape_of};

const CONCAT_RANGES: &[Range] = &[(4, Some(10)), (11, Some(12)), (13, None)];
const SPLIT_RANGES: &[Range] = &[(2, Some(10)), (11, Some(12)), (13, Some(17)), (18, None)];

/// `dims` as the original prints a shape.
fn shape_text(dims: &[usize]) -> String {
    let dims: Vec<String> = dims.iter().map(ToString::to_string).collect();
    format!("{{{}}}", dims.join(","))
}

/// The kernel of Concat: its attribute `axis`.
struct Concat {
    axis: i64,
}

/// The original's `ConcatBase::PrepareForCompute`: the output's dimensions and the axis, or the reason the inputs do
/// not join.
pub(crate) fn concat_shape(
    inputs: &[&Tensor<'_>],
    axis: i64,
) -> Result<(Vec<usize>, usize), KernelError> {
    let reference = inputs.iter().position(|t| !t.is_empty()).unwrap_or(0);
    let reference_dims = inputs[reference].shape().dims();
    let rank = reference_dims.len();
    if rank == 0 {
        return Err(KernelError::Invalid("Cannot concatenate scalars".into()));
    }
    let axis = handle_negative_axis(axis, as_i64(rank)?)? as usize;
    for input in inputs.iter().skip(reference + 1).filter(|t| !t.is_empty()) {
        let dims = input.shape().dims();
        if dims.len() != rank {
            return Err(KernelError::Invalid(format!(
                "Ranks of input data are different, cannot concatenate them. expected rank: {rank} got: {}",
                dims.len()
            )));
        }
        for (i, (&d, &r)) in dims.iter().zip(reference_dims).enumerate() {
            if i != axis && d != r {
                return Err(KernelError::Invalid(format!(
                    "Non concat axis dimensions must match: Axis {i} has mismatched dimensions of {d} and {r}"
                )));
            }
        }
    }
    let mut out = reference_dims.to_vec();
    out[axis] = inputs.iter().map(|t| t.shape().dims().get(axis).copied().unwrap_or(0)).sum();
    Ok((out, axis))
}

/// Copies each input's run along the axis, for each index before it, into `output`.
fn concat_typed<E: Element>(
    inputs: &[&Tensor<'_>],
    output: &mut Tensor<'static>,
    axis: usize,
) -> Result<(), KernelError> {
    let out_dims = output.shape().dims().to_vec();
    let inner: usize = out_dims[axis + 1..].iter().product();
    let outer: usize = out_dims[..axis].iter().product();
    let sources: Vec<(&[E], usize)> = inputs
        .iter()
        .filter(|t| !t.is_empty())
        .map(|t| Ok((t.as_slice::<E>()?, t.shape().dims()[axis] * inner)))
        .collect::<Result<_, KernelError>>()?;
    let y = output.as_mut_slice::<E>()?;
    let mut at = 0;
    for o in 0..outer {
        for &(x, run) in &sources {
            y[at..at + run].copy_from_slice(&x[o * run..(o + 1) * run]);
            at += run;
        }
    }
    Ok(())
}

impl OpKernel for Concat {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        if ctx.input_count() == 0 {
            return Err(KernelError::Invalid("Must have 1 or more inputs".into()));
        }
        let inputs: Vec<&Tensor<'_>> =
            (0..ctx.input_count()).map(|i| ctx.required_input(i)).collect::<Result<_, _>>()?;
        let (out_dims, axis) = concat_shape(&inputs, self.axis)?;
        let dtype = inputs[0].dtype();
        if inputs.iter().any(|t| t.dtype() != dtype) {
            return Err(KernelError::Invalid("Data type mismatch".into()));
        }
        let output = ctx.required_output(0, shape_of(&out_dims)?)?;
        if output.is_empty() {
            return Ok(());
        }
        with_element!(dtype, E => concat_typed::<E>(&inputs, output, axis))
    }
}

fn create_concat(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let axis = info
        .attr_int("axis")
        .map_err(|_| KernelError::Invalid("Must have valid 'axis' attribute".into()))?;
    Ok(Box::new(Concat { axis }))
}

/// The kernel of Split: its attributes `axis`, `split` and `num_outputs`.
struct Split {
    axis: i64,
    split: Vec<i64>,
    num_outputs: Option<i64>,
}

impl Split {
    /// The original's `SplitBase::PrepareForCompute`: the axis and the size of each output along it.
    fn sizes(
        &self,
        dims: &[usize],
        outputs: usize,
        split: Vec<i64>,
    ) -> Result<(usize, Vec<usize>), KernelError> {
        let axis = handle_negative_axis(self.axis, as_i64(dims.len())?)? as usize;
        let dim = as_i64(dims[axis])?;
        let count = as_i64(outputs)?;
        let mut sizes = split;
        if let Some(n) = self.num_outputs {
            if n > dim {
                return Err(KernelError::Invalid(format!(
                    "Invalid num_outputs value of {n}. Size of dimension being split is {dim}"
                )));
            }
            let size = (dim + count - 1) / count.max(1);
            let remainder = if size == 0 { 0 } else { dim % size };
            sizes = vec![size; outputs];
            if let Some(last) = sizes.last_mut()
                && remainder != 0
            {
                *last = remainder;
            }
        }
        let text = || shape_text(dims);
        if sizes.is_empty() {
            if count == 0 || dim % count != 0 {
                return Err(KernelError::Invalid(format!(
                    "Input cannot be split evenly on selected axis. Input shape={} Axis={} NumOutputs={count}",
                    text(),
                    self.axis
                )));
            }
            sizes = vec![dim / count; outputs];
        }
        // The original's walk of 1.31.1: each size is checked against what is left of the axis, so no sum overflows.
        let mut remaining = dim;
        for &s in &sizes {
            if s < 0 {
                return Err(KernelError::Invalid(
                    "Invalid negative value in 'split'. All split sizes must be >= 0.".into(),
                ));
            }
            if s > remaining {
                return Err(KernelError::Invalid(format!(
                    "Invalid value in 'split'. Split size {s} exceeds the remaining size of the selected axis, \
                     {remaining}."
                )));
            }
            remaining -= s;
        }
        let sum = dim - remaining;
        if sizes.len() != outputs || remaining != 0 {
            return Err(KernelError::Invalid(format!(
                "Cannot split using values in 'split' attribute. Axis={} Input shape={} NumOutputs={count} Num \
                 entries in 'split' (must equal number of outputs) was {} Sum of sizes in 'split' (must equal size of \
                 selected axis) was {sum}",
                self.axis,
                text(),
                sizes.len()
            )));
        }
        let sizes = sizes.iter().map(|&s| s as usize).collect();
        Ok((axis, sizes))
    }
}

fn split_typed<E: Element>(
    ctx: &mut KernelContext<'_>,
    input: &Tensor<'_>,
    axis: usize,
    sizes: &[usize],
) -> Result<(), KernelError> {
    let dims = input.shape().dims();
    let inner: usize = dims[axis + 1..].iter().product();
    let outer: usize = dims[..axis].iter().product();
    let row = dims[axis] * inner;
    let x = input.as_slice::<E>()?;
    let mut start = 0;
    for (i, &size) in sizes.iter().enumerate() {
        let mut out_dims = dims.to_vec();
        out_dims[axis] = size;
        let run = size * inner;
        if let Some(output) = ctx.output(i, shape_of(&out_dims)?)? {
            let y = output.as_mut_slice::<E>()?;
            for o in 0..outer {
                let from = o * row + start;
                y[o * run..(o + 1) * run].copy_from_slice(&x[from..from + run]);
            }
        }
        start += run;
    }
    Ok(())
}

impl OpKernel for Split {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let split = match ctx.input(1) {
            Some(split) => {
                if split.shape().rank() != 1 {
                    return Err(KernelError::Invalid(
                        "The split tensor must be a vector tensor.".into(),
                    ));
                }
                let values = split.as_slice::<i64>()?.to_vec();
                if values.iter().any(|&v| v < 0) {
                    return Err(KernelError::Invalid(
                        "Invalid value in 'split' input. All values must be >= 0.".into(),
                    ));
                }
                values
            }
            None => self.split.clone(),
        };
        let (axis, sizes) = self.sizes(input.shape().dims(), ctx.output_count(), split)?;
        with_element!(input.dtype(), E => split_typed::<E>(ctx, input, axis, &sizes))
    }
}

fn create_split(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let axis = info.attr_int_or("axis", 0)?;
    let split = match info.attribute("split") {
        Some(_) if info.input_count() == 1 => info.attr_ints("split")?.to_vec(),
        _ => Vec::new(),
    };
    if split.iter().any(|&v| v < 0) {
        return Err(KernelError::Invalid(
            "Invalid value in 'split' attribute. All values must be > 0".into(),
        ));
    }
    let num_outputs = match info.attribute("num_outputs") {
        Some(_) if info.node().version >= 18 => Some(info.attr_int("num_outputs")?),
        _ => None,
    };
    if let Some(n) = num_outputs {
        // The format's check of the attribute, which rejects the model when it loads.
        if n < 1 {
            return Err(KernelError::Invalid(
                "Attribute `num_outputs` value cannot be lower than 1".into(),
            ));
        }
        if info.input_count() == 2 {
            return Err(KernelError::Invalid(
                "If 'num_outputs' is specified, the 'split' input should not be provided.".into(),
            ));
        }
    }
    Ok(Box::new(Split { axis, split, num_outputs }))
}

/// Registers the kernels of Concat and Split.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in CONCAT_RANGES {
        registry.register(def("Concat", range, &[(T, &DataType::ALL)]), create_concat)?;
    }
    for &range in SPLIT_RANGES {
        registry.register(def("Split", range, &[(T, &DataType::ALL)]), create_split)?;
    }
    Ok(())
}
