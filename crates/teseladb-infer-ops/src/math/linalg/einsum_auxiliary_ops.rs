// Origin: 0142399c83e602d78eceb3c13d6e2a95b05acc95a04e8833913ac9eab11c5dcf
// Origin: 959b48187ce0d202e8b3ad02a6e451d27b8995238ba32aa03ad6e120e407f71f
//! The auxiliary operations of Einsum (026 T250, FR-117), from the original's `einsum_utils/einsum_auxiliary_ops` of
//! `core/providers/cpu/math`: the transpose, the matrix product, the sum along axes and the diagonal that its
//! preprocessor and its typed processor chain together, on the CPU.
//!
//! An intermediate tensor is an [`Operand`]: its elements, borrowed from an input of the node or its own, and the
//! dimensions they are read with, so that a reshape only changes the dimensions as the original's `Reshape` does. The
//! matrix product of floats goes to `teseladb-infer-math` (the original's `math::MatMul` over MLAS) and that of the
//! integers multiplies as Eigen does, wrapping, on the calling thread; each matrix of floats is one call of the math
//! library, which splits it over the job's threads as the original's `MlasGemm` (T280). The sum along axes keeps them as 1 and adds the elements of each group in their order, starting from
//! 0, as the reductions of T248 do.

use std::borrow::Cow;

use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer::tensor::Element;
use teseladb_infer_math::gemm::{Gemm, Transpose};
use teseladb_infer_math::platform::FloatKernel;

use super::gemm_each;
use super::matmul::integer_mat_mul;

/// An intermediate tensor: its elements in row-major order and the dimensions they are read with.
#[derive(Clone, Debug)]
pub(super) struct Operand<'a, V: Clone> {
    pub(super) data: Cow<'a, [V]>,
    pub(super) dims: Vec<usize>,
}

impl<V: Clone> Operand<'_, V> {
    /// An operand of its own elements.
    pub(super) fn owned(data: Vec<V>, dims: Vec<usize>) -> Operand<'static, V> {
        Operand { data: Cow::Owned(data), dims }
    }
}

/// An element of Einsum: added in its type (integers wrapping), and multiplied as a batch of matrices.
pub(crate) trait Value: Element + Copy + Default + Send + Sync {
    /// `self + other`.
    fn add(self, other: Self) -> Self;

    /// The original's CPU `MatMul` helper: `num_batches` products of `M × K` by `K × N`, each matrix contiguous.
    ///
    /// # Errors
    ///
    /// [`KernelError`] when the matrix product refuses its operands.
    fn device_mat_mul(
        parallel: &dyn Parallel,
        kernel: FloatKernel,
        operands: (&[Self], &[Self]),
        output: &mut [Self],
        sizes: MatMulSizes,
    ) -> Result<(), KernelError>;
}

/// The sizes of a batch of products: `num_batches`, `M`, `K` and `N`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MatMulSizes {
    pub(crate) batches: usize,
    pub(crate) m: usize,
    pub(crate) k: usize,
    pub(crate) n: usize,
}

macro_rules! float {
    ($($t:ty),*) => {$(
        impl Value for $t {
            fn add(self, other: $t) -> $t {
                self + other
            }

            fn device_mat_mul(
                parallel: &dyn Parallel,
                kernel: FloatKernel,
                (a, b): (&[$t], &[$t]),
                output: &mut [$t],
                MatMulSizes { batches, m, k, n }: MatMulSizes,
            ) -> Result<(), KernelError> {
                let products: Vec<Gemm<'_, $t>> = (0..batches)
                    .map(|batch| Gemm {
                        trans_a: Transpose::No,
                        trans_b: Transpose::No,
                        m,
                        n,
                        k,
                        alpha: 1.0,
                        a: &a[batch * m * k..],
                        lda: k,
                        b: &b[batch * k * n..],
                        ldb: n,
                        beta: 0.0,
                    })
                    .collect();
                gemm_each(parallel, kernel, &products, output, (m, n))
            }
        }
    )*};
}

macro_rules! integer {
    ($($t:ty),*) => {$(
        impl Value for $t {
            fn add(self, other: $t) -> $t {
                self.wrapping_add(other)
            }

            /// The original's Eigen product, on the calling thread.
            fn device_mat_mul(
                _parallel: &dyn Parallel,
                _kernel: FloatKernel,
                (a, b): (&[$t], &[$t]),
                output: &mut [$t],
                MatMulSizes { batches, m, k, n }: MatMulSizes,
            ) -> Result<(), KernelError> {
                for (batch, c) in output.chunks_mut(m * n).take(batches).enumerate() {
                    integer_mat_mul(&a[batch * m * k..], &b[batch * k * n..], c, (m, n, k));
                }
                Ok(())
            }
        }
    )*};
}

