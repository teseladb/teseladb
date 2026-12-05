// Origin: 30b58c4ec4217609a0c1c4cb129f969e3cee72c79a353607354ac791dcaf1e8b
//! The attributes of ConvTranspose (026 T254, FR-117), from the original's `ConvTransposeAttributes`
//! (`conv_transpose_attributes.h` of `core/providers/cpu/nn`): those of [`ConvAttributes`] with `output_padding` and
//! `output_shape`, and its `PrepareForCompute`: the shapes checked, the padding of each axis from `output_shape` or
//! `auto_pad`, and the output's shape.
//!
//! The total padding and its split between head and tail are the original's `ComputeTotalPad` and
//! `DistributePadding` of `core/providers/common.h` (outside the pinned tree of the import, so written here from
//! release 1.29.0), with the arithmetic its `SafeInt` checks. The dynamic padding (a fourth input) and the
//! channels-last layouts of the original's `PrepareForCompute` serve only kernels of other domains and providers.

use teseladb_infer::exec::{KernelError, KernelInfo};

use super::conv_attributes::{ConvAttributes, dims_string, invalid, overflow};
use super::pool_attributes::AutoPadType;

/// The original's `ConvTransposeAttributes`.
#[derive(Clone, Debug)]
pub(crate) struct ConvTransposeAttributes {
    pub(crate) conv: ConvAttributes,
    pub(crate) output_padding: Vec<i64>,
    pub(crate) output_shape: Vec<i64>,
}

/// The original's `ConvTransposeAttributes::Prepare`, less the tensors: the sizes the computation reads.
#[derive(Clone, Debug)]
pub(crate) struct Prepare {
    pub(crate) n: i64,
    pub(crate) num_input_channels: i64,
    pub(crate) num_output_channels: i64,
    pub(crate) input_shape: Vec<i64>,
    pub(crate) kernel_shape: Vec<i64>,
    pub(crate) pads: Vec<i64>,
    pub(crate) dilations: Vec<i64>,
    pub(crate) strides: Vec<i64>,
    pub(crate) y_dims: Vec<i64>,
}

/// The original's `ComputeTotalPad`: the padding that gives `out_size`, never negative.
fn compute_total_pad(
    in_size: i64,
    (stride, adj, kernel, dilation): (i64, i64, i64, i64),
    out_size: i64,
) -> Result<i64, KernelError> {
    let natural = (in_size - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(adj))
        .and_then(|v| v.checked_add((kernel - 1).checked_mul(dilation)?))
        .and_then(|v| v.checked_add(1))
        .and_then(|v| v.checked_sub(out_size))
        .ok_or_else(overflow)?;
    Ok(natural.max(0))
}

/// The original's `DistributePadding`: the odd unit at the tail for `SAME_UPPER`, at the head otherwise.
fn distribute_padding(pad_type: AutoPadType, total_pad: i64) -> (i64, i64) {
    if pad_type == AutoPadType::SameUpper {
        (total_pad / 2, total_pad - total_pad / 2)
    } else {
        (total_pad - total_pad / 2, total_pad / 2)
    }
}

/// The input size a forward convolution derives from `out_size` and the padding, as the original's check computes it.
fn derived_input(
    out_size: i64,
    (pad_head, pad_tail): (i64, i64),
    (stride, kernel, dilation): (i64, i64, i64),
) -> Result<i64, KernelError> {
    let dkernel =
        (kernel - 1).checked_mul(dilation).and_then(|v| v.checked_add(1)).ok_or_else(overflow)?;
    let span = out_size
        .checked_add(pad_head)
        .and_then(|v| v.checked_add(pad_tail))
        .and_then(|v| v.checked_sub(dkernel))
        .ok_or_else(overflow)?;
    Ok(span / stride + 1)
}

impl ConvTransposeAttributes {
    /// The attributes of the node, as the original's constructor reads them.
    ///
    /// # Errors
    ///
    /// Those of [`ConvAttributes::new`].
    pub(crate) fn new(info: &KernelInfo<'_>) -> Result<ConvTransposeAttributes, KernelError> {
        let or_default = |name: &str| -> Result<Vec<i64>, KernelError> {
            match info.attribute(name) {
                Some(_) => Ok(info.attr_ints(name)?.to_vec()),
                None => Ok(Vec::new()),
            }
        };
        Ok(ConvTransposeAttributes {
            conv: ConvAttributes::new(info)?,
            output_padding: or_default("output_padding")?,
            output_shape: or_default("output_shape")?,
        })
    }

