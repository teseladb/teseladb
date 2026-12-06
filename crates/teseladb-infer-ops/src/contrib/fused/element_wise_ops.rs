// Origin: 6bf86bc818e2df141539d71ec471e4842dfcf2d5ab18fe7f6fa779af5bac6cb0
// Origin: 0f5fa27222cf33e6b803548e342ae60cd265213b09b8aacc89be6a36b6027b3d
//! Affine and Scale of the old experimental set (026 T264, FR-117), which the original's `element_wise_ops` of its own
//! operators registers in the standard domain from version 1 on float: `alpha * x + beta` and `scale * x`, element by
//! element as its Eigen expressions, with the defaults of their schemas (`alpha` 1, `beta` 0, `scale` 1).

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};

use crate::activation::stretches;
use crate::math::unary::ELEMENTS_PER_TASK;

/// Output 0, of the shape of input 0, each element `f` of the input's, in stretches over the job's threads.
fn map(ctx: &mut KernelContext<'_>, f: &(dyn Fn(f32) -> f32 + Sync)) -> Result<(), KernelError> {
    let input = ctx.required_input(0)?;
    let parallel = ctx.parallel();
    let x = input.as_slice::<f32>()?;
    let y = ctx.required_output(0, *input.shape())?.as_mut_slice::<f32>()?;
    stretches(parallel, x, y, ELEMENTS_PER_TASK, &|input, output| {
        for (o, &v) in output.iter_mut().zip(input) {
            *o = f(v);
        }
        Ok::<(), KernelError>(())
    })
}

/// The kernel of Affine.
struct Affine {
    alpha: f32,
    beta: f32,
}

impl OpKernel for Affine {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let (alpha, beta) = (self.alpha, self.beta);
        map(ctx, &|x| alpha * x + beta)
    }
}

pub(super) fn create_affine(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Affine {
        alpha: info.attr_float_or("alpha", 1.0)?,
        beta: info.attr_float_or("beta", 0.0)?,
    }))
}

/// The kernel of Scale.
struct Scale {
    scale: f32,
}

impl OpKernel for Scale {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let scale = self.scale;
        map(ctx, &|x| scale * x)
    }
}

pub(super) fn create_scale(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Scale { scale: info.attr_float_or("scale", 1.0)? }))
}
