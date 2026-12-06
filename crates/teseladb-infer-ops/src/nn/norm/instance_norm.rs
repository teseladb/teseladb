// Origin: 49081994019ff5dcd3c512366c0cd07f15674c961cc7c505b33ae74d6e1462a1
// Origin: fb666adda719cbe34d84300629e82b9a2d20a1725e4189cd1eb5ba2cdfc322ee
// Origin: a752bf6fa5fcf5d3b26cb2d8727f304be7d18aaf8ca48d54b02abc4663d35ba4
//! InstanceNormalization (026 T252, FR-117), from the original's kernel on the CPU (`instance_norm.cc`,
//! `instance_norm.h` and `instance_norm_helper.h` of `core/providers/cpu/nn`).
//!
//! Each channel of each sample is normalized by its own mean and deviation, then scaled and shifted by its channel's
//! scale and bias: `Y = X · s + (B - mean · s)` with `s = scale / sqrt(squared norm / W + epsilon)`, in `f32` as the
//! original's Eigen arrays compute it (the mean and the squared norm summed in order).

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};

use super::{Range, def_with};

const RANGES: &[Range] = &[(6, Some(21)), (22, None)];
const TYPES: &[DataType] = &[DataType::F32];

/// The original's `InstanceNormHelper::ValidateInputs` for the layout NCHW.
fn validate_inputs(
    input: &Tensor<'_>,
    scale: &Tensor<'_>,
    b: &Tensor<'_>,
) -> Result<(), KernelError> {
    let rank = input.shape().rank();
    if rank < 3 {
        return Err(KernelError::Invalid(format!(
            "Invalid input data: number of dimensions is less than 3: {rank}"
        )));
    }
    let in_channels = input.shape().dims()[1];
    for (name, tensor) in [("scale", scale), ("B", b)] {
        if tensor.shape().rank() != 1 {
            return Err(KernelError::Invalid(format!(
                "Invalid input {name}: number of dimensions is not 1: {}",
                tensor.shape().rank()
            )));
        }
        if tensor.len() != in_channels {
            return Err(KernelError::Invalid(format!(
                "Mismatch between input data and {name}: size of {name} != input channel count {} vs. {in_channels}",
                tensor.len()
            )));
        }
    }
    Ok(())
}

/// The kernel of InstanceNormalization.
struct InstanceNorm {
    epsilon: f32,
}

impl OpKernel for InstanceNorm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let scale = ctx.required_input(1)?;
        let b = ctx.required_input(2)?;
        validate_inputs(input, scale, b)?;
        let dims = input.shape().dims();
        let (n, c) = (dims[0], dims[1]);
        let w: usize = dims[2..].iter().product();
        let shape = *input.shape();
        let (x, scale, b) =
            (input.as_slice::<f32>()?, scale.as_slice::<f32>()?, b.as_slice::<f32>()?);
        let y = ctx.required_output(0, shape)?.as_mut_slice::<f32>()?;
        let epsilon = self.epsilon;
        // `nn/instance_norm.cc:38`: one loop over the rows on the calling thread.
        for (i, out) in y.chunks_mut(w.max(1)).take(n * c).enumerate() {
            let xi = &x[i * w..(i + 1) * w];
            let mean = xi.iter().fold(0.0f32, |acc, &v| acc + v) / w as f32;
            let squared_norm = xi.iter().fold(0.0f32, |acc, &v| acc + (v - mean) * (v - mean));
            let inv_stdev = 1.0 / (squared_norm / w as f32 + epsilon).sqrt();
            let channel_scale = inv_stdev * scale[i % c];
            let channel_shift = b[i % c] - mean * channel_scale;
            for (o, &v) in out.iter_mut().zip(xi) {
                *o = v * channel_scale + channel_shift;
            }
        }
        Ok(())
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(InstanceNorm { epsilon: info.attr_float_or("epsilon", 1e-5)? }))
}

/// Registers the kernels of InstanceNormalization.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def_with("InstanceNormalization", range, &[("T", TYPES)]), create)?;
    }
    Ok(())
}
