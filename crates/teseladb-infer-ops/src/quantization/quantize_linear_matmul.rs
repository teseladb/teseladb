// Origin: 9d9430b5aff66cfd785a0d0f02c9b092dea95a5f74a446ab168c5c67a74f24ab
// Origin: 33e7429923d400a992f24b9c12d8fc7aa66e4159e34ff8fae250655dac4e25c9
//! QLinearMatMul of the standard domain (026 T260, FR-117), from the original's `quantize_linear_matmul.cc` and
//! `.h`: the checks of the scales and zero points, the batched quantized product of [`super::matmul_integer`] (with
//! its packed weight `B`), and each product's 32-bit sums requantized into the output with the scale
//! `a_scale · b_scale / y_scale`, for the tensor or per column, and the output's zero point (the original's
//! `MLAS_QGEMM_REQUANT_OUTPUT_PROCESSOR`, that is `MlasRequantizeOutput`).

use std::borrow::Cow;

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::quant::{QuantByte, Requant, RequantScale, Window, requantize_output};

use super::common::{
    bytes, def, first_byte, invalid, is_b_quant_param_supported, is_scalar_or_1_element_vector,
    quant_param_offsets,
};
use super::matmul_integer::{Batch, MatMulIntegerBase, gemm};
use crate::math::linalg::matmul_helper::MatMulComputeHelper;

const IN_A: usize = 0;
const IN_A_SCALE: usize = 1;
const IN_A_ZERO_POINT: usize = 2;
const IN_B: usize = 3;
const IN_B_SCALE: usize = 4;
const IN_B_ZERO_POINT: usize = 5;
const IN_Y_SCALE: usize = 6;
const IN_Y_ZERO_POINT: usize = 7;

/// The kernel of QLinearMatMul.
struct QLinearMatMul {
    base: MatMulIntegerBase,
    float_kernel: FloatKernel,
}

fn enforce(condition: bool, message: &str) -> Result<(), KernelError> {
    if condition { Ok(()) } else { Err(invalid(message)) }
}

impl QLinearMatMul {
    fn requantize<T: QuantByte + Element>(
        &self,
        sums: &[i32],
        y: &mut Tensor<'_>,
        offsets: &[usize],
        (m, n): (usize, usize),
        (scales, scale_offsets, zero_point): (&[f32], &[usize], i32),
    ) -> Result<(), KernelError> {
        let out = y.as_mut_slice::<T>()?;
        for (i, &o) in offsets.iter().enumerate() {
            let scale = if scales.len() > 1 {
                RequantScale::PerColumn(&scales[scale_offsets[i]..])
            } else {
                RequantScale::PerTensor(scales[0])
            };
            let requant = Requant { bias: None, scale, zero_point };
            let window = Window { start_m: 0, start_n: 0, count_m: m, count_n: n };
            requantize_output(
                self.float_kernel,
                &sums[i * m * n..],
                n,
                &mut out[o..],
                n,
                &requant,
                window,
            )
            .map_err(|e| invalid(format!("{e:?}")))?;
        }
        Ok(())
    }
}

