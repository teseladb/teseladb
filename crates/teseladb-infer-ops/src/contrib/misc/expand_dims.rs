// Origin: 1ca0c1aa3c60726ada1b463982f28b167fc3a0838c16cba6975ced2608a3a023
// Origin: ad2f6dc878761fab6c41cff885c07a77417ea2f926cf615ec0ddaa426b87c443
//! ExpandDims (026 T268, FR-117), from the original's kernel on the CPU (`expand_dims.cc`, `expand_dims.h` of
//! `contrib_ops/cpu`): its input with a dimension of 1 inserted at `axis`, a scalar int32 input that counts from the
//! end when negative; the axis may be any of the `rank + 1` places.

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};

use crate::nn::conv::conv_attributes::{invalid, signed_dims};
use crate::nn::conv::convolution::shape_of;
use crate::tensor::layout::copy_elements;

/// The kernel of ExpandDims.
struct ExpandDims;

pub(super) fn create(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(ExpandDims))
}

impl OpKernel for ExpandDims {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let Some(axis_tensor) = ctx.input(1) else {
            return Err(invalid("input count mismatch"));
        };
        // The original's `TensorShape::IsScalar`: rank 0, or one dimension of 1.
        if !matches!(axis_tensor.shape().dims(), [] | [1]) {
            return Err(invalid("An axis tensor must be a scalar tensor."));
        }
        let axis = i64::from(axis_tensor.as_slice::<i32>()?[0]);
        let Some(x) = ctx.input(0) else {
            return Err(invalid("input count mismatch"));
        };
        let mut expanded = signed_dims(x.shape());
        let num_insertion_points = expanded.len() as i64 + 1;
        if axis < -num_insertion_points || axis >= num_insertion_points {
            return Err(invalid(format!(
                "Axis must be within range [{}, {}]. Axis is {axis}",
                -num_insertion_points,
                num_insertion_points - 1
            )));
        }
        let at = if axis >= 0 { axis } else { axis + num_insertion_points } as usize;
        expanded.insert(at, 1);
        let y = ctx.required_output(0, shape_of(&expanded)?)?;
        copy_elements(x, y)
    }
}
