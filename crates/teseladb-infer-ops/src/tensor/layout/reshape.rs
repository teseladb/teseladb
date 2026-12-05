// Origin: 38cd50e7abf5d06381e984ccf4b6752345d19200da6cf34591720c60dfca5bf0
// Origin: 468f52e72914c927ad36790f19bb8ec7f9249f684e7baf83e7f06ad05f96658c
// Origin: cf9267074187b4b5fd72c284cf379a9870a2f84f463362f4f9e470bf0b8b036d
// Origin: 3545ddd9d3aa605dc65ee3cf476b6e29654a204fc348adcdaa0ee3339d0d2146
// Origin: 6d43fb98c6e7aa48126d9452e8b8504547436badb610a4a30bf9401ec0d8085a
// Origin: 7865a7181ada3beec60bb2b1743506e19634f30441cdd707b1867f4fb19797b3
// Origin: 0bb4ff25b4a2ea8accf79d3b6f87c81212edff0b52b23adf4bb0b70d4d4674ad
//! Reshape, Squeeze and Unsqueeze (026 T244, FR-117), from the original's kernels on the CPU (`reshape`, `squeeze`
//! and `unsqueeze` of `core/providers/cpu/tensor`): each one computes the shape of its output and copies its input.
//!
//! Reshape takes the requested shape from its second input: a -1 is the dimension that keeps the number of elements,
//! at most one of them; a 0 copies the input's dimension at its place unless `allowzero` is 1 (from opset 14), when it
//! is a dimension of size 0. Squeeze removes the dimensions of size 1 that `axes` names (the attribute up to opset 12,
//! the second input from 13), or every one when there are none, and refuses an axis whose size is not 1. Unsqueeze
//! inserts a dimension of size 1 at each axis of the output, and refuses an axis named twice.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};

use super::{Range, T, as_i64, copy_elements, def, shape_of};

