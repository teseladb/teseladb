// Origin: 61d45aa7e1355ce9feb9955d01dc695ee74818753ec5c73005c1ec11c78c82ed
//! The attributes of the convolutions (026 T254, FR-117), from the original's `ConvAttributes` (`conv_attributes.h`
//! of `core/providers/cpu/nn`): `auto_pad`, `kernel_shape`, `strides`, `pads`, `dilations` and `group`, read and
//! checked as its constructor does, the kernel's shape, the check of the input against the weight, and the padding
//! and output shape of each spatial axis.
//!
//! The padding of each axis is the original's `ComputePadAndOutputShape` of `core/providers/common.h` (outside the
//! pinned tree of the import, so written here from release 1.29.0): `ComputePad` for `auto_pad`, then
//! `ComputeOutputShape`, whose arithmetic the original checks with `SafeInt` and divides as a `double`. The rest of
//! the original's struct (`InferOutputShapeWithAdjustedPads`, `HasStridesOneAndNoPadding`, `activation`, `alpha`)
//! serves only the kernels of other providers and of the fused convolutions.

use teseladb_infer::exec::{KernelError, KernelInfo};
use teseladb_infer::tensor::TensorShape;

use super::pool_attributes::{AutoPadType, string_to_auto_pad_type};

pub(crate) fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The error of the original's `SafeInt` when a computation overflows.
pub(crate) fn overflow() -> KernelError {
    invalid("Integer overflow")
}

/// The original's `TensorShape::ToString` of `dims`: `{1,2,3}`.
pub(crate) fn dims_string(dims: &[i64]) -> String {
    let items: Vec<String> = dims.iter().map(i64::to_string).collect();
    format!("{{{}}}", items.join(","))
}

/// The dimensions of `shape` as signed integers, as the original keeps them.
pub(crate) fn signed_dims(shape: &TensorShape) -> Vec<i64> {
    shape.dims().iter().map(|&d| d as i64).collect()
}

/// An attribute of integers, or `None` when the node does not have it (the original's `GetAttrs` failing).
fn ints(info: &KernelInfo<'_>, name: &str) -> Result<Option<Vec<i64>>, KernelError> {
    match info.attribute(name) {
        Some(_) => Ok(Some(info.attr_ints(name)?.to_vec())),
        None => Ok(None),
    }
}

/// The original's `ConvAttributes`.
#[derive(Clone, Debug)]
pub(crate) struct ConvAttributes {
    pub(crate) auto_pad: AutoPadType,
    pub(crate) group: i64,
    pub(crate) kernel_shape_specified: bool,
    pub(crate) strides: Vec<i64>,
    pub(crate) pads: Vec<i64>,
    pub(crate) dilations: Vec<i64>,
    /// Read through [`ConvAttributes::compute_kernel_shape`], as the original's private `kernel_shape_`.
    kernel_shape: Vec<i64>,
}

impl ConvAttributes {
    /// The attributes of the node, read and checked as the original's constructor does.
    ///
    /// # Errors
    ///
    /// [`KernelError`] for a stride or dilation that is not positive, `pads` given with `auto_pad`, or an `auto_pad`
    /// the operator does not define.
    pub(crate) fn new(info: &KernelInfo<'_>) -> Result<ConvAttributes, KernelError> {
        let auto_pad = match info.attribute("auto_pad") {
            Some(_) => string_to_auto_pad_type(info.attr_string("auto_pad")?)?,
            None => AutoPadType::NotSet,
        };
        let kernel = ints(info, "kernel_shape")?;
        let kernel_shape_specified = kernel.is_some();
        let kernel_shape = kernel.unwrap_or_default();
        let rank = kernel_shape.len();
        let mut strides = ints(info, "strides")?.unwrap_or_default();
        if kernel_shape_specified && strides.is_empty() {
            strides.resize(rank, 1);
        }
        if let Some(stride) = strides.iter().find(|&&s| s <= 0) {
            return Err(invalid(format!("All stride values must be positive, got: {stride}")));
        }
        let pads = match ints(info, "pads")? {
            None if kernel_shape_specified => vec![0; rank * 2],
            None => Vec::new(),
            Some(pads) => {
                if auto_pad != AutoPadType::NotSet {
                    return Err(invalid(
                        "A Conv/ConvTranspose node has both 'auto_pad' and 'pads' attributes",
                    ));
                }
                pads
            }
        };
        let mut dilations = ints(info, "dilations")?.unwrap_or_default();
        if kernel_shape_specified && dilations.is_empty() {
            dilations.resize(rank, 1);
        }
        if let Some(dilation) = dilations.iter().find(|&&d| d <= 0) {
            return Err(invalid(format!("All dilation values must be positive, got: {dilation}")));
        }
        let group = info.attr_int_or("group", 1)?;
        Ok(ConvAttributes {
            auto_pad,
            group,
            kernel_shape_specified,
            strides,
            pads,
            dilations,
            kernel_shape,
        })
    }

