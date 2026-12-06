// Origin: a618b3ba5da1466b6a71b8344b590984e515f596e5dfd9bfe9acc2aff44f4573
//! DynamicQuantizeMatMul and MatMulIntegerToFloat (026 T266, FR-117), from the original's kernels on the CPU
//! (`dynamic_quantize_matmul.cc`): the quantized product of `MatMulIntegerBase` (`quantization::matmul_integer`, with
//! a weight `B` packed before the first run) with each sum scaled by A's scale times B's (for the tensor or per
//! column) and the bias added by each share of the batched product on its own thread, through the scale-and-bias
//! output of `teseladb-infer-math` (the original's `MLAS_QGEMM_SCALE_BIAS_OUTPUT_PROCESSOR`). DynamicQuantizeMatMul
//! first quantizes A to uint8 over its range with zero (`GetQuantizationParameter`, `ParQuantizeLinearStd`). A scale
//! the product cannot take is applied to the output after it (`ScaleOutput`). The original's dynamic quantization
//! with an external library (`USE_KLEIDIAI`) stays out with that library.

use std::borrow::Cow;
use std::ops::Range;

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, Tensor, TensorShape};
use teseladb_infer_math::inplace::StridedMut;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::{OutputScale, qgemm_batch_with, scale_bias_output};

use super::common::{first, invalid, is_scalar_or_1_element_vector, quant_error};
use crate::math::binary::broadcast::Layout;
use crate::math::linalg::matmul_helper::MatMulComputeHelper;
use crate::quantization::common::{bytes, is_b_quant_param_supported, quant_param_offsets};
use crate::quantization::matmul_integer::{Batch, MatMulIntegerBase, products};
use crate::quantization::qmath::{get_quantization_parameter, par_quantize_linear_std};

/// A of the product: its bytes, shape, scale, zero point and sign.
struct QuantA<'a> {
    data: &'a [u8],
    shape: &'a TensorShape,
    scale: f32,
    zero_point: u8,
    signed: bool,
}

