// Origin: 2589d4a28def17f50029b82d03e49b35163dbb2d061935e4903b7fd815e8956e
// Origin: 3c54593da3f2f5d8c78141c0852ebb61c010000c2d8d85a72959f10057c72c45
//! CDist (026 T268, FR-117), from the original's kernel on the CPU (`cdist.cc`, `cdist.h` of `contrib_ops/cpu`): the
//! distance between each row of `A` (`m × k`) and each row of `B` (`n × k`), squared (`sqeuclidean`) or not
//! (`euclidean`). As the original does, `-2 · A · B^T` comes from a product of matrices, then the squared norm of the
//! row of `A` and that of the row of `B` are added in that order, and the absolute value (and the square root) takes
//! away the small negatives the cancellation can leave. The product runs on the gemm of `teseladb-infer-math`.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, OpKernel, Parallel, Sequential,
};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::gemm::Element as GemmElement;
use teseladb_infer_math::platform::FloatKernel;

use crate::nn::conv::conv_attributes::{dims_string, invalid, signed_dims};
use crate::nn::conv::convolution::shape_of;
use crate::rnn::helpers::compute_gemm;

/// The metric of the original's `Mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Euclidean,
    Sqeuclidean,
}

/// The kernel of CDist.
struct CDist {
    mode: Mode,
    kernel: FloatKernel,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let mode = match info.attr_string("metric")? {
        b"sqeuclidean" => Mode::Sqeuclidean,
        b"euclidean" => Mode::Euclidean,
        _ => return Err(invalid("Not implemented")),
    };
    Ok(Box::new(CDist { mode, kernel: crate::cpu::float_kernel(info) }))
}

/// The floats of the kernel.
trait Float: GemmElement + Copy + std::ops::Add<Output = Self> + std::ops::Mul<Output = Self> {
    const MINUS_TWO: Self;
    const ZERO: Self;
    fn abs(self) -> Self;
    fn sqrt(self) -> Self;
}

impl Float for f32 {
    const MINUS_TWO: f32 = -2.0;
    const ZERO: f32 = 0.0;
    fn abs(self) -> f32 {
        f32::abs(self)
    }
    fn sqrt(self) -> f32 {
        f32::sqrt(self)
    }
}

impl Float for f64 {
    const MINUS_TWO: f64 = -2.0;
    const ZERO: f64 = 0.0;
    fn abs(self) -> f64 {
        f64::abs(self)
    }
    fn sqrt(self) -> f64 {
        f64::sqrt(self)
    }
}

/// The squared norm of each row of `k` elements (Eigen's `squaredNorm`).
fn squared_norms<E: Float>(data: &[E], k: usize) -> Vec<E> {
    data.chunks_exact(k).map(|row| row.iter().fold(E::ZERO, |sum, &v| sum + v * v)).collect()
}

/// The original's `CalculateSqeuclidean` followed by the metric's absolute value and square root. The product takes
/// the operator's threads on x86_64, where the original's `math::Gemm` gets its pool, and one thread elsewhere, where
/// the original multiplies on one thread (`cdist.cc:61-82`).
fn compute<E: Float + teseladb_infer::tensor::Element + Send + Sync>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    mode: Mode,
    (a, b): (&Tensor<'_>, &Tensor<'_>),
    (m, n, k): (usize, usize, usize),
    c: &mut Tensor<'static>,
) -> Result<(), KernelError> {
    let (a, b) = (a.as_slice::<E>()?, b.as_slice::<E>()?);
    let c = c.as_mut_slice::<E>()?;
    let a_ss = squared_norms(a, k);
    let b_ss = squared_norms(b, k);
    let parallel = if cfg!(target_arch = "x86_64") { parallel } else { &Sequential };
    compute_gemm(parallel, kernel, (m, n, k), (E::MINUS_TWO, E::ZERO), a, b, c, n)?;
    for (row, &a_val) in c.chunks_exact_mut(n.max(1)).zip(&a_ss) {
        for (out, &b_val) in row.iter_mut().zip(&b_ss) {
            *out = (*out + a_val) + b_val;
        }
    }
    for out in c.iter_mut() {
        *out = match mode {
            Mode::Euclidean => out.abs().sqrt(),
            Mode::Sqeuclidean => out.abs(),
        };
    }
    Ok(())
}

impl OpKernel for CDist {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let b = ctx.required_input(1)?;
        let (shape_a, shape_b) = (signed_dims(a.shape()), signed_dims(b.shape()));
        if shape_a.len() != 2 || shape_a[1] <= 0 {
            return Err(invalid(format!(
                "The first input of CDist kernel has wrong shape: {}",
                dims_string(&shape_a)
            )));
        }
        if shape_b.len() != 2 {
            return Err(invalid(format!(
                "The second input of CDist kernel has wrong shape: {}",
                dims_string(&shape_b)
            )));
        }
        if shape_a[1] != shape_b[1] {
            return Err(invalid(format!(
                "Input shape dimensions mismatch:{} and {}",
                dims_string(&shape_a),
                dims_string(&shape_b)
            )));
        }
        let (m, n, k) = (shape_a[0] as usize, shape_b[0] as usize, shape_a[1] as usize);
        let parallel = ctx.parallel();
        let c = ctx.required_output(0, shape_of(&[shape_a[0], shape_b[0]])?)?;
        match a.dtype() {
            DataType::F32 => compute::<f32>(parallel, self.kernel, self.mode, (a, b), (m, n, k), c),
            DataType::F64 => compute::<f64>(parallel, self.kernel, self.mode, (a, b), (m, n, k), c),
            other => Err(invalid(format!("CDist: unsupported type {other}"))),
        }
    }
}