    /// The original's `ComputeKernelShape`: `kernel_shape` checked against the weight's spatial axes, or those axes.
    ///
    /// # Errors
    ///
    /// [`KernelError`] when `kernel_shape` does not match the weight.
    pub(crate) fn compute_kernel_shape(
        &self,
        weight_dims: &[i64],
    ) -> Result<Vec<i64>, KernelError> {
        if !self.kernel_shape_specified {
            return Ok(weight_dims.get(2..).unwrap_or_default().to_vec());
        }
        let kernel_shape = self.kernel_shape.clone();
        if kernel_shape.len() + 2 != weight_dims.len() {
            return Err(invalid(format!(
                "kernel_shape num_dims is not compatible with W num_dims. kernel_shape: {} W: {}",
                dims_string(&kernel_shape),
                dims_string(weight_dims)
            )));
        }
        if kernel_shape.iter().zip(&weight_dims[2..]).any(|(k, w)| k != w) {
            return Err(invalid(format!(
                "kernel_shape is not compatible with W shape. kernel_shape: {} W: {} channels_last: 0",
                dims_string(&kernel_shape),
                dims_string(weight_dims)
            )));
        }
        Ok(kernel_shape)
    }

    /// The original's `ValidateInputShape`: the input's channels are the weight's times the groups, and the filters
    /// divide among the groups.
    ///
    /// # Errors
    ///
    /// [`KernelError`] when the input does not match the weight.
    pub(crate) fn validate_input_shape(
        &self,
        input_dims: &[i64],
        weight_dims: &[i64],
    ) -> Result<(), KernelError> {
        if input_dims.len() != weight_dims.len() {
            return Err(invalid(format!(
                "X num_dims does not match W num_dims. X: {} W: {}",
                dims_string(input_dims),
                dims_string(weight_dims)
            )));
        }
        if input_dims.len() < 2 {
            return Err(invalid(format!(
                "X must have at least 2 dimensions. X: {}",
                dims_string(input_dims)
            )));
        }
        let (m, c, weight_channels) = (weight_dims[0], input_dims[1], weight_dims[1]);
        if Some(c) != weight_channels.checked_mul(self.group) {
            return Err(invalid(format!(
                "Input channels C is not equal to kernel channels * group. C: {c} kernel channels: \
                 {weight_channels} group: {}",
                self.group
            )));
        }
        if self.group == 0 || m % self.group != 0 {
            return Err(invalid(format!(
                "Output channels M is not divisible by group. M: {m} group: {}",
                self.group
            )));
        }
        Ok(())
    }