float!(f32, f64);
integer!(i32, i64);

fn internal(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The strides of row-major `dims`.
fn strides(dims: &[usize]) -> Vec<usize> {
    let mut strides = vec![1usize; dims.len()];
    for d in (1..dims.len()).rev() {
        strides[d - 1] = strides[d] * dims[d];
    }
    strides
}

/// The original's `IsTransposeRequired`: whether `permutation` moves any axis of a tensor of `input_rank`.
///
/// # Errors
///
/// [`KernelError`] when the permutation is not of that rank.
pub(super) fn is_transpose_required(
    input_rank: usize,
    permutation: &[usize],
) -> Result<bool, KernelError> {
    if input_rank != permutation.len() {
        return Err(internal("The rank of the input must match permutation size for Transpose"));
    }
    Ok(permutation.iter().enumerate().any(|(i, &p)| p != i))
}

/// The original's `Transpose` with its CPU helper: `input` read with `dims`, its axes in the order of `permutation`.
///
/// # Errors
///
/// [`KernelError`] when the permutation is not of the rank of `dims`.
pub(super) fn transpose<V: Copy>(
    input: &[V],
    dims: &[usize],
    permutation: &[usize],
) -> Result<Operand<'static, V>, KernelError> {
    if dims.len() != permutation.len() {
        return Err(internal(
            "Length of permutation must match the rank of the input to be permutated",
        ));
    }
    let output_dims: Vec<usize> = permutation.iter().map(|&p| dims[p]).collect();
    let input_strides = strides(dims);
    let steps: Vec<usize> = permutation.iter().map(|&p| input_strides[p]).collect();
    let total: usize = output_dims.iter().product();
    let mut output = Vec::with_capacity(total);
    let mut index = vec![0usize; dims.len()];
    let mut at = 0usize;
    for _ in 0..total {
        output.push(input[at]);
        for d in (0..index.len()).rev() {
            index[d] += 1;
            at += steps[d];
            if index[d] < output_dims[d] {
                break;
            }
            at -= steps[d] * output_dims[d];
            index[d] = 0;
        }
    }
    Ok(Operand::owned(output, output_dims))
}

/// The original's `MatMul` wrapper: `left` as `[batches, M, K]` by `right` as `[batches, K, N]`, an output of
/// `[batches, M, N]`.
///
/// # Errors
///
/// [`KernelError`] when the shapes do not hold a batch of products or the product refuses its operands.
pub(super) fn mat_mul<V: Value>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    (left, left_shape): (&[V], [usize; 3]),
    (right, right_shape): (&[V], [usize; 3]),
) -> Result<Operand<'static, V>, KernelError> {
    if left_shape[0] != right_shape[0] {
        return Err(internal("Batch dimension should match for MatMul;"));
    }
    if left_shape[2] != right_shape[1] {
        return Err(internal("Incompatible matrix dimensions for matMul"));
    }
    let sizes = MatMulSizes {
        batches: left_shape[0],
        m: left_shape[1],
        k: left_shape[2],
        n: right_shape[2],
    };
    if left.len() != sizes.batches * sizes.m * sizes.k
        || right.len() != sizes.batches * sizes.k * sizes.n
    {
        return Err(internal("Einsum op: Exception during MatMul operation"));
    }
    #[cfg(test)]
    MAT_MUL_CALLS.with(|calls| calls.set(calls.get() + 1));
    let mut output = vec![V::default(); sizes.batches * sizes.m * sizes.n];
    V::device_mat_mul(parallel, kernel, (left, right), &mut output, sizes)?;
    Ok(Operand::owned(output, vec![sizes.batches, sizes.m, sizes.n]))
}

#[cfg(test)]
thread_local! {
    /// The calls of [`mat_mul`] on this thread.
    pub(super) static MAT_MUL_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The original's `ReduceSum` with `keep_dims`: `input` read with `dims`, summed along `axes`, each kept as 1.
pub(super) fn reduce_sum<V: Value>(
    input: &[V],
    dims: &[usize],
    axes: &[usize],
) -> Operand<'static, V> {
    let output_dims: Vec<usize> =
        dims.iter().enumerate().map(|(d, &v)| if axes.contains(&d) { 1 } else { v }).collect();
    let output_strides = strides(&output_dims);
    let steps: Vec<usize> =
        (0..dims.len()).map(|d| if axes.contains(&d) { 0 } else { output_strides[d] }).collect();
    let mut output = vec![V::default(); output_dims.iter().product()];
    let mut index = vec![0usize; dims.len()];
    let mut at = 0usize;
    for &x in input {
        output[at] = output[at].add(x);
        for d in (0..index.len()).rev() {
            index[d] += 1;
            at += steps[d];
            if index[d] < dims[d] {
                break;
            }
            at -= steps[d] * dims[d];
            index[d] = 0;
        }
    }
    Operand::owned(output, output_dims)
}

