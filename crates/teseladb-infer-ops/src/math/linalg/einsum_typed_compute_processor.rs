// Origin: d5008b504ac26e36e001e34a8db132fbbe839eb433f8fac65de48966d1c1e11d
// Origin: 951ce33f037d4a9ec68a2d67a01999411f665c760fd824be5e24452962ea3ffe
//! The computation of Einsum (026 T250, FR-117), from the original's `EinsumTypedComputeProcessor`
//! (`einsum_utils/einsum_typed_compute_processor` of `core/providers/cpu/math`).
//!
//! An empty input gives an output of zeros. Otherwise the first input, homogenized by the preprocessor, is summed along
//! the labels last seen in it; then each further input is taken with the result so far as a pair: each label to be
//! reduced that only one of the two has is summed away in that one, both are transposed to `[lro, lo, reduced, ro]`
//! and `[lro, reduced, ro, lo]` (a transpose that keeps the dimensions above 1 in their order is a reshape), and a
//! batch of matrix products of `[lro, lo, reduced]` by `[lro, reduced, ro]` gives the next result. The last pair, or
//! the first input alone, is transposed to the order of the output's labels.

use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer_math::platform::FloatKernel;

use super::einsum::EinsumComputePreprocessor;
use super::einsum_auxiliary_ops::{
    Operand, Value, is_transpose_required, mat_mul, reduce_sum, transpose,
};

fn internal(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `IsTransposeReshapeForEinsum`: when the dimensions above 1 keep their relative order under
/// `perm`, the transpose is a reshape and these are its dimensions.
fn is_transpose_reshape_for_einsum(perm: &[usize], input_dims: &[usize]) -> Option<Vec<usize>> {
    let mut last_permuted_axis = 0;
    for &p in perm {
        if input_dims[p] == 1 {
            continue;
        }
        if p < last_permuted_axis {
            return None;
        }
        last_permuted_axis = p;
    }
    Some(perm.iter().map(|&p| input_dims[p]).collect())
}

/// The original's `EinsumTypedComputeProcessor` on the CPU.
pub(super) struct EinsumTypedComputeProcessor<'p, 'a, V: Value> {
    pub(super) parallel: &'p dyn Parallel,
    pub(super) kernel: FloatKernel,
    pub(super) preprocessor: &'p EinsumComputePreprocessor<'a, V>,
}

/// `operand` with the axes of `permutation`: a reshape when it is one and the operand is an intermediate one, else a
/// transpose; `None` when the permutation moves nothing.
fn permute<V: Value>(
    current: Option<Operand<'static, V>>,
    original: &Operand<'_, V>,
    permutation: &[usize],
) -> Result<Option<Operand<'static, V>>, KernelError> {
    let rank = current.as_ref().map_or(original.dims.len(), |c| c.dims.len());
    if !is_transpose_required(rank, permutation)? {
        return Ok(current);
    }
    if let Some(mut current) = current {
        if let Some(reshaped) = is_transpose_reshape_for_einsum(permutation, &current.dims) {
            current.dims = reshaped;
            return Ok(Some(current));
        }
        return transpose(&current.data, &current.dims, permutation).map(Some);
    }
    transpose(&original.data, &original.dims, permutation).map(Some)
}

