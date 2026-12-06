// Origin: 948c0fc59facc58ca0ae7c31450ad30cd96d7535fb14870d95d2181f6b4cc27e
//! The filters of QLinearConv as the original's `PrePack` keeps them: reordered `ReorderFilter`'s way, packed per
//! group for the general product, and `TryConvSymPrepack`'s packing for the symmetric convolution and the
//! symmetric product.

use teseladb_infer::exec::KernelError;
use teseladb_infer_math::conv::sym::ConvSym;
use teseladb_infer_math::qgemm::symm::SymmQgemm;
use teseladb_infer_math::qgemm::{PackedQuantB, QuantKernel, QuantOperand};

use super::super::common::invalid;
use super::{PreparedW, QLinearConv, is_valid_quant_param};

/// The original's `ReorderFilter` (`qlinearconv.cc:284-297`) for `output_channels` filters of `input_channels ×
/// kernel_size` values: the filters as the columns of a matrix whose rows go by kernel element, then input channel.
pub(super) fn reorder_group(
    w: &[u8],
    output_channels: usize,
    input_channels: usize,
    kernel_size: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(output_channels * input_channels * kernel_size);
    for k in 0..kernel_size {
        for ic in 0..input_channels {
            for oc in 0..output_channels {
                out.push(w[(oc * input_channels + ic) * kernel_size + k]);
            }
        }
    }
    out
}

/// The shapes of one convolution: groups, filters per group and values per filter.
#[derive(Clone, Copy)]
pub(super) struct GroupShape {
    pub(super) groups: usize,
    pub(super) output_channels: usize,
    input_channels: usize,
    kernel_size: usize,
    pub(super) kernel_dim: usize,
}

impl GroupShape {
    pub(super) fn of(w_dims: &[i64], group: i64) -> Option<GroupShape> {
        let m = w_dims[0];
        if group <= 0 || m % group != 0 {
            return None;
        }
        let kernel_size: i64 = w_dims[2..].iter().product();
        Some(GroupShape {
            groups: group as usize,
            output_channels: (m / group) as usize,
            input_channels: w_dims[1] as usize,
            kernel_size: kernel_size as usize,
            kernel_dim: (w_dims[1] * kernel_size) as usize,
        })
    }

    /// The filters of `w` reordered and packed per group.
    pub(super) fn pack(
        &self,
        kernel: QuantKernel,
        act_signed: bool,
        (w, signed): (&[u8], bool),
    ) -> Result<Vec<PackedQuantB>, KernelError> {
        let per_group = self.output_channels * self.kernel_dim;
        (0..self.groups)
            .map(|g| {
                let b = reorder_group(
                    &w[g * per_group..],
                    self.output_channels,
                    self.input_channels,
                    self.kernel_size,
                );
                let operand = QuantOperand { data: &b, ld: self.output_channels, signed };
                PackedQuantB::new(
                    kernel,
                    act_signed,
                    self.output_channels,
                    self.kernel_dim,
                    operand,
                )
                .map_err(|e| invalid(e.to_string()))
            })
            .collect()
    }
}

/// The filters of a depthwise shape reordered `ReorderFilter`'s way (`kernel_size × m`) back to one filter after the
/// other (`m × kernel_size`).
pub(super) fn unreorder_depthwise(reordered: &[u8], m: usize, kernel_size: usize) -> Vec<u8> {
    (0..m).flat_map(|oc| (0..kernel_size).map(move |k| reordered[k * m + oc])).collect()
}

impl QLinearConv {
    /// The original's `TryConvSymPrepack`: the filters packed for the symmetric convolution with the column sums, else
    /// packed per group for the symmetric product, or `None` when the constants or the shape allow neither.
    pub(super) fn try_conv_sym_prepack(
        &self,
        w: &[u8],
        output_channels: usize,
        (group_count, group_input_channels, group_output_channels): (usize, usize, usize),
        kernel_size: usize,
    ) -> Result<Option<PreparedW>, KernelError> {
        let c = &self.constants;
        let (Some(x_zero_point), Some((w_zero_point, w_zero_point_dims))) =
            (c.x_zero_point, &c.w_zero_point)
        else {
            return Ok(None);
        };
        if !is_valid_quant_param(w_zero_point_dims, output_channels as i64)
            || w_zero_point.iter().any(|&v| v != 0)
        {
            // Symmetric means weight zero point must be zero.
            return Ok(None);
        }
        let runtime_bias = c.has_bias_input && c.bias.is_none();
        let conv_sym = ConvSym::new(self.kernel, self.act_signed);
        let packed_size = conv_sym.map_or(0, |s| {
            s.pack_size(group_count, group_input_channels, group_output_channels, kernel_size)
        });
        let Some(conv_sym) = conv_sym.filter(|_| packed_size != 0 && !runtime_bias) else {
            return self.try_symm_gemm_prepack(
                w,
                x_zero_point,
                (group_count, group_input_channels, group_output_channels),
                kernel_size,
            );
        };
        let bias = match &c.bias {
            Some((b, dims)) if dims.len() == 1 && dims[0] == output_channels => Some(b.as_slice()),
            Some(_) => return Ok(None),
            None => None,
        };
        let fixup = conv_sym.fixup_input_zero_point(x_zero_point);
        let per_filter = kernel_size * group_input_channels;
        let sdata: Vec<i8> = w.iter().map(|&b| b as i8).collect();
        let column_sums = (0..output_channels)
            .map(|oc| {
                let sum = sdata[oc * per_filter..(oc + 1) * per_filter]
                    .iter()
                    .fold(0i32, |s, &v| s.wrapping_add(i32::from(v)));
                bias.map_or(0, |b| b[oc]).wrapping_sub(sum.wrapping_mul(fixup))
            })
            .collect();
        let mut packed = vec![0i8; packed_size];
        conv_sym
            .pack(
                group_count,
                group_input_channels,
                group_output_channels,
                kernel_size,
                &sdata,
                &mut packed,
            )
            .map_err(|e| invalid(e.to_string()))?;
        Ok(Some(PreparedW::Symmetric { packed, column_sums }))
    }

    /// The second half of `TryConvSymPrepack`: the filters of each group reordered and packed for the symmetric
    /// product, unless they are one channel per group (the depthwise convolution's) or the CPU has no symmetric product
    /// for the input's sign (`MlasSymmQgemmPackBSize` of 0).
    pub(super) fn try_symm_gemm_prepack(
        &self,
        w: &[u8],
        x_zero_point: i32,
        (group_count, group_input_channels, group_output_channels): (usize, usize, usize),
        kernel_size: usize,
    ) -> Result<Option<PreparedW>, KernelError> {
        if group_input_channels == 1 && group_output_channels == 1 {
            return Ok(None);
        }
        let kernel_dim = group_input_channels * kernel_size;
        let Some(symm) = SymmQgemm::new(self.kernel)
            .filter(|s| s.pack_b_size(group_output_channels, kernel_dim, self.act_signed) != 0)
        else {
            return Ok(None);
        };
        let per_group = group_output_channels * kernel_dim;
        let packs = (0..group_count)
            .map(|g| {
                let reordered = reorder_group(
                    &w[g * per_group..],
                    group_output_channels,
                    group_input_channels,
                    kernel_size,
                );
                let reordered: Vec<i8> = reordered.into_iter().map(|b| b as i8).collect();
                symm.pack_b(
                    (group_output_channels, kernel_dim),
                    &reordered,
                    group_output_channels,
                    self.act_signed,
                    x_zero_point,
                )
                .map_err(|e| invalid(e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(PreparedW::SymmetricGemm(packs)))
    }
}
