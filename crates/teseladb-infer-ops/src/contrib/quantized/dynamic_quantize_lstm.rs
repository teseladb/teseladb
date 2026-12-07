// Origin: 08ad52936c531a3f4fa60fb61c788a207c2b1dd3ae3800c5f1dcb2453ef1ae56
//! DynamicQuantizeLSTM (026 T266, FR-117), from the original's kernel on the CPU (`dynamic_quantize_lstm.cc`): the
//! LSTM of `rnn::lstm` (`LstmBase::compute_impl`, the original's `LSTMBase::ComputeImpl`) with weights `W` of
//! `{directions, input_size, 4·hidden_size}` and `R` of `{directions, hidden_size, 4·hidden_size}` quantized to `u8`
//! or `i8`. Each product quantizes its floats to `u8` over their range (`rnn::helpers::compute_quant_gemm`) and scales
//! the sums by their scale times the weights' (one per direction or one per gate column). When `W` or `R` is a weight
//! of the graph the kernel packs each direction's matrix before the first run, as the original's `PrePack`.
//!
//! The original moves the zero point of the second direction by the number of scales of a direction; here each zero
//! point is read by its own size, which is the same for the shapes the checks accept with the same granularity and
//! stays inside the tensor when the scale is per column and the zero point per direction.

use std::borrow::Cow;

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::qgemm::{PackedQuantB, QuantB, QuantKernel, QuantOperand};

use super::common::invalid;
use crate::contrib::encoder::attention_cpu_base::math_error;
use crate::nn::conv::conv_attributes::{dims_string, signed_dims};
use crate::quantization::common::bytes;
use crate::rnn::helpers::{CommonInputs, QuantWeights, validate_rnn_inputs_of_layout};
use crate::rnn::lstm::{LstmBase, Weights};

const IN_X: usize = 0;
const IN_W: usize = 1;
const IN_R: usize = 2;
const IN_W_SCALE: usize = 8;
const IN_W_ZERO_POINT: usize = 9;
const IN_R_SCALE: usize = 10;
const IN_R_ZERO_POINT: usize = 11;

/// A weight packed before the first run: one matrix per direction, with the shape and sign of the weight.
struct PackedWeights {
    directions: Vec<PackedQuantB>,
    dims: Vec<i64>,
    signed: bool,
}

/// The kernel of DynamicQuantizeLSTM.
struct DynamicQuantizeLstm {
    base: LstmBase,
    quant_kernel: QuantKernel,
    packed_w: Option<PackedWeights>,
    packed_r: Option<PackedWeights>,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(DynamicQuantizeLstm {
        base: LstmBase::new(info)?,
        quant_kernel: crate::cpu::quant_kernel(info),
        packed_w: None,
        packed_r: None,
    }))
}

/// One weight of a run: packed, or the input's bytes and sign, with its shape.
struct Weight<'a> {
    packed: Option<&'a [PackedQuantB]>,
    data: Option<Cow<'a, [u8]>>,
    dims: Vec<i64>,
    signed: bool,
}

impl<'a> Weight<'a> {
    fn of(
        packed: Option<&'a PackedWeights>,
        input: Option<&'a Tensor<'a>>,
    ) -> Result<Self, KernelError> {
        match (packed, input) {
            (Some(p), _) => Ok(Weight {
                packed: Some(&p.directions),
                data: None,
                dims: p.dims.clone(),
                signed: p.signed,
            }),
            (None, Some(t)) => Ok(Weight {
                packed: None,
                data: Some(bytes(t)?),
                dims: signed_dims(t.shape()),
                signed: t.dtype() == DataType::I8,
            }),
            (None, None) => Err(invalid("DynamicQuantizeLSTM : a weight is missing")),
        }
    }

