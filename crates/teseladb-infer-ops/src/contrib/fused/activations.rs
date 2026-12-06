// Origin: 6149dd882b64952fdf9f0e6090f51afa032c5305267f3a6dfcec36cdcafef81f
// Origin: a1f2edae4d4b644502f94093019b250c1281e988eb5aed2f2fb6164af1cbea20
//! The activations of the original's `contrib_ops/cpu/activations` (026 T264, FR-117): ScaledTanh and
//! ParametricSoftplus, which it registers in the standard domain from version 1 on float as element-wise functors
//! (their `alpha` and `beta` must be on the node: their schema has no default), and QuickGelu of its own domain,
//! `x * logistic(alpha * x)` with `alpha` 1.702 unless the node gives another: with `alpha` 1 the SiLU of
//! `teseladb-infer-math`, otherwise the product by `alpha`, the logistic function and the product by `x`, as the
//! original calls its math library. ThresholdedRelu of versions 1 to 9, which the same file registers, is in the
//! activation family with its other versions.

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer_math::func;
use teseladb_infer_math::platform::FloatKernel;

use crate::activation::{Activation, boxed, vectorized};
use crate::math::unary::{ELEMENTS_PER_TASK, Split};

/// The default `alpha` of QuickGelu.
const QUICK_GELU_ALPHA: f32 = 1.702;

/// The functor `kind` of the node's attributes, as the original's `ElementWiseKernel` builds it.
fn element_wise(kind: &str, info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::create(kind, &|name| info.attribute(name))?)
}

pub(super) fn create_scaled_tanh(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    element_wise("ScaledTanh", info)
}

pub(super) fn create_parametric_softplus(
    info: &KernelInfo<'_>,
) -> Result<Box<dyn OpKernel>, KernelError> {
    element_wise("ParametricSoftplus", info)
}

/// The kernel of QuickGelu.
struct QuickGelu {
    alpha: f32,
    kernel: FloatKernel,
}

impl OpKernel for QuickGelu {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let (alpha, kernel) = (self.alpha, self.kernel);
        // `contrib_ops/cpu/activations.h:71-99`: tasks of 4,096 elements to `TryBatchParallelFor`.
        let split = Split::Stretches(ELEMENTS_PER_TASK);
        if alpha == 1.0 {
            return vectorized(ctx, split, &|x, y| func::silu(kernel, x, y));
        }
        vectorized(ctx, split, &|x, y| {
            for (o, &v) in y.iter_mut().zip(x) {
                *o = v * alpha;
            }
            func::logistic_in_place(kernel, y);
            for (o, &v) in y.iter_mut().zip(x) {
                *o *= v;
            }
            Ok(())
        })
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

pub(super) fn create_quick_gelu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(QuickGelu {
        alpha: info.attr_float_or("alpha", QUICK_GELU_ALPHA)?,
        kernel: crate::cpu::float_kernel(info),
    }))
}
