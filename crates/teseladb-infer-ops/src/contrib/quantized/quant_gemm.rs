// Origin: 0b58cf81712e27776071642ab865f83b28ec9c07ab5379a8f5da16d1346e7089
//! QGemm (026 T266, FR-117), from the original's kernel on the CPU (`quant_gemm.cc`): `alpha · (A - za) · (B - zb)`
//! (A and B transposed first with `transA` and `transB`) plus C in int32, then each sum scaled by
//! `alpha · a_scale · b_scale` (B's scale for the tensor or per column) and, with Y's scale and zero point,
//! requantized into Y, else written as floats. The product is the quantized product of `MatMulIntegerBase`
//! (`quantization::matmul_integer`, with a weight `B` of the graph packed before the first run, transposed first with
//! `transB`).

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, Tensor, TensorError, TensorShape};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::{OutputScale, scale_bias_output};
use teseladb_infer_math::quant::{Requant, RequantScale, Window, requantize_output};

use super::common::{invalid, is_scalar_or_1_element_vector, quant_error};
use crate::math::linalg::gemm::{GemmHelper, broadcast_bias};
use crate::quantization::common::bytes;
use crate::quantization::matmul_integer::{
    Batch, MatMulIntegerBase, gemm_batch, transpose_bytes as transpose,
};

const IN_A: usize = 0;
const IN_A_SCALE: usize = 1;
const IN_A_ZERO_POINT: usize = 2;
const IN_B: usize = 3;
const IN_B_SCALE: usize = 4;
const IN_B_ZERO_POINT: usize = 5;
const IN_C: usize = 6;
const IN_Y_SCALE: usize = 7;
const IN_Y_ZERO_POINT: usize = 8;

/// The kernel of QGemm.
struct QGemm {
    base: MatMulIntegerBase,
    trans_a: bool,
    trans_b: bool,
    alpha: f32,
    float_kernel: FloatKernel,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let trans_b = info.attr_int_or("transB", 0)? != 0;
    let mut base = MatMulIntegerBase::new(info, IN_B);
    base.b_transposed = trans_b;
    Ok(Box::new(QGemm {
        base,
        trans_a: info.attr_int_or("transA", 0)? != 0,
        trans_b,
        alpha: info.attr_float_or("alpha", 1.0)?,
        float_kernel: crate::cpu::float_kernel(info),
    }))
}

/// The original's `CheckInputs`.
fn check_inputs(ctx: &KernelContext<'_>, n: usize) -> Result<(), KernelError> {
    let ensure = |ok: bool, what: &str| if ok { Ok(()) } else { Err(invalid(what)) };
    ensure(
        is_scalar_or_1_element_vector(ctx.required_input(IN_A_SCALE)?),
        "QGemm : scale of input a must be a scalar or 1D tensor of size 1",
    )?;
    ensure(
        is_scalar_or_1_element_vector(ctx.required_input(IN_A_ZERO_POINT)?),
        "QGemm : zero point of input a must be a scalar or 1D tensor of size 1",
    )?;
    let zp = ctx.required_input(IN_B_ZERO_POINT)?.shape().dims().to_vec();
    let scale = ctx.required_input(IN_B_SCALE)?.shape().dims().to_vec();
    let fits = |d: &[usize]| d.is_empty() || (d.len() == 1 && (d[0] == 1 || d[0] == n));
    ensure(
        fits(&zp),
        "QGemm : zero point of input b must be a scalar or 1D tensor of size 1 or N",
    )?;
    ensure(fits(&scale), "QGemm : scale of input b must be a scalar or 1D tensor of size 1 or N")?;
    ensure(
        scale.len() == zp.len() && (scale.is_empty() || scale[0] == zp[0]),
        "QGemm : zero point and scale of input b should have same shape size",
    )?;
    ensure(
        ctx.input(IN_Y_ZERO_POINT).is_none_or(is_scalar_or_1_element_vector),
        "QGemm : zero point of y must be null or a scalar or 1D tensor of size 1",
    )?;
    ensure(
        ctx.input(IN_Y_SCALE).is_none_or(is_scalar_or_1_element_vector),
        "QGemm : scale of y must be null or a scalar or 1D tensor of size 1",
    )
}