impl OpKernel for QLinearMatMul {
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

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(IN_A)?;
        let b_input = if self.base.packed_b.is_some() { None } else { ctx.input(IN_B) };
        let (b_data, b_shape, b_signed) = self.base.b(b_input)?;
        let a_offset = ctx.required_input(IN_A_ZERO_POINT)?;
        let b_offset = ctx.required_input(IN_B_ZERO_POINT)?;
        let y_offset = ctx.required_input(IN_Y_ZERO_POINT)?;
        enforce(
            is_scalar_or_1_element_vector(a_offset),
            "QLinearMatmul : input zero point must be a scalar or 1D tensor of size 1",
        )?;
        enforce(
            is_b_quant_param_supported(b_offset.shape(), b_shape),
            "QLinearMatmul : weight zero point must be a scalar, 1D tensor of size 1, or last to second dimension \
             is 1",
        )?;
        enforce(
            is_scalar_or_1_element_vector(y_offset),
            "QLinearMatmul : result zero point must be a scalar or 1D tensor of size 1",
        )?;
        let a_scale = ctx.required_input(IN_A_SCALE)?;
        let b_scale = ctx.required_input(IN_B_SCALE)?;
        let y_scale = ctx.required_input(IN_Y_SCALE)?;
        enforce(
            is_scalar_or_1_element_vector(a_scale),
            "QLinearMatmul : input scale must be a scalar or 1D tensor of size 1",
        )?;
        enforce(
            is_b_quant_param_supported(b_scale.shape(), b_shape),
            "QLinearMatmul : weight scale must be a scalar, 1D tensor of size 1, or last to second dimension is 1",
        )?;
        enforce(
            is_scalar_or_1_element_vector(y_scale),
            "QLinearMatmul : result scale must be a scalar or 1D tensor of size 1",
        )?;
        let helper =
            MatMulComputeHelper::compute(a.shape(), b_shape, (false, false), (false, false))?;
        let (right, k) = (helper.right_offsets(), helper.k());
        let zp_offsets = quant_param_offsets(b_offset.shape(), b_shape, right, k)?;
        let scale_offsets = quant_param_offsets(b_scale.shape(), b_shape, right, k)?;
        let a_scale = a_scale.as_slice::<f32>()?[0];
        let y_scale = y_scale.as_slice::<f32>()?[0];
        let output_scales: Vec<f32> =
            b_scale.as_slice::<f32>()?.iter().map(|&b| a_scale * b / y_scale).collect();
        let output_offset = match y_offset.dtype() {
            DataType::I8 => i32::from(y_offset.as_slice::<i8>()?[0]),
            _ => i32::from(y_offset.as_slice::<u8>()?[0]),
        };
        let a_bytes = bytes(a)?;
        let a_signed = a.dtype() == DataType::I8;
        let zero_point_a = first_byte(a_offset)?;
        let b_zero_points: Cow<'_, [u8]> = bytes(b_offset)?;
        let per_column = !is_scalar_or_1_element_vector(b_offset);
        let y = ctx.required_output(0, helper.output_shape()?)?;
        if y.is_empty() {
            return Ok(());
        }
        let (m, n) = (helper.m(), helper.n());
        let mut sums = vec![0i32; m * n * helper.output_offsets().len()];
        for i in 0..helper.output_offsets().len() {
            let at =
                Batch { a: helper.left_offsets()[i], b: right[i], b_zero_point: zp_offsets[i] };
            gemm(
                &self.base,
                (m, n, k),
                (&a_bytes, a_signed, zero_point_a),
                (b_data.as_deref(), b_signed),
                (&b_zero_points, per_column),
                &at,
                &mut sums[i * m * n..],
            )?;
        }
        let params = (&output_scales[..], &scale_offsets[..], output_offset);
        let offsets = helper.output_offsets();
        match y.dtype() {
            DataType::I8 => self.requantize::<i8>(&sums, y, offsets, (m, n), params),
            _ => self.requantize::<u8>(&sums, y, offsets, (m, n), params),
        }
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.float_kernel.name()), Some(self.base.kernel.name()))
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(QLinearMatMul {
        base: MatMulIntegerBase::new(info, IN_B),
        float_kernel: crate::cpu::float_kernel(info),
    }))
}

/// Registers the kernels of QLinearMatMul: `u8` with a weight of `u8` or `i8`, and `i8` with a weight of `i8`.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    const U8: &[DataType] = &[DataType::U8];
    const I8: &[DataType] = &[DataType::I8];
    const BOTH: &[DataType] = &[DataType::U8, DataType::I8];
    const FLOAT: &[DataType] = &[DataType::F32];
    for (act, weight) in [(U8, BOTH), (I8, I8)] {
        registry.register(
            def("QLinearMatMul", (10, Some(20)), &[("T1", act), ("T2", weight), ("T3", act)]),
            create,
        )?;
        registry.register(
            def(
                "QLinearMatMul",
                (21, None),
                &[("TS", FLOAT), ("T1", act), ("T2", weight), ("T3", act)],
            ),
            create,
        )?;
    }
    Ok(())
}