    /// The original's `PrepareForCompute` for an input `x_dims`, a filter `f_dims` and a bias of `b_dims` when the
    /// node has one.
    ///
    /// # Errors
    ///
    /// [`KernelError`] for shapes or attributes the original refuses.
    pub(crate) fn prepare_for_compute(
        &self,
        x_dims: &[i64],
        f_dims: &[i64],
        b_dims: Option<&[i64]>,
    ) -> Result<Prepare, KernelError> {
        let rank = x_dims.len();
        if rank < 3 {
            return Err(invalid(format!(
                "Input X must have at least 3 dimensions (N x C x D1...Dn). X: {}",
                dims_string(x_dims)
            )));
        }
        if f_dims.len() < 3 {
            return Err(invalid(format!(
                "Filter W must have at least 3 dimensions (C x M/group x k1...kn). W: {}",
                dims_string(f_dims)
            )));
        }
        let input_shape = x_dims[2..].to_vec();
        let (num_input_channels, n) = (x_dims[1], x_dims[0]);
        let group = self.conv.group;
        let num_output_channels = f_dims[1].checked_mul(group).ok_or_else(overflow)?;
        if group <= 0 {
            return Err(invalid(format!("group count is <= 0 group: {group}")));
        }
        if x_dims.len() != f_dims.len() {
            return Err(invalid(format!(
                "X num_dims does not match W num_dims. X: {} W: {}",
                dims_string(x_dims),
                dims_string(f_dims)
            )));
        }
        if f_dims[0] != num_input_channels {
            return Err(invalid(format!(
                "filter number not equal to input channel number. filter_number: {} num_input_channels: \
                 {num_input_channels}",
                f_dims[0]
            )));
        }
        if num_input_channels % group != 0 {
            return Err(invalid(format!(
                "Input channels is not divisible by group. num_input_channels: {num_input_channels} group: \
                 {group}"
            )));
        }
        if let Some(b) = b_dims
            && (b.len() != 1 || b[0] != num_output_channels)
        {
            return Err(invalid(format!(
                "Bias shape is not compatible with number of output channels. It should be a 1-D tensor with \
                 size num_output_channels(M). Bias: {} num_output_channels: {num_output_channels}",
                dims_string(b)
            )));
        }
        let kernel_shape = self.conv.compute_kernel_shape(f_dims)?;
        let spatial = kernel_shape.len();
        let mut output_padding = self.output_padding.clone();
        if output_padding.is_empty() {
            output_padding.resize(spatial, 0);
        }
        if output_padding.len() != spatial {
            return Err(invalid(format!(
                "output_padding size ({}) does not match the number of spatial dimensions ({spatial}).",
                output_padding.len()
            )));
        }
        let mut pads = self.conv.pads.clone();
        if pads.is_empty() {
            pads.resize(spatial * 2, 0);
        }
        let mut dilations = self.conv.dilations.clone();
        if dilations.is_empty() {
            dilations.resize(spatial, 1);
        }
        let mut strides = self.conv.strides.clone();
        if strides.is_empty() {
            strides.resize(spatial, 1);
        }
        for (what, len) in [("strides", strides.len()), ("dilations", dilations.len())] {
            if len != spatial {
                return Err(invalid(format!(
                    "{what} size ({len}) does not match the number of spatial dimensions ({spatial})."
                )));
            }
        }
        for (i, &adj) in output_padding.iter().enumerate() {
            let limit = strides[i].max(dilations[i]);
            if adj >= limit {
                return Err(invalid(format!(
                    "output_padding[{i}] ({adj}) must be less than max(stride, dilation) ({limit}) for spatial \
                     dimension {i}."
                )));
            }
        }
        let params = (&kernel_shape[..], &strides[..], &dilations[..], &output_padding[..]);
        let y_dims = self.compute_pads_and_output_shape(
            &input_shape,
            (n, num_output_channels),
            params,
            &mut pads,
        )?;
        Ok(Prepare {
            n,
            num_input_channels,
            num_output_channels,
            input_shape,
            kernel_shape,
            pads,
            dilations,
            strides,
            y_dims,
        })
    }