/// The original's `MatMulIntegerToFloatBase::ComputeCommon`.
fn compute_common(
    base: &MatMulIntegerBase,
    ctx: &mut KernelContext<'_>,
    a: &QuantA<'_>,
    b_input: Option<&Tensor<'_>>,
    b_scale: Option<&Tensor<'_>>,
    b_zp: Option<&Tensor<'_>>,
    bias: Option<&Tensor<'_>>,
) -> Result<TensorShape, KernelError> {
    let (b_data, b_shape, b_signed) = base.b(b_input)?;
    let helper = MatMulComputeHelper::compute(a.shape, b_shape, (false, false), (false, false))?;
    let (m, n, k) = (helper.m(), helper.n(), helper.k());
    if let Some(bias) = bias {
        let size = bias.shape().dims().iter().product::<usize>();
        if size != n {
            return Err(invalid(format!(
                "bias tensor's element count must equal B's last dimension ({n}), but got {size}"
            )));
        }
    }
    let (b_zero_points, per_column): (Cow<'_, [u8]>, bool) = match b_zp {
        Some(z) => {
            if !is_b_quant_param_supported(z.shape(), b_shape) {
                return Err(invalid("MatmulInteger : b zero point is not valid"));
            }
            (bytes(z)?, !is_scalar_or_1_element_vector(z))
        }
        None => (Cow::Owned(vec![0]), false),
    };
    let zp_offsets = match b_zp {
        Some(z) => quant_param_offsets(z.shape(), b_shape, helper.right_offsets(), k)?,
        None => vec![0; helper.right_offsets().len()],
    };
    let (scales, scale_per_column, scale_offsets) = match b_scale {
        Some(s) if !is_scalar_or_1_element_vector(s) => {
            let values: Vec<f32> = s.as_slice::<f32>()?.iter().map(|&v| a.scale * v).collect();
            (values, true, quant_param_offsets(s.shape(), b_shape, helper.right_offsets(), k)?)
        }
        Some(s) => (vec![a.scale * first::<f32>(s)?], false, vec![0; helper.right_offsets().len()]),
        None => (vec![a.scale], false, vec![0; helper.right_offsets().len()]),
    };
    let bias = bias.map(|b| b.as_slice::<f32>()).transpose()?;
    let output_shape = helper.output_shape()?;
    let parallel = ctx.parallel();
    let y = ctx.required_output(0, output_shape)?.as_mut_slice::<f32>()?;
    if y.is_empty() {
        return Ok(output_shape);
    }
    // The output's matrices follow one another, as the original's `y_data + helper.OutputOffsets()[i]` of `M · N`.
    if helper.output_offsets().iter().enumerate().any(|(i, &out)| out != i * m * n) {
        return Err(invalid("MatmulInteger : the output's matrices are not contiguous"));
    }
    let batch: Vec<Batch> = (0..helper.output_offsets().len())
        .map(|i| Batch {
            a: helper.left_offsets()[i],
            b: helper.right_offsets()[i],
            b_zero_point: zp_offsets[i],
        })
        .collect();
    let products = products(
        base,
        (m, n, k),
        (a.data, a.signed, a.zero_point),
        (b_data.as_deref(), b_signed),
        (&b_zero_points, per_column),
        &batch,
    )?;
    // `dynamic_quantize_matmul.cc:136-161`: one `MlasGemmBatch` with the operator's pool, each share scaling its own
    // sums and adding the bias into its rows and columns of the output (`MLAS_QGEMM_SCALE_BIAS_OUTPUT_PROCESSOR`).
    let process = |index: usize,
                   columns: Range<usize>,
                   sums: &mut StridedMut<'_, i32>,
                   out: &mut StridedMut<'_, f32>| {
        let scale = if scale_per_column {
            OutputScale::Column(&scales[scale_offsets[index] + columns.start..])
        } else {
            OutputScale::Tensor(scales[0])
        };
        let bias = bias.map(|b| &b[columns.start..]);
        let ld = columns.len();
        for row in 0..sums.rows() {
            scale_bias_output(sums.row(row), ld, [1, ld], scale, bias, out.row_mut(row), ld)?;
        }
        Ok(())
    };
    let mut c = vec![0i32; m * n * batch.len()];
    let len = (m * n).max(1);
    let outputs = c.chunks_mut(len).take(batch.len()).collect();
    let processed = y.chunks_mut(len).take(batch.len()).collect();
    qgemm_batch_with(parallel, base.kernel, (&products, outputs, n), (processed, n), &process)
        .map_err(|e| invalid(e.to_string()))?;
    Ok(output_shape)
}

/// The kernel of DynamicQuantizeMatMul.
struct DynamicQuantizeMatMul {
    base: MatMulIntegerBase,
    kernel: FloatKernel,
}

/// The kernel of MatMulIntegerToFloat.
struct MatMulIntegerToFloat {
    base: MatMulIntegerBase,
}

const IN_B: usize = 1;

pub(super) fn create_dynamic(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let mut base = MatMulIntegerBase::new(info, IN_B);
    // A is quantized to uint8.
    base.a_signed = false;
    Ok(Box::new(DynamicQuantizeMatMul { base, kernel: crate::cpu::float_kernel(info) }))
}

pub(super) fn create_to_float(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(MatMulIntegerToFloat { base: MatMulIntegerBase::new(info, IN_B) }))
}

impl OpKernel for DynamicQuantizeMatMul {
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        self.base.pre_pack(input, weight)
    }

    fn packed_bytes(&self) -> usize {
        self.base.packed_bytes()
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        self.base.packed_buffers(out);
    }

    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        self.base.pre_pack_bound(input, weight)
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), Some(self.base.kernel.name()))
    }

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let b = if self.base.packed_b.is_some() { None } else { ctx.input(IN_B) };
        let b_scale = ctx.required_input(2)?;
        let b_zp = ctx.input(3);
        let bias = ctx.input(4);
        let a_data = a.as_slice::<f32>()?;
        let parallel = ctx.parallel();
        let (a_scale, a_zero_point) =
            get_quantization_parameter::<u8>(parallel, self.kernel, a_data);
        let mut a_quant = vec![0u8; a_data.len()];
        par_quantize_linear_std(parallel, self.kernel, a_data, &mut a_quant, a_scale, a_zero_point)
            .map_err(quant_error)?;
        let (_, b_shape, _) = self.base.b(b)?;
        let b_shape = *b_shape;
        let is_b_scale_supported = is_b_quant_param_supported(b_scale.shape(), &b_shape);
        let quant_a = QuantA {
            data: &a_quant,
            shape: a.shape(),
            scale: a_scale,
            zero_point: a_zero_point,
            signed: false,
        };
        let supported_scale = is_b_scale_supported.then_some(b_scale);
        let shape = compute_common(&self.base, ctx, &quant_a, b, supported_scale, b_zp, bias)?;
        if !is_b_scale_supported {
            apply_scale(ctx, shape, b_scale)?;
        }
        Ok(())
    }
}

