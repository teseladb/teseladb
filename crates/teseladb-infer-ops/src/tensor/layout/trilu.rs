// Origin: 0a3ccb2eac00c2f7bdcabda62c43d8e3ae7adb0888e2cddb10fc35ab087c20b0
// Origin: cca03a3a706dc23e08b36e7fd2f37723641e0237d269c8a1f019a3b2f8732230
//! Trilu (026 T244, FR-117), from the original's kernel on the CPU (`trilu` of `core/providers/cpu/tensor`): each of
//! the matrices of the last two dimensions of its input, copied with the elements below diagonal `k` set to zero when
//! `upper` (1 by default) holds, or those above it otherwise. `k` is the optional second input, a scalar or a vector
//! of one int64, 0 without it. The types are those of the original's registration: float, double, int32, int64 and
//! bool.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{T, as_i64, def};

const TYPES: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I32, DataType::I64, DataType::Bool];

/// The kernel of Trilu: whether it keeps the upper triangle.
struct Trilu {
    upper: bool,
}

/// The kernel of Trilu, of the standard domain and of the original's own (`trilu.cc` registers both).
pub(crate) fn create_trilu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Trilu { upper: info.attr_int_or("upper", 1)? != 0 }))
}

/// `x` copied into `y`, then in each `h` x `w` matrix the elements outside the kept triangle of diagonal `k` zeroed,
/// as the original's `TriluImpl`.
fn trilu<E: Element>(
    x: &Tensor<'_>,
    y: &mut Tensor<'static>,
    h: i64,
    w: i64,
    k: i64,
    upper: bool,
) -> Result<(), KernelError> {
    let y = y.as_mut_slice::<E>()?;
    y.copy_from_slice(x.as_slice::<E>()?);
    // h and w are dimensions, so non-negative and within usize; every index below is in [0, h) x [0, w).
    let matrix = (h * w) as usize;
    if matrix == 0 {
        return Ok(());
    }
    // The original's guards of 1.31.1 against a `k` past either corner: every matrix is kept whole or zeroed, and no
    // arithmetic below sees an extreme `k`.
    let (keep_all, zero_all) = if upper { (k <= 1 - h, k >= w) } else { (k >= w - 1, k <= -h) };
    if keep_all {
        return Ok(());
    }
    if zero_all {
        y.fill(E::default());
        return Ok(());
    }
    for batch in y.chunks_exact_mut(matrix) {
        let mut zero = |i: i64, j: i64| batch[(i * w + j) as usize] = E::default();
        if upper {
            let start = if k > 0 { 0 } else { 1 - k };
            for i in start..h {
                for j in 0..(i.saturating_add(k)).min(w) {
                    zero(i, j);
                }
            }
        } else {
            let end = h.min(w.saturating_sub(k));
            for i in 0..end {
                for j in i.saturating_add(k).saturating_add(1).max(0)..w {
                    zero(i, j);
                }
            }
        }
    }
    Ok(())
}

impl OpKernel for Trilu {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let k = match ctx.input(1) {
            None => 0,
            Some(k) => {
                if k.shape().rank() > 1 || k.len() != 1 {
                    return Err(KernelError::Invalid("k should be a 1-D or 0-D tensor.".into()));
                }
                k.as_slice::<i64>()?[0]
            }
        };
        let dims = x.shape().dims().to_vec();
        if dims.len() < 2 {
            return Err(KernelError::Invalid(
                "Input tensor should have a rank of at least 2".into(),
            ));
        }
        let (h, w) = (as_i64(dims[dims.len() - 2])?, as_i64(dims[dims.len() - 1])?);
        let y = ctx.required_output(0, *x.shape())?;
        let upper = self.upper;
        match x.dtype() {
            DataType::F32 => trilu::<f32>(x, y, h, w, k, upper),
            DataType::F64 => trilu::<f64>(x, y, h, w, k, upper),
            DataType::I32 => trilu::<i32>(x, y, h, w, k, upper),
            DataType::I64 => trilu::<i64>(x, y, h, w, k, upper),
            DataType::Bool => trilu::<bool>(x, y, h, w, k, upper),
            other => Err(KernelError::Invalid(format!("Unsupported input data type of {other}"))),
        }
    }
}

/// Registers the kernel of Trilu.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(def("Trilu", (14, None), &[(T, TYPES)]), create_trilu)
}
