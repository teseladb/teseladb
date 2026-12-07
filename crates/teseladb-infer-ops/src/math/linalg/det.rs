// Origin: 05ba94f7a6c261543df103956808fa691c9ee8e42ab4bbefda28ddc14ec1aac7
// Origin: 1bf3115409f09c33c2accdc154f9fbecd731ea197731b6c36ef9c99359259df9
//! Det (026 T250, FR-117), from the original's kernel on the CPU (`det.cc` and `det.h` of `core/providers/cpu/math`).
//!
//! The determinant of each square matrix of the last two dimensions: a scalar for one matrix, the batch dimensions
//! for several. The original takes it from Eigen's `determinant()` of a matrix of dynamic size, which is the product
//! of the diagonal of its LU factorization with partial pivoting times the sign of the permutation; that factorization
//! is rewritten here as own code (D-237): at each column the row of the largest absolute value goes up, the column
//! below is divided by the pivot (unless it is 0) and the rest of the matrix takes the product away.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, TensorError, TensorShape};

use super::{Range, T, def_with};

const RANGES: &[Range] = &[(11, Some(21)), (22, None)];
const TYPES: &[DataType] = &[DataType::F32];

/// The determinant of the `n × n` row-major matrix `matrix`, as Eigen's `PartialPivLU::determinant`.
fn determinant(matrix: &[f32], n: usize) -> f32 {
    if n == 0 {
        return 1.0;
    }
    let mut lu = matrix[..n * n].to_vec();
    let mut transpositions = 0usize;
    for k in 0..n {
        let mut pivot = k;
        let mut biggest = lu[k * n + k].abs();
        for row in k + 1..n {
            let value = lu[row * n + k].abs();
            if value > biggest {
                biggest = value;
                pivot = row;
            }
        }
        if pivot != k {
            transpositions += 1;
            for col in 0..n {
                lu.swap(k * n + col, pivot * n + col);
            }
        }
        let diagonal = lu[k * n + k];
        if diagonal != 0.0 {
            for row in k + 1..n {
                lu[row * n + k] /= diagonal;
            }
        }
        for row in k + 1..n {
            let factor = lu[row * n + k];
            for col in k + 1..n {
                lu[row * n + col] -= factor * lu[k * n + col];
            }
        }
    }
    let sign = if transpositions.is_multiple_of(2) { 1.0 } else { -1.0 };
    (0..n).map(|i| lu[i * n + i]).product::<f32>() * sign
}

/// The kernel of Det.
struct Det;

impl OpKernel for Det {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let dims = x.shape().dims();
        let rank = dims.len();
        if rank < 2 {
            return Err(KernelError::Invalid(
                "Input tensor should have a rank of at least 2".into(),
            ));
        }
        if dims[rank - 1] != dims[rank - 2] {
            return Err(KernelError::Invalid(
                "Matrix dimensions are not equal. Square matrix is expected".into(),
            ));
        }
        let n = dims[rank - 1];
        let shape = TensorShape::new(&dims[..rank - 2])
            .map_err(TensorError::from)
            .map_err(KernelError::Tensor)?;
        let x = x.as_slice::<f32>()?;
        let y = ctx.required_output(0, shape)?.as_mut_slice::<f32>()?;
        let elements = (n * n).max(1);
        for (b, out) in y.iter_mut().enumerate() {
            *out = determinant(&x[(b * elements).min(x.len())..], n);
        }
        Ok(())
    }
}

fn create(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Det))
}

/// Registers the kernels of Det.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def_with("Det", range, &[(T, TYPES)]), create)?;
    }
    Ok(())
}
