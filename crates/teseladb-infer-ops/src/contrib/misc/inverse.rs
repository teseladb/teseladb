// Origin: 28878dfbdb45c9be717ed8340115909466c66247954d7e0041e63ce9cd4cf224
//! Inverse (026 T268, FR-117), from the original's kernel on the CPU (`inverse.cc` of `contrib_ops/cpu`): the inverse
//! of each matrix of the last two dimensions of its input, of rank 2 or more. The original takes Eigen's `inverse()`
//! of a matrix of dynamic size, an LU decomposition with partial pivoting followed by the solution of `LU · X = P`;
//! here the same decomposition, by rows, in the element type. The 16-bit float kernel stays out with its type.

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use crate::nn::conv::conv_attributes::invalid;

/// The kernel of Inverse.
struct Inverse;

pub(super) fn create(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Inverse))
}

/// The floats of the kernel.
trait Float:
    Element
    + PartialOrd
    + std::ops::Sub<Output = Self>
    + std::ops::Mul<Output = Self>
    + std::ops::Div<Output = Self>
{
    const ZERO: Self;
    const ONE: Self;
    fn abs(self) -> Self;
}

impl Float for f32 {
    const ZERO: f32 = 0.0;
    const ONE: f32 = 1.0;
    fn abs(self) -> f32 {
        f32::abs(self)
    }
}

impl Float for f64 {
    const ZERO: f64 = 0.0;
    const ONE: f64 = 1.0;
    fn abs(self) -> f64 {
        f64::abs(self)
    }
}

/// The inverse of the `n × n` row-major matrix `a` into `out`, by an LU decomposition with partial pivoting (the
/// pivot of each column the element of largest magnitude at or below the diagonal) and the solution of
/// `L · U · X = P · I` column by column.
fn invert<E: Float>(a: &[E], out: &mut [E], n: usize) {
    let mut lu = a.to_vec();
    let mut perm: Vec<usize> = (0..n).collect();
    for k in 0..n {
        let pivot = (k..n)
            .fold(k, |best, i| if lu[i * n + k].abs() > lu[best * n + k].abs() { i } else { best });
        if pivot != k {
            for j in 0..n {
                lu.swap(k * n + j, pivot * n + j);
            }
            perm.swap(k, pivot);
        }
        let diagonal = lu[k * n + k];
        if diagonal == E::ZERO {
            continue;
        }
        for i in k + 1..n {
            let factor = lu[i * n + k] / diagonal;
            lu[i * n + k] = factor;
            for j in k + 1..n {
                lu[i * n + j] = lu[i * n + j] - factor * lu[k * n + j];
            }
        }
    }
    let mut column = vec![E::ZERO; n];
    for c in 0..n {
        // P · e_c: row i of the permuted identity is 1 where the row came from column c.
        for (i, x) in column.iter_mut().enumerate() {
            *x = if perm[i] == c { E::ONE } else { E::ZERO };
        }
        // L · y = P · e_c, L of unit diagonal.
        for i in 0..n {
            for j in 0..i {
                column[i] = column[i] - lu[i * n + j] * column[j];
            }
        }
        // U · x = y.
        for i in (0..n).rev() {
            for j in i + 1..n {
                column[i] = column[i] - lu[i * n + j] * column[j];
            }
            column[i] = column[i] / lu[i * n + i];
        }
        for (i, &x) in column.iter().enumerate() {
            out[i * n + c] = x;
        }
    }
}

fn compute<E: Float>(
    input: &Tensor<'_>,
    output: &mut Tensor<'static>,
    rows: usize,
) -> Result<(), KernelError> {
    let matrix = rows * rows;
    if matrix == 0 {
        return Ok(());
    }
    let src = input.as_slice::<E>()?;
    for (a, out) in
        src.chunks_exact(matrix).zip(output.as_mut_slice::<E>()?.chunks_exact_mut(matrix))
    {
        invert(a, out, rows);
    }
    Ok(())
}

impl OpKernel for Inverse {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let dims = input.shape().dims();
        let num_dim = dims.len();
        let output = ctx.required_output(0, *input.shape())?;
        if num_dim < 2 {
            return Err(invalid(format!("Input tensor rank must be >= 2, got: {num_dim}")));
        }
        let (rows, cols) = (dims[num_dim - 2], dims[num_dim - 1]);
        if rows != cols {
            return Err(invalid(format!("Inverse: the matrices are {rows} by {cols}, not square")));
        }
        match input.dtype() {
            DataType::F32 => compute::<f32>(input, output, rows),
            DataType::F64 => compute::<f64>(input, output, rows),
            other => Err(invalid(format!("Inverse: unsupported type {other}"))),
        }
    }
}
