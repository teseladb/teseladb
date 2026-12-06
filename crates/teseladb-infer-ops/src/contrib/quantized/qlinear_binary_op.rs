// Origin: f8b76115c73215e43fcd27a97f024560adbf5a1f6ccaf08ae3bade496356e815
// Origin: 5a6ba46047dd77b6ebc20f32e0ac5dcfd5d4be329989e7a777d17ca96bac9a68
//! QLinearAdd and QLinearMul (026 T266, FR-117), from the original's kernels on the CPU (`qlinear_binary_op.cc`,
//! `qlinear_binary_op.h`): A and B broadcast, each element of C the quantized sum or product of the dequantized
//! elements, through `MlasQLinearAdd` and `MlasQLinearMul` of `teseladb-infer-math`. As the original's broadcast
//! helper, a span where one input is a scalar runs the kernel with that scalar, the scalar first input passed second.

use std::marker::PhantomData;

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::TensorShape;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::quant::{QLinearParams, QuantError, qlinear_add, qlinear_mul};

use super::common::{Q8, quant_error, scale_at, zero_point_at};
use crate::math::binary::broadcast::{Layout, Split};

/// A binary kernel of `teseladb-infer-math`.
type BinaryFn<T> =
    fn(FloatKernel, &[T], &[T], bool, &QLinearParams, &mut [T]) -> Result<(), QuantError>;

/// The kernel of QLinearAdd or QLinearMul of `T`.
struct QLinearBinary<T> {
    op: BinaryFn<T>,
    kernel: FloatKernel,
    _t: PhantomData<T>,
}

pub(super) fn create_add<T: Q8>(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(QLinearBinary::<T> {
        op: qlinear_add::<T>,
        kernel: crate::cpu::float_kernel(info),
        _t: PhantomData,
    }))
}

pub(super) fn create_mul<T: Q8>(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(QLinearBinary::<T> {
        op: qlinear_mul::<T>,
        kernel: crate::cpu::float_kernel(info),
        _t: PhantomData,
    }))
}

impl<T: Q8> OpKernel for QLinearBinary<T> {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a_scale = scale_at(
            ctx,
            1,
            "MatmulInteger : input1 A_scale must be a scalar or 1D tensor of size 1",
        )?;
        let a_zp: T = zero_point_at(
            ctx,
            2,
            "MatmulInteger : input1 A_zero_point must be a scalar or 1D tensor of size 1 if given",
        )?;
        let b_scale = scale_at(
            ctx,
            4,
            "MatmulInteger : input1 B_scale must be a scalar or 1D tensor of size 1",
        )?;
        let b_zp: T = zero_point_at(
            ctx,
            5,
            "MatmulInteger : input1 B_zero_point must be a scalar or 1D tensor of size 1 if given",
        )?;
        let c_scale = scale_at(
            ctx,
            6,
            "MatmulInteger : input1 C_scale must be a scalar or 1D tensor of size 1",
        )?;
        let c_zp: T = zero_point_at(
            ctx,
            7,
            "MatmulInteger : input1 C_zero_point must be a scalar or 1D tensor of size 1 if given",
        )?;
        let a_tensor = ctx.required_input(0)?;
        let b_tensor = ctx.required_input(3)?;
        let shapes: [TensorShape; 2] = [*a_tensor.shape(), *b_tensor.shape()];
        let layout = Layout::new(&shapes)?;
        let a = a_tensor.as_slice::<T>()?;
        let b = b_tensor.as_slice::<T>()?;
        let ab = QLinearParams::new(
            a_scale,
            a_zp.to_i32(),
            b_scale,
            b_zp.to_i32(),
            c_scale,
            c_zp.to_i32(),
        );
        let ba = QLinearParams::new(
            b_scale,
            b_zp.to_i32(),
            a_scale,
            a_zp.to_i32(),
            c_scale,
            c_zp.to_i32(),
        );
        let parallel = ctx.parallel();
        let c = ctx.required_output(0, layout.shape())?.as_mut_slice::<T>()?;
        let (op, kernel) = (self.op, self.kernel);
        if a.len() == c.len() && b.len() == c.len() {
            return op(kernel, a, b, false, &ab, c).map_err(quant_error);
        }
        if b.len() == 1 && a.len() == c.len() {
            return op(kernel, a, b, true, &ab, c).map_err(quant_error);
        }
        if a.len() == 1 && b.len() == c.len() {
            return op(kernel, b, a, true, &ba, c).map_err(quant_error);
        }
        // A general broadcast: each element of C from the elements of A and B at its place.
        let one = |offsets: &[usize]| -> T {
            let mut out = [T::default()];
            match op(
                kernel,
                &a[offsets[0]..=offsets[0]],
                &b[offsets[1]..=offsets[1]],
                true,
                &ab,
                &mut out,
            ) {
                Ok(()) => out[0],
                Err(_) => T::default(),
            }
        };
        // Split as the original's `QLinearImpl` splits its broadcast: elements of one byte, a unit cost of 1.
        let split = Split::of_two(shapes[0].dims(), shapes[1].dims(), (1, 1, 1), 1.0);
        layout.fill(parallel, Some(&split), c, &one);
        Ok(())
    }
}