    /// The original's `InferPadsAndOutputShape`: the padding `auto_pad` gives each axis of `input_shape` (the spatial
    /// axes), written into `pads`, and the output's size on each axis appended to `output_shape`.
    ///
    /// # Errors
    ///
    /// [`KernelError`] for too few strides, kernel axes, dilations or pads, or an axis with no output.
    pub(crate) fn infer_pads_and_output_shape(
        &self,
        input_shape: &[i64],
        (kernel_shape, strides, dilations): (&[i64], &[i64], &[i64]),
        pads: &mut [i64],
        output_shape: &mut Vec<i64>,
    ) -> Result<(), KernelError> {
        let rank = input_shape.len();
        let not_enough = |what: &str, expected: usize, got: usize| {
            Err(invalid(format!("Not enough elements in {what}. Expected: {expected} Got: {got}")))
        };
        if rank > strides.len() {
            return not_enough("strides", rank, strides.len());
        }
        if rank > kernel_shape.len() {
            return not_enough("kernel shape", rank, kernel_shape.len());
        }
        if rank > dilations.len() {
            return not_enough("dilations", rank, dilations.len());
        }
        if 2 * rank > pads.len() {
            return not_enough("pads", 2 * rank, pads.len());
        }
        for dim in 0..rank {
            let (mut head, mut tail) = (pads[dim], pads[rank + dim]);
            let output_dim_size = compute_pad_and_output_shape(
                input_shape[dim],
                (strides[dim], kernel_shape[dim], dilations[dim]),
                self.auto_pad,
                (&mut head, &mut tail),
            )?;
            (pads[dim], pads[rank + dim]) = (head, tail);
            if output_dim_size <= 0 {
                return Err(invalid(format!("Invalid input shape: {}", dims_string(input_shape))));
            }
            output_shape.push(output_dim_size);
        }
        Ok(())
    }
}

/// The original's `ComputePad`: the padding `pad_type` gives one axis; `NOTSET` keeps the given one.
///
/// # Errors
///
/// [`KernelError`] for `SAME_UPPER` or `SAME_LOWER` with a dilation, or an overflow.
fn compute_pad(
    in_dim: i64,
    (stride, kernel, dilation): (i64, i64, i64),
    pad_type: AutoPadType,
    (pad_head, pad_tail): (&mut i64, &mut i64),
) -> Result<(), KernelError> {
    match pad_type {
        AutoPadType::NotSet => Ok(()),
        AutoPadType::Valid => {
            (*pad_head, *pad_tail) = (0, 0);
            Ok(())
        }
        AutoPadType::SameUpper | AutoPadType::SameLower => {
            if dilation != 1 {
                return Err(invalid(
                    "Dilation not supported for AutoPadType::SAME_UPPER or AutoPadType::SAME_LOWER.",
                ));
            }
            let legacy_target_size = in_dim.checked_add(stride - 1).ok_or_else(overflow)? / stride;
            let pad_needed = (legacy_target_size - 1)
                .checked_mul(stride)
                .and_then(|v| v.checked_add(kernel))
                .and_then(|v| v.checked_sub(in_dim))
                .ok_or_else(overflow)?;
            *pad_head = if pad_type == AutoPadType::SameLower {
                (pad_needed + 1) / 2
            } else {
                pad_needed / 2
            };
            *pad_tail = pad_needed - *pad_head;
            Ok(())
        }
    }
}

/// The original's `ComputeOutputShape`: `(in_dim + pads - dilated kernel) / stride + 1`, the division in `double`
/// and the result truncated, as the original computes it.
///
/// # Errors
///
/// [`KernelError`] for an overflow.
pub(crate) fn compute_output_shape(
    in_dim: i64,
    (stride, kernel, dilation): (i64, i64, i64),
    (pad_head, pad_tail): (i64, i64),
) -> Result<i64, KernelError> {
    let dkernel =
        dilation.checked_mul(kernel - 1).and_then(|v| v.checked_add(1)).ok_or_else(overflow)?;
    let dkernel_value = in_dim
        .checked_add(pad_head)
        .and_then(|v| v.checked_add(pad_tail))
        .and_then(|v| v.checked_sub(dkernel))
        .ok_or_else(overflow)?;
    Ok((dkernel_value as f64 / stride as f64 + 1.0) as i64)
}

/// The original's `ComputePadAndOutputShape`: the padding of one axis, then the size of its output.
///
/// # Errors
///
/// Those of [`compute_pad`] and [`compute_output_shape`].
pub(crate) fn compute_pad_and_output_shape(
    in_dim: i64,
    params: (i64, i64, i64),
    pad_type: AutoPadType,
    (pad_head, pad_tail): (&mut i64, &mut i64),
) -> Result<i64, KernelError> {
    compute_pad(in_dim, params, pad_type, (&mut *pad_head, &mut *pad_tail))?;
    compute_output_shape(in_dim, params, (*pad_head, *pad_tail))
}