impl<V: Value> EinsumTypedComputeProcessor<'_, '_, V> {
    /// The original's `FinalizeOutput`: `candidate`, whose axes hold the labels `ordered_subscript_indices`, as the
    /// elements of the output.
    fn finalize_output(
        &self,
        candidate: &Operand<'_, V>,
        ordered_subscript_indices: &[usize],
    ) -> Result<Vec<V>, KernelError> {
        if candidate.dims.len() != ordered_subscript_indices.len() {
            return Err(internal(
                "Einsum op: The candidate output's rank has to be the same number of elements as the ordered \
                 subscript indices in the candidate output",
            ));
        }
        let to_output = &self.preprocessor.subscript_indices_to_output_indices;
        let output_dims = &self.preprocessor.output_dims;
        if candidate.dims.iter().product::<usize>() != output_dims.iter().product::<usize>() {
            return Err(internal(
                "Einsum op: The candidate output cannot be reshaped into the op's output",
            ));
        }
        let mut output_permutation = vec![0usize; output_dims.len()];
        let mut without_reduced = Vec::with_capacity(candidate.dims.len());
        let mut output_iter = 0;
        for (iter, &index) in ordered_subscript_indices.iter().enumerate() {
            match to_output[index] {
                Some(output_index) => {
                    output_permutation[output_index] = output_iter;
                    output_iter += 1;
                    without_reduced.push(candidate.dims[iter]);
                }
                None if candidate.dims[iter] != 1 => {
                    return Err(internal(format!(
                        "Not all dimensions to be reduced have been reduced in the candidate output. Candidate \
                         output dims: {:?}",
                        candidate.dims
                    )));
                }
                None => {}
            }
        }
        if is_transpose_required(without_reduced.len(), &output_permutation)? {
            let transposed = transpose(&candidate.data, &without_reduced, &output_permutation)?;
            return Ok(transposed.data.into_owned());
        }
        Ok(candidate.data.to_vec())
    }

    /// The original's `PairwiseOperandProcess`: the product of `left` and `right`, summed along `reduce_dims`; for the
    /// final pair, the elements of the output.
    fn pairwise_operand_process(
        &self,
        left: &Operand<'_, V>,
        right: &Operand<'_, V>,
        reduce_dims: &[usize],
        is_final_pair: bool,
    ) -> Result<Operand<'static, V>, KernelError> {
        let (left_dims, right_dims) = (&left.dims, &right.dims);
        if left_dims.len() != right_dims.len() {
            return Err(internal(format!(
                "Ranks of pair-wise operands must be equal. Left shape: {left_dims:?} Right shape: {right_dims:?}"
            )));
        }
        let mut current_left: Option<Operand<'static, V>> = None;
        let mut current_right: Option<Operand<'static, V>> = None;
        let (mut lro, mut lo, mut ro) = (Vec::new(), Vec::new(), Vec::new());
        let (mut lro_size, mut lo_size, mut ro_size, mut reduced_size) = (1, 1, 1, 1);
        let mut reduce_dims_iter = 0;
        for i in 0..left_dims.len() {
            let (left_dim, right_dim) = (left_dims[i], right_dims[i]);
            let (has_left_dim, has_right_dim) = (left_dim > 1, right_dim > 1);
            if reduce_dims_iter < reduce_dims.len() && reduce_dims[reduce_dims_iter] == i {
                reduce_dims_iter += 1;
                if has_left_dim && has_right_dim {
                    if left_dim != right_dim {
                        return Err(internal(
                            "Einsum op: Input dimensions must be equal along an axis to be reduced across all \
                             inputs",
                        ));
                    }
                    reduced_size *= left_dim;
                } else if has_left_dim {
                    let source: &Operand<'_, V> = current_left.as_ref().unwrap_or(left);
                    current_left = Some(reduce_sum(&source.data, &source.dims, &[i]));
                } else if has_right_dim {
                    let source: &Operand<'_, V> = current_right.as_ref().unwrap_or(right);
                    current_right = Some(reduce_sum(&source.data, &source.dims, &[i]));
                }
            } else if has_left_dim && has_right_dim {
                if left_dim != right_dim {
                    return Err(internal("Einsum op: Input shapes do not align"));
                }
                lro.push(i);
                lro_size *= left_dim;
            } else if has_left_dim {
                lo.push(i);
                lo_size *= left_dim;
            } else {
                ro.push(i);
                ro_size *= right_dim;
            }
        }