/// The original's `IsTransposeRequiredForDiagonal`.
fn is_transpose_required_for_diagonal(dim_1: usize, dim_2: usize, rank: usize) -> bool {
    if rank == 2 {
        return false;
    }
    !((dim_1 == rank - 1 && dim_2 == rank - 2) || (dim_1 == rank - 2 && dim_2 == rank - 1))
}

/// The original's `DiagonalInnermostDims`: the diagonal of the two innermost dimensions, the value of the innermost
/// kept in its place when `preserve_innermost_dim_val`, else in the one before it.
fn diagonal_innermost_dims<V: Copy>(
    input: &[V],
    dims: &[usize],
    preserve_innermost_dim_val: bool,
) -> Result<Operand<'static, V>, KernelError> {
    let rank = dims.len();
    if dims[rank - 2] != dims[rank - 1] {
        return Err(internal(
            "The innermost dims should have the same dim value to parse the diagonal elements",
        ));
    }
    let batch_size: usize = dims[..rank - 2].iter().product();
    let mut output_dims = dims[..rank - 2].to_vec();
    if preserve_innermost_dim_val {
        output_dims.extend([1, dims[rank - 1]]);
    } else {
        output_dims.extend([dims[rank - 1], 1]);
    }
    let inner_stride = dims[rank - 1];
    let base_stride = inner_stride * inner_stride;
    let mut output = Vec::with_capacity(batch_size * inner_stride);
    for i in 0..batch_size {
        let base_offset = i * base_stride;
        for j in 0..inner_stride {
            output.push(input[base_offset + j * inner_stride + j]);
        }
    }
    Ok(Operand::owned(output, output_dims))
}

/// The original's CPU `Diagonal`: the diagonal of `input` along `dim_1` and `dim_2` of equal value, in the lesser of
/// the two, the greater squeezed out.
///
/// # Errors
///
/// [`KernelError`] when the two dimensions cannot hold a diagonal.
pub(super) fn diagonal<V: Copy>(
    input: &[V],
    dims: &[usize],
    dim_1: usize,
    dim_2: usize,
) -> Result<Operand<'static, V>, KernelError> {
    let rank = dims.len();
    if rank < 2 || dim_1 == dim_2 || dims[dim_1] != dims[dim_2] {
        return Err(internal(format!(
            "Cannot parse the diagonal elements along dims {dim_1} and {dim_2} for input shape {dims:?}"
        )));
    }
    let (first_dim, second_dim) = if dim_1 < dim_2 { (dim_1, dim_2) } else { (dim_2, dim_1) };
    let mut output = if is_transpose_required_for_diagonal(dim_1, dim_2, rank) {
        let mut preserve_innermost_dim_val = false;
        let mut permutation = vec![0usize; rank];
        let first_dim_axis;
        if first_dim == rank - 2 || second_dim != rank - 2 {
            permutation[rank - 2] = first_dim;
            first_dim_axis = rank - 2;
        } else {
            permutation[rank - 1] = first_dim;
            first_dim_axis = rank - 1;
            preserve_innermost_dim_val = true;
        }
        if first_dim_axis == rank - 1 {
            permutation[rank - 2] = second_dim;
        } else {
            permutation[rank - 1] = second_dim;
        }
        let mut iter = 0;
        for i in 0..rank {
            if i != first_dim && i != second_dim {
                permutation[iter] = i;
                iter += 1;
            }
        }
        let transposed = transpose(input, dims, &permutation)?;
        let output = diagonal_innermost_dims(
            &transposed.data,
            &transposed.dims,
            preserve_innermost_dim_val,
        )?;
        let mut reverse_permutation = vec![0usize; rank];
        for (iter, &perm) in permutation.iter().enumerate() {
            reverse_permutation[perm] = iter;
        }
        transpose(&output.data, &output.dims, &reverse_permutation)?
    } else {
        diagonal_innermost_dims(input, dims, false)?
    };
    output.dims.remove(second_dim);
    Ok(output)
}