const RESHAPE_RANGES: &[Range] = &[
    (5, Some(12)),
    (13, Some(13)),
    (14, Some(18)),
    (19, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
    (25, None),
];
const SQUEEZE_RANGES: &[Range] = &[
    (1, Some(10)),
    (11, Some(12)),
    (13, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
    (25, None),
];

/// `axis` counted from the end of `rank` when negative, refused outside `[-rank, rank - 1]`, as the original's
/// `HandleNegativeAxis`.
pub(super) fn handle_negative_axis(axis: i64, rank: i64) -> Result<i64, KernelError> {
    if axis < -rank || axis > rank - 1 {
        return Err(KernelError::Invalid(format!(
            "axis {axis} is not in valid range [-{rank},{}]",
            rank - 1
        )));
    }
    Ok(if axis < 0 { axis + rank } else { axis })
}

/// `dims` as the original prints a shape: `{d0,d1,...}`.
fn shape_text<D: std::fmt::Display>(dims: &[D]) -> String {
    let dims: Vec<String> = dims.iter().map(ToString::to_string).collect();
    format!("{{{}}}", dims.join(","))
}

/// The original's `ReshapeHelper`: the requested shape `requested` of an input of `input`, its -1 and its zeros
/// resolved, or the reason the input cannot take it.
fn resolve_shape(
    input: &[usize],
    requested: &[i64],
    allow_zero: bool,
) -> Result<Vec<i64>, KernelError> {
    let input: Vec<i64> = input.iter().map(|&d| as_i64(d)).collect::<Result<_, _>>()?;
    let input_size: i64 = input.iter().product();
    let mut shape = requested.to_vec();
    let too_many = |shape: &[i64]| {
        KernelError::Invalid(format!(
            "The requested shape has too many elements. Input shape:{}, requested shape:{}",
            shape_text(&input),
            shape_text(shape)
        ))
    };
    let cannot = |shape: &[i64]| {
        KernelError::Invalid(format!(
            "The input tensor cannot be reshaped to the requested shape. Input shape:{}, requested shape:{}",
            shape_text(&input),
            shape_text(shape)
        ))
    };
    let mut unknown = None;
    let (mut size, mut size_for_inference, mut has_zero_dim) = (1i64, 1i64, false);
    for i in 0..shape.len() {
        if shape[i] < -1 {
            return Err(KernelError::Invalid(format!(
                "A dimension cannot be less than -1, got {}",
                shape[i]
            )));
        }
        if shape[i] == -1 {
            if unknown.is_some() {
                return Err(KernelError::Invalid("At most one dimension can be -1.".into()));
            }
            unknown = Some(i);
            continue;
        }
        if !allow_zero && shape[i] == 0 {
            let Some(&dim) = input.get(i) else {
                return Err(KernelError::Invalid(
                    "The dimension with value zero exceeds the dimension size of the input tensor."
                        .into(),
                ));
            };
            shape[i] = dim;
        }
        let dim = shape[i];
        size = size.checked_mul(dim).ok_or_else(|| too_many(&shape))?;
        if dim == 0 {
            has_zero_dim = allow_zero;
        } else {
            size_for_inference =
                size_for_inference.checked_mul(dim).ok_or_else(|| too_many(&shape))?;
        }
    }
    let Some(unknown) = unknown else {
        return if input_size == size { Ok(shape) } else { Err(cannot(&shape)) };
    };
    if has_zero_dim {
        if input_size != 0 || size_for_inference == 0 {
            return Err(cannot(&shape));
        }
        let non_zero: i64 = input.iter().filter(|&&d| d != 0).product();
        if non_zero % size_for_inference != 0 {
            return Err(cannot(&shape));
        }
        shape[unknown] = non_zero / size_for_inference;
    } else {
        if size == 0 || input_size % size != 0 {
            return Err(cannot(&shape));
        }
        shape[unknown] = input_size / size;
    }
    Ok(shape)
}

/// Output `0` of `ctx` with `dims`, a copy of `input`.
fn copy_to_shape(
    ctx: &mut KernelContext<'_>,
    input: &Tensor<'_>,
    dims: &[i64],
) -> Result<(), KernelError> {
    let dims: Vec<usize> = dims
        .iter()
        .map(|&d| usize::try_from(d).map_err(|_| KernelError::Invalid(format!("dimension {d}"))))
        .collect::<Result<_, _>>()?;
    let output = ctx.required_output(0, shape_of(&dims)?)?;
    copy_elements(input, output)
}

/// The kernel of Reshape: its attribute `allowzero`.
struct Reshape {
    allow_zero: bool,
}

impl OpKernel for Reshape {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let requested = ctx.required_input(1)?;
        if requested.shape().rank() != 1 {
            return Err(KernelError::Invalid("A shape tensor must be a vector tensor.".into()));
        }
        let shape =
            resolve_shape(input.shape().dims(), requested.as_slice::<i64>()?, self.allow_zero)?;
        copy_to_shape(ctx, input, &shape)
    }
}

fn create_reshape(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Reshape { allow_zero: info.attr_int_or("allowzero", 0)? == 1 }))
}

/// The axes of Squeeze or Unsqueeze: the attribute `axes` of the kernel, or the second input when there is one.
fn axes(ctx: &KernelContext<'_>, attribute: &[i64]) -> Result<Vec<i64>, KernelError> {
    match ctx.input(1) {
        Some(axes) => Ok(axes.as_slice::<i64>()?.to_vec()),
        None => Ok(attribute.to_vec()),
    }
}

/// The kernel of Squeeze: its attribute `axes`, sorted and without repetitions.
struct Squeeze {
    axes: Vec<i64>,
}