    /// The original's `ComputePadsAndOutputShape`: the output's shape `N × M × spatial`, the padding of each axis
    /// written into `pads`.
    fn compute_pads_and_output_shape(
        &self,
        input_shape: &[i64],
        (n, output_channel): (i64, i64),
        (kernel_shape, strides, dilations, output_padding): (&[i64], &[i64], &[i64], &[i64]),
        pads: &mut [i64],
    ) -> Result<Vec<i64>, KernelError> {
        let output_shape_size = self.output_shape.len();
        let rank = input_shape.len();
        if pads.len() != 2 * rank {
            return Err(invalid(format!(
                "pads size ({}) does not match expected size (2 * {rank}).",
                pads.len()
            )));
        }
        // An `output_shape` of rank + 2 axes is the original's older form (batch and channels first, ignored).
        if output_shape_size != 0 && output_shape_size != rank && output_shape_size != rank + 2 {
            return Err(invalid(format!(
                "output_shape attribute has {output_shape_size} elements, expected {rank} or {}.",
                rank + 2
            )));
        }
        let mut y_dims = vec![n, output_channel];
        for dim in 0..rank {
            let mut dim_size = match output_shape_size {
                0 => -1,
                s if s == rank => self.output_shape[dim],
                _ => self.output_shape[dim + 2],
            };
            let (mut head, mut tail) = (pads[dim], pads[rank + dim]);
            self.compute_transpose_pad_and_output_shape(
                input_shape[dim],
                (strides[dim], kernel_shape[dim], dilations[dim], output_padding[dim]),
                (&mut head, &mut tail),
                &mut dim_size,
            )?;
            (pads[dim], pads[rank + dim]) = (head, tail);
            if dim_size <= 0 {
                return Err(invalid(format!(
                    "Computed output dimension is <= 0 for dim {dim}. Input shape: {}",
                    dims_string(input_shape)
                )));
            }
            y_dims.push(dim_size);
        }
        Ok(y_dims)
    }

    /// The original's `ComputeTransposePadAndOutputShape`: with an explicit `out_size` (not -1), the padding that
    /// gives it; otherwise the padding of `auto_pad` and the size it gives. Either way the input size a forward
    /// convolution derives back must be the input's.
    fn compute_transpose_pad_and_output_shape(
        &self,
        in_size: i64,
        (stride, kernel, dilation, adj): (i64, i64, i64, i64),
        (pad_head, pad_tail): (&mut i64, &mut i64),
        out_size: &mut i64,
    ) -> Result<(), KernelError> {
        let pad_type = self.conv.auto_pad;
        let positive = |explicit: bool| -> Result<(), KernelError> {
            if explicit && *out_size <= 0 {
                return Err(invalid(format!(
                    "Explicit output size must be positive. Got: {out_size}"
                )));
            }
            if explicit && in_size <= 0 {
                return Err(invalid(format!(
                    "Input spatial dimension must be positive. Got: {in_size}"
                )));
            }
            if stride <= 0 {
                return Err(invalid(format!("Stride must be positive. Got: {stride}")));
            }
            if kernel <= 0 {
                return Err(invalid(format!("Kernel size must be positive. Got: {kernel}")));
            }
            if dilation <= 0 {
                return Err(invalid(format!("Dilation must be positive. Got: {dilation}")));
            }
            if adj < 0 {
                return Err(invalid(format!("Output padding must be non-negative. Got: {adj}")));
            }
            Ok(())
        };
        if *out_size != -1 {
            positive(true)?;
            let total_pad = compute_total_pad(in_size, (stride, adj, kernel, dilation), *out_size)?;
            (*pad_head, *pad_tail) = distribute_padding(pad_type, total_pad);
            let derived_in =
                derived_input(*out_size, (*pad_head, *pad_tail), (stride, kernel, dilation))?;
            if derived_in != in_size {
                return Err(invalid(format!(
                    "Explicit output_shape is inconsistent with input spatial dimensions and convolution \
                     parameters. Expected input size {derived_in} but got {in_size} (output_size={out_size}, \
                     kernel={kernel}, stride={stride}, dilation={dilation}, output_padding={adj})."
                )));
            }
            return Ok(());
        }
        positive(false)?;
        if matches!(pad_type, AutoPadType::SameUpper | AutoPadType::SameLower) {
            let auto_out_size = in_size.checked_mul(stride).ok_or_else(overflow)?;
            let total_pad =
                compute_total_pad(in_size, (stride, adj, kernel, dilation), auto_out_size)?;
            (*pad_head, *pad_tail) = distribute_padding(pad_type, total_pad);
        }
        *out_size = (in_size - 1)
            .checked_mul(stride)
            .and_then(|v| v.checked_add(adj))
            .and_then(|v| v.checked_add((kernel - 1).checked_mul(dilation)?))
            .and_then(|v| v.checked_add(1))
            .and_then(|v| v.checked_sub(*pad_head))
            .and_then(|v| v.checked_sub(*pad_tail))
            .ok_or_else(overflow)?;
        let derived_in =
            derived_input(*out_size, (*pad_head, *pad_tail), (stride, kernel, dilation))?;
        if derived_in != in_size {
            return Err(invalid(format!(
                "Computed output shape is inconsistent with input spatial dimensions. output_padding ({adj}) \
                 may be too large for stride ({stride}). Expected input size {derived_in} but got {in_size}."
            )));
        }
        Ok(())
    }
}
