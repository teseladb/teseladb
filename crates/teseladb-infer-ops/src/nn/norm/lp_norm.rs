// Origin: 2d6e3efe96a29f6314aa0ee4cd459cfcaa51871eef04be26ab323fa0a0053b56
// Origin: 930daf7945ac9978b49a83bfbf28fb7405b59da98198c59d48591e11b56da24a
//! LpNormalization (026 T252, FR-117), from the original's kernel on the CPU (`lp_norm.cc` and `lp_norm.h` of
//! `core/providers/cpu/nn`).
//!
//! Each vector along `axis` is divided by its norm of order `p` (1: the sum of the absolute values; 2: the root of
//! the sum of the squares, Eigen's `lpNorm`), and a vector whose norm is 0 becomes zeros.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::DataType;

use super::{Float, Range, def_with, handle_negative_axis};

const RANGES: &[Range] = &[(1, Some(21)), (22, None)];
const TYPES: &[DataType] = &[DataType::F32, DataType::F64];

/// The kernel of LpNormalization.
struct LpNorm {
    axis: i64,
    p: i64,
}

impl LpNorm {
    fn run<T: Float>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let shape = *input.shape();
        let axis = handle_negative_axis(self.axis, shape.rank())?;
        let x = input.as_slice::<T>()?;
        let y = ctx.required_output(0, shape)?.as_mut_slice::<T>()?;
        let m = shape.dims()[axis];
        if m == 0 {
            return Ok(());
        }
        let n = x.len() / m;
        let sf: usize = shape.dims()[axis + 1..].iter().product();
        for i in 0..n {
            let base = (i / sf) * sf * m + (i % sf);
            let at = |k: usize| base + k * sf;
            let mut sum = T::from_f64(0.0);
            for k in 0..m {
                let v = x[at(k)];
                sum = sum + if self.p == 1 { v.abs() } else { v * v };
            }
            let norm = if self.p == 1 { sum } else { sum.sqrt() };
            for k in 0..m {
                y[at(k)] =
                    if norm != T::from_f64(0.0) { x[at(k)] / norm } else { T::from_f64(0.0) };
            }
        }
        Ok(())
    }
}

impl OpKernel for LpNorm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => self.run::<f32>(ctx),
            DataType::F64 => self.run::<f64>(ctx),
            other => {
                Err(KernelError::Invalid(format!("LpNormalization: type {other} is not supported")))
            }
        }
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let p = info.attr_int_or("p", 2)?;
    if p != 1 && p != 2 {
        return Err(KernelError::Invalid(format!("LpNormalization: p must be 1 or 2, got {p}")));
    }
    Ok(Box::new(LpNorm { axis: info.attr_int_or("axis", -1)?, p }))
}

/// Registers the kernels of LpNormalization.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def_with("LpNormalization", range, &[("T", TYPES)]), create)?;
    }
    Ok(())
}
