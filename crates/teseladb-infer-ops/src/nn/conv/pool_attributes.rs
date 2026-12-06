// Origin: af4f1de3775b71be68e699a4c8f621aa67cdb8acbe2f974f36a27c1dcb5b2d3a
//! The attributes of a pooling (026 T254, FR-117), from the original's `PoolAttributes` (`pool_attributes.h` of
//! `core/providers/cpu/nn`): the kernel, the padding (explicit or `auto_pad`), the strides, the dilations, `ceil_mode`,
//! `count_include_pad` and `storage_order`, checked as the original's constructor checks them, and the output's shape
//! with the padding `auto_pad` gives.

use teseladb_infer::exec::{KernelError, KernelInfo};
use teseladb_infer::tensor::TensorShape;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `AutoPadType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoPadType {
    NotSet,
    Valid,
    SameUpper,
    SameLower,
}

/// The original's `StringToAutoPadType`.
///
/// # Errors
///
/// [`KernelError`] for a value the operator does not define.
pub(crate) fn string_to_auto_pad_type(value: &[u8]) -> Result<AutoPadType, KernelError> {
    match value {
        b"" | b"NOTSET" => Ok(AutoPadType::NotSet),
        b"VALID" => Ok(AutoPadType::Valid),
        b"SAME_UPPER" => Ok(AutoPadType::SameUpper),
        b"SAME_LOWER" => Ok(AutoPadType::SameLower),
        _ => Err(invalid("Unknown AutoPadType String")),
    }
}

/// The original's `PoolAttributes`.
#[derive(Clone, Debug)]
pub(crate) struct PoolAttributes {
    pub(crate) global_pooling: bool,
    pub(crate) count_include_pad: bool,
    pub(crate) storage_order: i64,
    pub(crate) ceil_mode: i64,
    pub(crate) kernel_shape: Vec<i64>,
    pub(crate) pads: Vec<i64>,
    pub(crate) strides: Vec<i64>,
    pub(crate) dilations: Vec<i64>,
    pub(crate) auto_pad: AutoPadType,
}

/// The original's `IsGlobalPooling`.
fn is_global_pooling(op_name: &str) -> bool {
    matches!(op_name, "GlobalAveragePool" | "GlobalMaxPool" | "GlobalLpPool")
}

/// An attribute of integers, or an empty list when the node does not have it.
fn ints(info: &KernelInfo<'_>, name: &str) -> Result<Vec<i64>, KernelError> {
    match info.attribute(name) {
        Some(_) => Ok(info.attr_ints(name)?.to_vec()),
        None => Ok(Vec::new()),
    }
}

impl PoolAttributes {
    /// The attributes of the node, read and checked as the original's constructor does for operator `op_name` of
    /// opset `start_version` onward.
    ///
    /// # Errors
    ///
    /// [`KernelError`] for an attribute the original refuses.
    pub(crate) fn new(
        info: &KernelInfo<'_>,
        op_name: &str,
        start_version: i64,
    ) -> Result<PoolAttributes, KernelError> {
        let mut attrs = PoolAttributes {
            global_pooling: is_global_pooling(op_name),
            count_include_pad: false,
            storage_order: 0,
            ceil_mode: 0,
            kernel_shape: Vec::new(),
            pads: Vec::new(),
            strides: Vec::new(),
            dilations: Vec::new(),
            auto_pad: AutoPadType::NotSet,
        };
        if attrs.global_pooling {
            return Ok(attrs);
        }
        if info.attribute("kernel_shape").is_none() {
            return Err(invalid("No kernel shape is set."));
        }
        attrs.kernel_shape = info.attr_ints("kernel_shape")?.to_vec();
        let rank = attrs.kernel_shape.len();
        attrs.auto_pad = string_to_auto_pad_type(info.attr_string_or("auto_pad", b"NOTSET")?)?;
        attrs.pads = ints(info, "pads")?;
        if attrs.pads.is_empty() {
            attrs.pads = vec![0; rank * 2];
        }
        if attrs.pads.len() != rank * 2 {
            return Err(invalid(format!(
                "'pads' must have twice the kernel_shape rank (2 entries per spatial dim). Got pads size: {}, \
                 expected: {}",
                attrs.pads.len(),
                rank * 2
            )));
        }
        attrs.strides = ints(info, "strides")?;
        if attrs.strides.is_empty() {
            attrs.strides = vec![1; rank];
        }
        attrs.ceil_mode = info.attr_int_or("ceil_mode", 0)?;
        attrs.dilations = ints(info, "dilations")?;
        if attrs.dilations.is_empty() {
            attrs.dilations = vec![1; rank];
        }
        if op_name == "AveragePool" {
            attrs.count_include_pad = info.attr_int_or("count_include_pad", 0)? != 0;
        }
        if op_name == "MaxPool" && start_version >= 8 {
            attrs.storage_order = info.attr_int_or("storage_order", 0)?;
            if attrs.storage_order != 0 && attrs.storage_order != 1 {
                return Err(invalid(format!(
                    "storage_order must be 0 (row-major) or 1 (column-major). Got: {}",
                    attrs.storage_order
                )));
            }
        }
        for dim in 0..rank {
            if attrs.kernel_shape[dim] <= 0 {
                return Err(invalid("kernel_shape[dim] > 0"));
            }
            // The original's check of 1.31.1: explicit padding is never negative.
            if attrs.auto_pad == AutoPadType::NotSet
                && (attrs.pads[dim] < 0 || attrs.pads[dim + rank] < 0)
            {
                return Err(invalid("Pad values must be non-negative."));
            }
            if attrs.pads[dim] >= attrs.kernel_shape[dim]
                || attrs.pads[dim + rank] >= attrs.kernel_shape[dim]
            {
                return Err(invalid("Pad should be smaller than kernel."));
            }
        }
        if attrs.strides.len() != rank {
            return Err(invalid("Strides dimensions should match kernel shape"));
        }
        if let Some(stride) = attrs.strides.iter().find(|&&s| s <= 0) {
            return Err(invalid(format!("All stride values must be positive, got: {stride}")));
        }
        if attrs.dilations.len() != rank {
            return Err(invalid("Dilations dimensions should match kernel shape"));
        }
        if let Some(dilation) = attrs.dilations.iter().find(|&&d| d <= 0) {
            return Err(invalid(format!("All dilation values must be positive, got: {dilation}")));
        }
        Ok(attrs)
    }

    /// The original's `SetOutputSize`: the output's dimensions for an input of `input_shape` and `output_channel`
    /// channels; `actual_pads` takes the padding `auto_pad` gives.
    ///
    /// # Errors
    ///
    /// [`KernelError`] for an input the attributes do not fit.
    pub(crate) fn set_output_size(
        &self,
        input_shape: &TensorShape,
        output_channel: i64,
        actual_pads: &mut [i64],
    ) -> Result<Vec<i64>, KernelError> {
        let dims: Vec<i64> = input_shape.dims().iter().map(|&d| d as i64).collect();
        if dims.len() < 2 {
            return Err(invalid(format!(
                "Input must have at least 2 dimensions (N, C, ...spatial). Got rank: {}",
                dims.len()
            )));
        }
        if dims.iter().product::<i64>() == 0 && dims[0] != 0 {
            return Err(invalid(format!(
                "Invalid input shape. Only N can be zero. Got:{input_shape}"
            )));
        }
        let mut output_dims = vec![dims[0], output_channel];
        output_dims.extend(self.infer_output_size(&dims, actual_pads)?);
        Ok(output_dims)
    }

    /// The original's `InferOutputSize`: the spatial dimensions of the output.
    fn infer_output_size(
        &self,
        input_dims: &[i64],
        actual_pads: &mut [i64],
    ) -> Result<Vec<i64>, KernelError> {
        let spatial = input_dims.len() - 2;
        if self.global_pooling {
            return Ok(vec![1; spatial]);
        }
        if spatial != self.kernel_shape.len() {
            return Err(invalid(format!(
                "kernel_shape rank must match the input spatial rank. Input spatial rank: {spatial}, \
                 kernel_shape rank: {}",
                self.kernel_shape.len()
            )));
        }
        (0..spatial)
            .map(|dim| {
                let (mut head, mut tail) = (actual_pads[dim], actual_pads[spatial + dim]);
                let size = self.compute_size_pad_dilations(
                    input_dims[dim + 2],
                    self.strides[dim],
                    self.kernel_shape[dim],
                    (&mut head, &mut tail),
                    self.dilations[dim],
                )?;
                (actual_pads[dim], actual_pads[spatial + dim]) = (head, tail);
                Ok(size)
            })
            .collect()
    }

    /// The original's `ComputeSizePadDilations`.
    fn compute_size_pad_dilations(
        &self,
        in_size: i64,
        stride: i64,
        kernel: i64,
        (pad_head, pad_tail): (&mut i64, &mut i64),
        dilation: i64,
    ) -> Result<i64, KernelError> {
        match self.auto_pad {
            AutoPadType::NotSet => {
                self.compute_output_size(in_size, stride, kernel, (*pad_head, *pad_tail), dilation)
            }
            AutoPadType::Valid => {
                (*pad_head, *pad_tail) = (0, 0);
                self.compute_output_size(in_size, stride, kernel, (0, 0), dilation)
            }
            AutoPadType::SameLower | AutoPadType::SameUpper => {
                let legacy_target_size = (in_size + stride - 1) / stride;
                let pad_needed = (legacy_target_size - 1) * stride + kernel - in_size;
                *pad_head = if self.auto_pad == AutoPadType::SameLower {
                    (pad_needed + 1) / 2
                } else {
                    pad_needed / 2
                };
                *pad_tail = pad_needed - *pad_head;
                self.compute_output_size(in_size, stride, kernel, (*pad_head, *pad_tail), dilation)
            }
        }
    }

    /// The original's `ComputeOutputSize`, its arithmetic checked as its `SafeInt` checks it.
    fn compute_output_size(
        &self,
        in_size: i64,
        stride: i64,
        kernel: i64,
        (pad_head, pad_tail): (i64, i64),
        dilation: i64,
    ) -> Result<i64, KernelError> {
        let overflow = || invalid("Integer overflow in the output size of the pooling");
        let numerator = in_size
            .checked_add(pad_head)
            .and_then(|v| v.checked_add(pad_tail))
            .and_then(|v| v.checked_sub(dilation.checked_mul(kernel - 1)?))
            .and_then(|v| v.checked_sub(1))
            .ok_or_else(overflow)?;
        let mut out_size = (numerator / stride).checked_add(1).ok_or_else(overflow)?;
        if self.ceil_mode == 1 {
            let ceil_div = (numerator as f32 / stride as f32).ceil() as i64;
            out_size = ceil_div.checked_add(1).ok_or_else(overflow)?;
            let last_pool_start = (out_size - 1).checked_mul(stride).ok_or_else(overflow)?;
            let input_extent = in_size.checked_add(pad_head).ok_or_else(overflow)?;
            if last_pool_start >= input_extent {
                out_size -= 1;
            }
        }
        if out_size < 0 {
            return Err(invalid(
                "Calculated output dimension is negative. Check kernel_shape, pads, strides and dilations.",
            ));
        }
        Ok(out_size)
    }
}