impl OpKernel for QGemm {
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
        (Some(self.float_kernel.name()), Some(self.base.kernel.name()))
    }

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(IN_A)?;
        let b_input = if self.base.packed_b.is_some() { None } else { ctx.input(IN_B) };
        let (b_data, b_shape, b_signed) = self.base.b(b_input)?;
        let c = ctx.input(IN_C);
        let empty = TensorShape::scalar();
        let helper = GemmHelper::new(
            a.shape(),
            self.trans_a,
            b_shape,
            self.trans_b,
            c.map_or(&empty, |c| c.shape()),
        )?;
        let (m, n, k) = (helper.m, helper.n, helper.k);
        check_inputs(ctx, n)?;
        let a_signed = a.dtype() == DataType::I8;
        let a_bytes = bytes(a)?;
        let a_data = if self.trans_a { transpose(&a_bytes, k, m) } else { a_bytes.into_owned() };
        let b_data = match b_data {
            Some(b) if self.trans_b => Some(transpose(&b, n, k)),
            Some(b) => Some(b.into_owned()),
            None => None,
        };
        let a_zp = bytes(ctx.required_input(IN_A_ZERO_POINT)?)?[0];
        let b_zp_tensor = ctx.required_input(IN_B_ZERO_POINT)?;
        let b_zp = bytes(b_zp_tensor)?;
        let per_column_zp = !is_scalar_or_1_element_vector(b_zp_tensor);
        let a_scale = ctx.required_input(IN_A_SCALE)?.as_slice::<f32>()?[0];
        let y_scale =
            ctx.input(IN_Y_SCALE).map(|t| t.as_slice::<f32>().map(|s| s[0])).transpose()?;
        let output_scales: Vec<f32> = ctx
            .required_input(IN_B_SCALE)?
            .as_slice::<f32>()?
            .iter()
            .map(|&b| {
                let s = self.alpha * a_scale * b;
                y_scale.map_or(s, |y| s / y)
            })
            .collect();
        let y_zp = ctx.input(IN_Y_ZERO_POINT).map(|t| bytes(t).map(|b| b[0])).transpose()?;
        let c_values =
            c.map(|c| c.as_slice::<i32>().map(|v| (v.to_vec(), *c.shape()))).transpose()?;
        let mut sums = vec![0i32; m * n];
        let at = Batch { a: 0, b: 0, b_zero_point: 0 };
        if m > 0 && n > 0 {
            // `quant_gemm.cc`: `MlasGemm` with the operator's pool.
            gemm_batch(
                &self.base,
                ctx.parallel(),
                (m, n, k),
                (&a_data, a_signed, a_zp),
                (b_data.as_deref(), b_signed),
                (&b_zp, per_column_zp),
                std::slice::from_ref(&at),
                &mut sums,
            )?;
        }
        if let Some((values, shape)) = &c_values {
            let mut bias = vec![0i32; m * n];
            broadcast_bias((m, n), 1, Some((values, shape)), &mut bias);
            for (s, b) in sums.iter_mut().zip(&bias) {
                *s = s.wrapping_add(*b);
            }
        }
        let shape =
            TensorShape::new(&[m, n]).map_err(TensorError::from).map_err(KernelError::Tensor)?;
        let y = ctx.required_output(0, shape)?;
        if m == 0 || n == 0 {
            return Ok(());
        }
        let window = Window { start_m: 0, start_n: 0, count_m: m, count_n: n };
        match y_zp {
            Some(zp_byte) => {
                let scale = if output_scales.len() > 1 {
                    RequantScale::PerColumn(&output_scales)
                } else {
                    RequantScale::PerTensor(output_scales[0])
                };
                if y.dtype() == DataType::I8 {
                    let requant =
                        Requant { bias: None, scale, zero_point: i32::from(zp_byte as i8) };
                    requantize_output(
                        self.float_kernel,
                        &sums,
                        n,
                        y.as_mut_slice::<i8>()?,
                        n,
                        &requant,
                        window,
                    )
                } else {
                    let requant = Requant { bias: None, scale, zero_point: i32::from(zp_byte) };
                    requantize_output(
                        self.float_kernel,
                        &sums,
                        n,
                        y.as_mut_slice::<u8>()?,
                        n,
                        &requant,
                        window,
                    )
                }
                .map_err(quant_error)
            }
            None => {
                let scale = if output_scales.len() > 1 {
                    OutputScale::Column(&output_scales)
                } else {
                    OutputScale::Tensor(output_scales[0])
                };
                scale_bias_output(&sums, n, [m, n], scale, None, y.as_mut_slice::<f32>()?, n)
                    .map_err(|e| invalid(e.to_string()))
            }
        }
    }
}
