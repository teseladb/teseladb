// Origin: 81afc385c58947f555c1716266edec2e45e81898ae3c354a3be57d903329109c
//! The shapes of a batched matrix product (026 T250, FR-117), from the original's `MatMulComputeHelper`
//! (`core/providers/cpu/math/matmul_helper.h`): the output's shape, `M`, `N` and `K`, the leading dimensions, and for
//! each matrix of the output the offsets of its operands, the batch dimensions broadcast as numpy does. A 1-D operand
//! is a vector: a row on the left, a column on the right, and its dimension leaves the output.

use teseladb_infer::exec::KernelError;
use teseladb_infer::tensor::{TensorError, TensorShape};

/// The shapes and offsets of one product.
#[derive(Clone, Debug, Default)]
pub(crate) struct MatMulComputeHelper {
    output_dims: Vec<usize>,
    m: usize,
    n: usize,
    k: usize,
    left_offsets: Vec<usize>,
    right_offsets: Vec<usize>,
    output_offsets: Vec<usize>,
    left_ld_factor: usize,
    right_ld_factor: usize,
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The offsets of the matrices of a broadcast product, as the original's `FillOffsets` and `RecursiveFill`.
struct Broadcast<'a> {
    left_dims: &'a [usize],
    right_dims: &'a [usize],
    output_dims: Vec<usize>,
    left_strides: Vec<usize>,
    right_strides: Vec<usize>,
    output_strides: Vec<usize>,
    mat_sizes: (usize, usize, usize),
}

impl Broadcast<'_> {
    fn fill(&self, helper: &mut MatMulComputeHelper, dim: usize, at: (usize, usize, usize)) {
        let (left, right, out) = at;
        if dim == self.output_dims.len() {
            helper.left_offsets[out] = left * self.mat_sizes.0;
            helper.right_offsets[out] = right * self.mat_sizes.1;
            helper.output_offsets[out] = out * self.mat_sizes.2;
            return;
        }
        let left_step = if self.left_dims[dim] == 1 { 0 } else { self.left_strides[dim] };
        let right_step = if self.right_dims[dim] == 1 { 0 } else { self.right_strides[dim] };
        for i in 0..self.output_dims[dim] {
            let next =
                (left + i * left_step, right + i * right_step, out + i * self.output_strides[dim]);
            self.fill(helper, dim + 1, next);
        }
    }
}

/// Strides of `dims` in row-major order.
fn strides(dims: &[usize]) -> Vec<usize> {
    let mut strides = vec![1; dims.len()];
    for i in (0..dims.len().saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * dims[i + 1];
    }
    strides
}