/// The original's `SqueezeBase::ComputeOutputShape`: `dims` without the dimensions of `axes`, or without every
/// dimension of size 1 when `axes` is empty.
fn squeezed(dims: &[usize], axes: &[i64]) -> Result<Vec<i64>, KernelError> {
    let rank = as_i64(dims.len())?;
    let mut axes: Vec<i64> =
        axes.iter().map(|&a| handle_negative_axis(a, rank)).collect::<Result<_, _>>()?;
    axes.sort_unstable();
    axes.dedup();
    let mut output = Vec::with_capacity(dims.len());
    for (i, &dim) in dims.iter().enumerate() {
        let named = axes.binary_search(&as_i64(i)?).is_ok();
        if named || (axes.is_empty() && dim == 1) {
            if dim != 1 {
                return Err(KernelError::Invalid(format!(
                    "Dimension of input {i} must be 1 instead of {dim}. shape={}",
                    shape_text(dims)
                )));
            }
            continue;
        }
        output.push(as_i64(dim)?);
    }
    Ok(output)
}

impl OpKernel for Squeeze {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        if let Some(axes) = ctx.input(1)
            && axes.shape().rank() != 1
        {
            return Err(KernelError::Invalid("An axes tensor must be a vector tensor.".into()));
        }
        let shape = squeezed(input.shape().dims(), &axes(ctx, &self.axes)?)?;
        copy_to_shape(ctx, input, &shape)
    }
}

fn create_squeeze(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let mut axes = match info.attribute("axes") {
        Some(_) => info.attr_ints("axes")?.to_vec(),
        None => Vec::new(),
    };
    axes.sort_unstable();
    axes.dedup();
    Ok(Box::new(Squeeze { axes }))
}

/// The kernel of Unsqueeze: its attribute `axes`.
struct Unsqueeze {
    axes: Vec<i64>,
}

/// The original's `UnsqueezeBase::PrepareCompute`: `dims` with a dimension of size 1 at each axis of the output.
fn unsqueezed(dims: &[usize], axes: &[i64]) -> Result<Vec<i64>, KernelError> {
    let rank = axes.len() + dims.len();
    let mut output = vec![0i64; rank];
    for &axis in axes {
        let axis = handle_negative_axis(axis, as_i64(rank)?)? as usize;
        if output[axis] != 0 {
            return Err(KernelError::Invalid("'axes' has a duplicate axis".into()));
        }
        output[axis] = 1;
    }
    let mut rest = dims.iter();
    for dim in output.iter_mut().filter(|d| **d == 0) {
        *dim = as_i64(
            *rest
                .next()
                .ok_or_else(|| KernelError::Invalid("'axes' has an out of range axis".into()))?,
        )?;
    }
    Ok(output)
}

impl OpKernel for Unsqueeze {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        if let Some(axes) = ctx.input(1)
            && axes.shape().rank() > 1
        {
            return Err(KernelError::Invalid(
                "An axes tensor must be a scalar or a 1-D tensor.".into(),
            ));
        }
        let shape = unsqueezed(input.shape().dims(), &axes(ctx, &self.axes)?)?;
        copy_to_shape(ctx, input, &shape)
    }
}

fn create_unsqueeze(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let axes = if info.input_count() == 1 {
        info.attr_ints("axes")
            .map_err(|_| KernelError::Invalid("Missing/Invalid 'axes' attribute value".into()))?
            .to_vec()
    } else {
        Vec::new()
    };
    Ok(Box::new(Unsqueeze { axes }))
}

/// Registers the kernels of Reshape, Squeeze and Unsqueeze.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    // The original also constrains `shape` to int64; the schema fixes its type, so the definition does not name it.
    for &range in RESHAPE_RANGES {
        registry.register(def("Reshape", range, &[(T, &DataType::ALL)]), create_reshape)?;
    }
    for &range in SQUEEZE_RANGES {
        registry.register(def("Squeeze", range, &[(T, &DataType::ALL)]), create_squeeze)?;
        registry.register(def("Unsqueeze", range, &[(T, &DataType::ALL)]), create_unsqueeze)?;
    }
    Ok(())
}