/// The original's `FixupScaleTensor`: A's and B's scales swapped when their shapes say the fusion put them the other
/// way round.
fn fixup_scale_tensor<'a>(
    a_scale: &'a Tensor<'a>,
    b_scale: &'a Tensor<'a>,
) -> (&'a Tensor<'a>, &'a Tensor<'a>) {
    let a_dims = a_scale.shape().dims();
    let b_dims = b_scale.shape().dims();
    if !is_scalar_or_1_element_vector(a_scale) {
        if a_dims.len() == 1 || a_dims[a_dims.len() - 1] != 1 {
            return (b_scale, a_scale);
        }
    } else if !is_scalar_or_1_element_vector(b_scale)
        && b_dims.len() > 1
        && b_dims[b_dims.len() - 2] != 1
    {
        return (b_scale, a_scale);
    }
    (a_scale, b_scale)
}

impl OpKernel for MatMulIntegerToFloat {
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        self.base.pre_pack(input, weight)
    }

    fn packed_bytes(&self) -> usize {
        self.base.packed_bytes()
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        self.base.packed_buffers(out);
    }

    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        self.base.pre_pack_bound(input, weight)
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (None, Some(self.base.kernel.name()))
    }

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let b = if self.base.packed_b.is_some() { None } else { ctx.input(IN_B) };
        let (a_scale, b_scale) = fixup_scale_tensor(ctx.required_input(2)?, ctx.required_input(3)?);
        let is_a_scale_scalar = is_scalar_or_1_element_vector(a_scale);
        let (_, b_shape, _) = self.base.b(b)?;
        let b_shape = *b_shape;
        let is_b_scale_supported = is_b_quant_param_supported(b_scale.shape(), &b_shape);
        let a_zero_point = match ctx.input(4) {
            None => 0,
            Some(z) if is_scalar_or_1_element_vector(z) => bytes(z)?.first().copied().unwrap_or(0),
            Some(_) => {
                return Err(invalid(
                    "MatMulIntegerToFloat : input a zero point must be a scalar or 1D tensor of size 1. Per-Channel \
                     is not supported yet.",
                ));
            }
        };
        let a_bytes = bytes(a)?;
        let quant_a = QuantA {
            data: &a_bytes,
            shape: a.shape(),
            scale: if is_a_scale_scalar { first::<f32>(a_scale)? } else { 1.0 },
            zero_point: a_zero_point,
            signed: a.dtype() == DataType::I8,
        };
        let supported_scale = is_b_scale_supported.then_some(b_scale);
        let (b_zp, bias) = (ctx.input(5), ctx.input(6));
        let shape = compute_common(&self.base, ctx, &quant_a, b, supported_scale, b_zp, bias)?;
        if !is_a_scale_scalar {
            apply_scale(ctx, shape, a_scale)?;
        }
        if !is_b_scale_supported {
            apply_scale(ctx, shape, b_scale)?;
        }
        Ok(())
    }
}

/// The original's `ScaleOutput`: each element of the output times the element of `scale` broadcast to it.
fn apply_scale(
    ctx: &mut KernelContext<'_>,
    shape: TensorShape,
    scale: &Tensor<'_>,
) -> Result<(), KernelError> {
    let scale_values = scale.as_slice::<f32>()?;
    let parallel = ctx.parallel();
    let y = ctx.required_output(0, shape)?;
    let layout = Layout::with_shape(shape, &[shape, *scale.shape()])?;
    let values = y.as_slice::<f32>()?.to_vec();
    let out = y.as_mut_slice::<f32>()?;
    // The original's `ScaleOutput` broadcasts without its thread pool: the calling thread.
    layout.fill(parallel, None, out, &|o: &[usize]| values[o[0]] * scale_values[o[1]]);
    Ok(())
}
