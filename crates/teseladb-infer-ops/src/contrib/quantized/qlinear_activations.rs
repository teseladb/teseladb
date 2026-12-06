// Origin: ae800686c053b8482a94c20db351b70d3991486a12fdccc56af5fbb24a0631fb
// Origin: 6a1a8d5bcb8fcc51d57257646e0c66698f7f74d2ffd00e59a192484d0538c3df
//! QLinearLeakyRelu and QLinearSigmoid (026 T266, FR-117), from the original's kernels on the CPU
//! (`qlinear_activations.cc`, `qlinear_activations.h`): a lookup table of the activation over the 256 values of the
//! type. When the scales and zero points are weights of the graph, the table is built once with the kernel
//! (`BuildLookupTableIfFixed`, through [`KernelInfo::try_get_constant_input`]); else at each run.

use std::marker::PhantomData;

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer_math::func::logistic;
use teseladb_infer_math::platform::FloatKernel;

use super::common::{Q8, constant_or_missing, invalid};
use super::qlinear_lookup_table::{TABLE_SIZE, build_lookup_table, lookup_table_transform};
use crate::quantization::common::bytes;

/// The activation of a lookup-table kernel.
#[derive(Clone, Copy)]
enum Activation {
    LeakyRelu { alpha: f32 },
    Sigmoid,
}

impl Activation {
    /// The activation over `input`: LeakyRelu value by value, Sigmoid through `MlasComputeLogistic`.
    fn apply(
        self,
        kernel: FloatKernel,
        input: &[f32],
        output: &mut [f32],
    ) -> Result<(), KernelError> {
        match self {
            Activation::LeakyRelu { alpha } => {
                for (y, &v) in output.iter_mut().zip(input) {
                    *y = if v >= 0.0 { v } else { alpha * v };
                }
                Ok(())
            }
            Activation::Sigmoid => {
                logistic(kernel, input, output).map_err(|e| invalid(format!("{e:?}")))
            }
        }
    }
}

/// The original's `QLinearLookupBase<T>` with its activation.
struct QLinearLookup<T> {
    activation: Activation,
    kernel: FloatKernel,
    fixed_lookup_table: Option<[u8; TABLE_SIZE]>,
    _t: PhantomData<T>,
}

impl<T: Q8> QLinearLookup<T> {
    /// The kernel, with its table built when the four parameters are constant (`BuildLookupTableIfFixed`).
    fn new(info: &KernelInfo<'_>, activation: Activation) -> Result<Self, KernelError> {
        let kernel = crate::cpu::float_kernel(info);
        let transform = |x: &[f32], y: &mut [f32]| activation.apply(kernel, x, y);
        let fixed = match (
            info.try_get_constant_input(1),
            constant_or_missing(info, 2),
            info.try_get_constant_input(3),
            constant_or_missing(info, 4),
        ) {
            (Some(x_scale), Some(x_zp), Some(y_scale), Some(y_zp)) => {
                Some(build_lookup_table::<T>(kernel, x_scale, x_zp, y_scale, y_zp, &transform)?)
            }
            _ => None,
        };
        Ok(QLinearLookup { activation, kernel, fixed_lookup_table: fixed, _t: PhantomData })
    }
}

pub(super) fn create_leaky_relu<T: Q8>(
    info: &KernelInfo<'_>,
) -> Result<Box<dyn OpKernel>, KernelError> {
    let alpha = info.attr_float_or("alpha", 0.01)?;
    Ok(Box::new(QLinearLookup::<T>::new(info, Activation::LeakyRelu { alpha })?))
}

pub(super) fn create_sigmoid<T: Q8>(
    info: &KernelInfo<'_>,
) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(QLinearLookup::<T>::new(info, Activation::Sigmoid)?))
}

impl<T: Q8> OpKernel for QLinearLookup<T> {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let table = match self.fixed_lookup_table {
            Some(table) => table,
            None => {
                let transform = |i: &[f32], o: &mut [f32]| self.activation.apply(self.kernel, i, o);
                build_lookup_table::<T>(
                    self.kernel,
                    ctx.required_input(1)?,
                    ctx.input(2),
                    ctx.required_input(3)?,
                    ctx.input(4),
                    &transform,
                )?
            }
        };
        let x_bytes = bytes(x)?;
        let mut y_bytes = vec![0u8; x_bytes.len()];
        lookup_table_transform(ctx.parallel(), &x_bytes, &table, &mut y_bytes);
        let y = ctx.required_output(0, *x.shape())?.as_mut_slice::<T>()?;
        for (out, &byte) in y.iter_mut().zip(&y_bytes) {
            *out = T::from_i32(i32::from(byte));
        }
        Ok(())
    }
}