    /// The matrix of direction `d`, `k × n`.
    fn matrix(&self, d: usize) -> QuantB<'_> {
        let (k, n) = (self.dims[1] as usize, self.dims[2] as usize);
        match (self.packed, &self.data) {
            (Some(packed), _) => QuantB::Packed(&packed[d]),
            (None, data) => {
                let data = data.as_deref().unwrap_or(&[]);
                QuantB::Plain(QuantOperand { data: &data[d * k * n..], ld: n, signed: self.signed })
            }
        }
    }
}

/// A scale or zero point with the size of its part for one direction.
struct Param<'a> {
    tensor: &'a Tensor<'a>,
    per_direction: usize,
}

impl DynamicQuantizeLstm {
    /// The original's `TryPackWeights`: a weight of `{directions, k, 4·hidden_size}` packed per direction.
    fn try_pack(&self, weight: &Tensor<'_>) -> Result<Option<PackedWeights>, KernelError> {
        let dims = weight.shape().dims();
        let nd = self.base.num_directions();
        if dims.len() != 3
            || dims[0] != nd
            || i64::try_from(dims[2]).ok() != Some(4 * self.base.hidden_size())
        {
            return Ok(None);
        }
        let (k, n) = (dims[1], dims[2]);
        let signed = weight.dtype() == DataType::I8;
        let data = bytes(weight)?;
        let directions = (0..nd)
            .map(|d| {
                let b = QuantOperand { data: &data[d * k * n..], ld: n, signed };
                PackedQuantB::new(self.quant_kernel, false, n, k, b).map_err(math_error)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(PackedWeights { directions, dims: signed_dims(weight.shape()), signed }))
    }

    /// The original's `WeightCheck`: `{directions}` per direction or `{directions, 4·hidden_size}` per column.
    fn weight_check<'a>(&self, t: &'a Tensor<'a>, name: &str) -> Result<Param<'a>, KernelError> {
        let dims = signed_dims(t.shape());
        let (nd, h) = (self.base.num_directions() as i64, self.base.hidden_size());
        let rank_ok = dims.len() == 1 || dims.len() == 2;
        if !rank_ok || (dims.len() == 2 && dims[1] != 4 * h) || dims[0] != nd {
            return Err(invalid(format!(
                "Input {name} must have shape {{{nd}}} for per-tensor/layer quantization or shape {{{nd}, 4*{h}}} \
                 for per-channel quantization. Actual:{}",
                dims_string(&dims)
            )));
        }
        let per_direction = if dims.len() == 2 { dims[1] as usize } else { 1 };
        Ok(Param { tensor: t, per_direction })
    }
}

/// The original's `ZeroPointCheck`: zero points per column must all be zero for `i8` weights and all equal for `u8`.
fn zero_point_check(zero_point: &Tensor<'_>, signed: bool, name: &str) -> Result<(), KernelError> {
    if zero_point.shape().rank() != 2 {
        return Ok(());
    }
    let values = bytes(zero_point)?;
    if signed {
        if values.iter().any(|&v| v != 0) {
            return Err(invalid(format!(
                "DynamicQuantizeLSTM : {name}Weight zero point must be zero"
            )));
        }
    } else if values.iter().any(|&v| v != values[0]) {
        return Err(invalid(format!("DynamicQuantizeLSTM : {name}Weight point must be constant")));
    }
    Ok(())
}

impl OpKernel for DynamicQuantizeLstm {
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        let packed = match input {
            IN_W | IN_R => self.try_pack(weight)?,
            _ => return Ok(false),
        };
        let is_packed = packed.is_some();
        if input == IN_W {
            self.packed_w = packed;
        } else {
            self.packed_r = packed;
        }
        Ok(is_packed)
    }

    fn packed_bytes(&self) -> usize {
        [&self.packed_w, &self.packed_r]
            .into_iter()
            .flatten()
            .flat_map(|p| &p.directions)
            .map(PackedQuantB::size_in_bytes)
            .sum()
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        out.extend(
            [&self.packed_w, &self.packed_r]
                .into_iter()
                .flatten()
                .flat_map(|p| &p.directions)
                .flat_map(PackedQuantB::buffers),
        );
    }