impl MatMulComputeHelper {
    /// The original's `Compute(left_shape, right_shape, transa, transb, trans_batch_a, trans_batch_b)`.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] with the original's reason for shapes that do not multiply.
    pub(crate) fn compute(
        left: &TensorShape,
        right: &TensorShape,
        trans: (bool, bool),
        trans_batch: (bool, bool),
    ) -> Result<MatMulComputeHelper, KernelError> {
        let (transa, transb) = trans;
        let (trans_batch_a, trans_batch_b) = trans_batch;
        let (left_rank, right_rank) = (left.rank(), right.rank());
        if left_rank < 1 || right_rank < 1 {
            return Err(invalid("left_num_dims and right_num_dims must be >= 1"));
        }
        let (l, r) = (left.dims(), right.dims());
        let mut helper =
            MatMulComputeHelper { left_ld_factor: 1, right_ld_factor: 1, ..Default::default() };
        // The left operand folds into one matrix when the right one has no batch to broadcast.
        if !transa
            && !trans_batch_a
            && !trans_batch_b
            && left_rank >= 2
            && right_rank >= 2
            && left_rank >= right_rank
            && r[..right_rank - 1].iter().product::<usize>() == r[right_rank - 2]
        {
            helper.m = l[..left_rank - 1].iter().product();
            helper.k = l[left_rank - 1];
            helper.n = if transb { r[right_rank - 2] } else { r[right_rank - 1] };
            helper.output_dims = l.to_vec();
            helper.output_dims[left_rank - 1] = helper.n;
            helper.output_offsets = vec![0];
            helper.left_offsets = vec![0];
            helper.right_offsets = vec![0];
            let k_right = if transb { r[right_rank - 1] } else { r[right_rank - 2] };
            if helper.k != k_right {
                return Err(invalid("MatMul dimension mismatch"));
            }
            return Ok(helper);
        }
        let mut dims_left = l.to_vec();
        let mut dims_right = r.to_vec();
        let (mut left_stride_factor, mut right_stride_factor) = (1, 1);
        if trans_batch_a || trans_batch_b {
            if !(left_rank > 2 && left_rank == right_rank) {
                return Err(invalid(
                    "Two inputs should have same rank and rank >= 3 if transBatchA or transBatchB is true",
                ));
            }
            if trans_batch_a {
                left_stride_factor = dims_left[0];
                helper.left_ld_factor = move_leading(&mut dims_left);
            }
            if trans_batch_b {
                right_stride_factor = dims_right[0];
                helper.right_ld_factor = move_leading(&mut dims_right);
            }
        }
        let has_1d_input = left_rank == 1 || right_rank == 1;
        let num_input_dims = left_rank.max(right_rank);
        let num_dims_with_pad = num_input_dims + usize::from(right_rank == 1);
        let num_output_dims = num_input_dims - usize::from(has_1d_input);
        let mut left_padded = vec![1usize; num_dims_with_pad];
        let mut right_padded = vec![1usize; num_dims_with_pad];
        if right_rank == 1 {
            right_padded[num_dims_with_pad - 2] = dims_right[0];
            if num_input_dims >= 2 {
                left_padded[..left_rank - 2].copy_from_slice(&dims_left[..left_rank - 2]);
                let (rows, cols) = if transa {
                    (dims_left[left_rank - 1], dims_left[left_rank - 2])
                } else {
                    (dims_left[left_rank - 2], dims_left[left_rank - 1])
                };
                left_padded[num_dims_with_pad - 3] = rows;
                left_padded[num_dims_with_pad - 1] = cols;
            } else {
                left_padded[num_dims_with_pad - left_rank..].copy_from_slice(&dims_left);
            }
        } else {
            left_padded[num_dims_with_pad - left_rank..].copy_from_slice(&dims_left);
            right_padded[num_dims_with_pad - right_rank..].copy_from_slice(&dims_right);
        }
        let mut output_dims = vec![0usize; num_output_dims];
        for idx in 0..num_dims_with_pad - 2 {
            output_dims[idx] = left_padded[idx].max(right_padded[idx]);
            if left_padded[idx] != output_dims[idx] && left_padded[idx] != 1 {
                return Err(invalid(format!("left operand cannot broadcast on dim {idx}")));
            }
            if right_padded[idx] != output_dims[idx] && right_padded[idx] != 1 {
                return Err(invalid(format!("right operand cannot broadcast on dim {idx}")));
            }
        }
        // A 1-D left operand has no dimension `left_rank - 2` (its kernels never transpose it): its M is 1 and its K
        // is its length.
        if left_rank == 1 {
            helper.m = 1;
            helper.k = dims_left[0];
        } else {
            let (m_dim, k_dim) = if transa {
                (left_rank - 1, left_rank - 2)
            } else {
                (left_rank - 2, left_rank - 1)
            };
            helper.m = if has_1d_input { 1 } else { dims_left[m_dim] };
            helper.k = dims_left[k_dim];
        }
        helper.n = if right_rank == 1 {
            1
        } else if transb {
            dims_right[right_rank - 2]
        } else {
            dims_right[right_rank - 1]
        };
        let k_right =
            |t: bool| if t { dims_right[right_rank - 1] } else { dims_right[right_rank - 2] };
        if !has_1d_input {
            if helper.k != k_right(transb) {
                return Err(invalid("MatMul dimension mismatch"));
            }
            output_dims[num_output_dims - 2] = helper.m;
            output_dims[num_output_dims - 1] = helper.n;
        } else if num_output_dims == 0 {
            if helper.k != dims_right[0] {
                return Err(invalid(format!(
                    "MatMul dimension mismatch. Left vector K ({}) != right vector K ({})",
                    helper.k, dims_right[0]
                )));
            }
        } else if left_rank == 1 {
            if helper.k != k_right(transb) {
                return Err(invalid("MatMul dimension mismatch"));
            }
            output_dims[num_output_dims - 1] = helper.n;
        } else if helper.k != dims_right[0] {
            return Err(invalid("MatMul dimension mismatch"));
        }
        helper.output_dims = output_dims;
        let batch = num_dims_with_pad - 2;
        if batch == 0 {
            helper.left_offsets = vec![0];
            helper.right_offsets = vec![0];
            helper.output_offsets = vec![0];
            return Ok(helper);
        }
        let output_batch: Vec<usize> =
            (0..batch).map(|i| left_padded[i].max(right_padded[i])).collect();
        let count = output_batch.iter().product::<usize>();
        helper.left_offsets = vec![0; count];
        helper.right_offsets = vec![0; count];
        helper.output_offsets = vec![0; count];
        let fill = Broadcast {
            left_dims: &left_padded[..batch],
            right_dims: &right_padded[..batch],
            left_strides: strides(&left_padded[..batch]),
            right_strides: strides(&right_padded[..batch]),
            output_strides: strides(&output_batch),
            output_dims: output_batch,
            mat_sizes: (
                helper.m * helper.k / left_stride_factor,
                helper.k * helper.n / right_stride_factor,
                helper.m * helper.n,
            ),
        };
        fill.fill(&mut helper, 0, (0, 0, 0));
        Ok(helper)
    }

    /// The output's shape.
    ///
    /// # Errors
    ///
    /// [`KernelError::Tensor`] for a rank over the executor's limit.
    pub(crate) fn output_shape(&self) -> Result<TensorShape, KernelError> {
        TensorShape::new(&self.output_dims).map_err(TensorError::from).map_err(KernelError::Tensor)
    }

    pub(crate) fn m(&self) -> usize {
        self.m
    }

    pub(crate) fn n(&self) -> usize {
        self.n
    }

    pub(crate) fn k(&self) -> usize {
        self.k
    }

    /// The leading dimension of the left operand.
    pub(crate) fn lda(&self, trans: bool) -> usize {
        (if trans { self.m } else { self.k }) * self.left_ld_factor
    }

    /// The leading dimension of the right operand.
    pub(crate) fn ldb(&self, trans: bool) -> usize {
        (if trans { self.k } else { self.n }) * self.right_ld_factor
    }

    pub(crate) fn left_offsets(&self) -> &[usize] {
        &self.left_offsets
    }

    pub(crate) fn right_offsets(&self) -> &[usize] {
        &self.right_offsets
    }

    pub(crate) fn output_offsets(&self) -> &[usize] {
        &self.output_offsets
    }
}

/// Moves the leading dimension of `dims` behind the batch dimensions (`transBatchA`, `transBatchB`) and returns the
/// product of the batch dimensions, the factor of the leading dimension.
fn move_leading(dims: &mut [usize]) -> usize {
    let rank = dims.len();
    let leading = dims[0];
    let mut factor = 1;
    for i in 0..rank - 2 {
        dims[i] = dims[i + 1];
        factor *= dims[i];
    }
    dims[rank - 2] = leading;
    factor
}