        let left_permutation: Vec<usize> =
            lro.iter().chain(&lo).chain(reduce_dims).chain(&ro).copied().collect();
        let current_left = permute(current_left, left, &left_permutation)?;
        let right_permutation: Vec<usize> =
            lro.iter().chain(reduce_dims).chain(&ro).chain(&lo).copied().collect();
        let current_right = permute(current_right, right, &right_permutation)?;

        let output_dims: Vec<usize> = lro
            .iter()
            .chain(&lo)
            .map(|&i| left_dims[i])
            .chain(reduce_dims.iter().map(|_| 1))
            .chain(ro.iter().map(|&i| right_dims[i]))
            .collect();

        let left_data: &[V] = current_left.as_ref().map_or(&left.data, |c| &c.data);
        let right_data: &[V] = current_right.as_ref().map_or(&right.data, |c| &c.data);
        let mut output = mat_mul(
            self.parallel,
            self.kernel,
            (left_data, [lro_size, lo_size, reduced_size]),
            (right_data, [lro_size, reduced_size, ro_size]),
        )?;
        output.dims = output_dims;

        if is_final_pair {
            let current_subscript_order: Vec<usize> =
                lro.iter().chain(&lo).chain(reduce_dims).chain(&ro).copied().collect();
            let elements = self.finalize_output(&output, &current_subscript_order)?;
            return Ok(Operand::owned(elements, self.preprocessor.output_dims.clone()));
        }
        // Back to the order of the labels the inputs follow, for the next pair.
        let mut output_permutation = vec![0usize; output.dims.len()];
        for (iter, &i) in lro.iter().chain(&lo).chain(reduce_dims).chain(&ro).enumerate() {
            output_permutation[i] = iter;
        }
        if is_transpose_required(output.dims.len(), &output_permutation)? {
            if let Some(reshaped) =
                is_transpose_reshape_for_einsum(&output_permutation, &output.dims)
            {
                output.dims = reshaped;
            } else {
                output = transpose(&output.data, &output.dims, &output_permutation)?;
            }
        }
        Ok(output)
    }

    /// The original's `Run`: the elements of the output.
    ///
    /// # Errors
    ///
    /// [`KernelError`] when the operands do not align or a product refuses them.
    pub(super) fn run(&self) -> Result<Vec<V>, KernelError> {
        let pre = self.preprocessor;
        if pre.has_empty_input {
            return Ok(vec![V::default(); pre.output_dims.iter().product()]);
        }
        let num_subscript_labels = pre.num_subscript_indices;
        let last_input = &pre.subscript_indices_to_last_input;
        let inputs = &pre.inputs;

        // The labels last seen in the first input are summed away in it at once.
        let reduced_dims: Vec<usize> =
            (0..num_subscript_labels).filter(|&i| last_input[i] == Some(0)).collect();
        let mut result: Option<Operand<'static, V>> = (!reduced_dims.is_empty())
            .then(|| reduce_sum(&inputs[0].data, &inputs[0].dims, &reduced_dims));
        if inputs.len() == 1 {
            let candidate: &Operand<'_, V> = result.as_ref().unwrap_or(&inputs[0]);
            let all_dims: Vec<usize> = (0..num_subscript_labels).collect();
            return self.finalize_output(candidate, &all_dims);
        }

        // Two inputs or more: each pair before the last gives the left operand of the next, the last the output.
        let reduced_in = |input: usize| -> Vec<usize> {
            (0..num_subscript_labels).filter(|&dim| last_input[dim] == Some(input)).collect()
        };
        let last = inputs.len() - 1;
        for input in 1..last {
            let left: &Operand<'_, V> = result.as_ref().unwrap_or(&inputs[0]);
            let pair =
                self.pairwise_operand_process(left, &inputs[input], &reduced_in(input), false)?;
            result = Some(pair);
        }
        let left: &Operand<'_, V> = result.as_ref().unwrap_or(&inputs[0]);
        let output = self.pairwise_operand_process(left, &inputs[last], &reduced_in(last), true)?;
        Ok(output.data.into_owned())
    }
}