    /// The weight of each direction packed, the same with every kernel: the panels have one layout for all of them.
    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        if input != IN_W && input != IN_R {
            return None;
        }
        let dims = weight.shape().dims();
        let nd = self.base.num_directions();
        if dims.len() != 3
            || dims[0] != nd
            || i64::try_from(dims[2]).ok() != Some(4 * self.base.hidden_size())
        {
            return None;
        }
        let direction = PackedQuantB::bytes_for(dims[2], dims[1]);
        Some(direction.and_then(|d| d.checked_mul(nd)).unwrap_or(usize::MAX))
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (None, Some(self.quant_kernel.name()))
    }

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let w_input = if self.packed_w.is_some() { None } else { ctx.input(IN_W) };
        let r_input = if self.packed_r.is_some() { None } else { ctx.input(IN_R) };
        let w = Weight::of(self.packed_w.as_ref(), w_input)?;
        let r = Weight::of(self.packed_r.as_ref(), r_input)?;
        let x_dims = signed_dims(ctx.required_input(IN_X)?.shape());
        let (nd, h) = (self.base.num_directions(), self.base.hidden_size());
        let common = CommonInputs {
            x: &x_dims,
            w: &w.dims,
            r: &r.dims,
            b: None,
            sequence_lens: None,
            initial_h: None,
        };
        validate_rnn_inputs_of_layout(&common, 4, (nd as i64, h), true)?;
        let w_zero_point =
            self.weight_check(ctx.required_input(IN_W_ZERO_POINT)?, "W_zero_point")?;
        let r_zero_point =
            self.weight_check(ctx.required_input(IN_R_ZERO_POINT)?, "R_zero_point")?;
        let w_scale = self.weight_check(ctx.required_input(IN_W_SCALE)?, "W_scale")?;
        let r_scale = self.weight_check(ctx.required_input(IN_R_SCALE)?, "R_scale")?;
        zero_point_check(w_zero_point.tensor, w.signed, "Input")?;
        zero_point_check(r_zero_point.tensor, r.signed, "Recurrent")?;
        let w_quant = Quant::new(&w, &w_scale, &w_zero_point, self.quant_kernel)?;
        let r_quant = Quant::new(&r, &r_scale, &r_zero_point, self.quant_kernel)?;
        let direction_weights = |d: usize| (w_quant.direction(d), r_quant.direction(d));
        self.base.compute_impl(ctx, (&w.dims, &r.dims), true, &direction_weights)
    }
}

/// A weight with its scales and zero points (the original's `QuantizationParameter`).
struct Quant<'a> {
    weight: &'a Weight<'a>,
    scales: &'a [f32],
    scales_per_direction: usize,
    zero_points: Cow<'a, [u8]>,
    zero_points_per_direction: usize,
    kernel: QuantKernel,
}

impl<'a> Quant<'a> {
    fn new(
        weight: &'a Weight<'a>,
        scale: &Param<'a>,
        zero_point: &Param<'a>,
        kernel: QuantKernel,
    ) -> Result<Self, KernelError> {
        Ok(Quant {
            weight,
            scales: scale.tensor.as_slice::<f32>()?,
            scales_per_direction: scale.per_direction,
            zero_points: bytes(zero_point.tensor)?,
            zero_points_per_direction: zero_point.per_direction,
            kernel,
        })
    }

    /// The quantized weights of direction `d`.
    fn direction(&self, d: usize) -> Weights<'_> {
        let per = self.scales_per_direction;
        Weights::Quant(QuantWeights {
            b: self.weight.matrix(d),
            kernel: self.kernel,
            scales: &self.scales[d * per..(d + 1) * per],
            zero_point: self.zero_points[d * self.zero_points_per_direction],
        })
    }
}
