// Origin: c1f3a48a8f97025183849931e70bdf94c1ea252eb019286df2ff4268b75e4c5a
// Origin: e93389f68a4301bb656f3b7e69fad70bdb5afa83a193b37aace33d05b2ebfdd6
//! MatMulInteger16 (026 T266, FR-117), from the original's kernel on the CPU (`matmul_integer16.cc`,
//! `matmul_integer16.h`): the product of two int16 matrices (batched as MatMul batches them) with each product and
//! sum in int32, as the original's `EigenCastGEMM` casts both operands to int32 before the product.

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};

use crate::math::linalg::matmul_helper::MatMulComputeHelper;

/// The kernel of MatMulInteger16.
struct MatMulInteger16;

pub(super) fn create(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(MatMulInteger16))
}

impl OpKernel for MatMulInteger16 {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let b = ctx.required_input(1)?;
        let helper =
            MatMulComputeHelper::compute(a.shape(), b.shape(), (false, false), (false, false))?;
        let y = ctx.required_output(0, helper.output_shape()?)?.as_mut_slice::<i32>()?;
        if y.is_empty() {
            return Ok(());
        }
        let (a, b) = (a.as_slice::<i16>()?, b.as_slice::<i16>()?);
        let (m, n, k) = (helper.m(), helper.n(), helper.k());
        for ((&lo, &ro), &oo) in
            helper.left_offsets().iter().zip(helper.right_offsets()).zip(helper.output_offsets())
        {
            for i in 0..m {
                for j in 0..n {
                    y[oo + i * n + j] = (0..k)
                        .map(|p| {
                            i32::from(a[lo + i * k + p]).wrapping_mul(i32::from(b[ro + p * n + j]))
                        })
                        .fold(0i32, i32::wrapping_add);
                }
            }
        }
        Ok(())
    }
}
