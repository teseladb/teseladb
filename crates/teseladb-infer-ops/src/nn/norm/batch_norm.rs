// Origin: e3c287a451036f2481ee0620cfbb249aae2e373ff371a5c584fe78d169d42f28
// Origin: 16d521be0276be33d1dcdda9bb001330fbe9235c6b2dcc49332fccc11e9916f7
// Origin: 90d194f12d1d7cec493fd7b693626d484ea811535b4f369873929da5735fc6f5
//! BatchNormalization (026 T252, FR-117), from the original's kernel on the CPU (`batch_norm.cc`, `batch_norm.h` and
//! `batch_norm_helper.h` of `core/providers/cpu/nn`), with its training support, which every build of the original
//! but the minimal one has.
//!
//! `Y = X · s + b` per channel (spatial) or per element of a sample (`spatial` 0, an attribute before opset 9), with
//! `s = scale / sqrt(var + epsilon)` and `b = B - mean · s`, as the original computes them with Eigen's arrays. In the
//! training mode (`training_mode` 1 from opset 14, more than one output before it; spatial only) the mean and the
//! variance are the batch's own, and the outputs after Y take the running mean and variance and, before opset 14, the
//! batch's mean and inverse deviation.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};

use super::{Float, Range, def_with};

const RANGES: &[Range] = &[(7, Some(8)), (9, Some(13)), (14, Some(14)), (15, None)];
const TYPES: &[DataType] = &[DataType::F32, DataType::F64];
/// The names of the inputs after X, as the original's messages name them.
const PARAMETERS: [&str; 4] = ["scale", "B", "mean", "var"];

/// The original's `BatchNormHelper::ValidateInputs` for the layout NCHW.
fn validate_inputs(
    x: &Tensor<'_>,
    params: [&Tensor<'_>; 4],
    is_spatial: bool,
) -> Result<(), KernelError> {
    let x_dims = x.shape().dims();
    if x_dims.is_empty() {
        return Err(KernelError::Invalid("Invalid input X: NumDimensions() < 1".into()));
    }
    let num_channels = if x_dims.len() > 1 { x_dims[1] } else { 1 };
    let num_feature_dims = x_dims.len().saturating_sub(2);
    let expected_rank = if is_spatial { 1 } else { num_feature_dims + 1 };
    for (name, tensor) in PARAMETERS.iter().zip(params) {
        let dims = tensor.shape().dims();
        if dims.len() != expected_rank {
            return Err(KernelError::Invalid(format!(
                "Invalid input {name}: NumDimensions() != {expected_rank}"
            )));
        }
        if dims[0] != num_channels {
            return Err(KernelError::Invalid(format!(
                "Invalid input {name}: 0th dimension != {num_channels}"
            )));
        }
        if !is_spatial {
            for feature in 0..num_feature_dims {
                if dims[1 + feature] != x_dims[2 + feature] {
                    return Err(KernelError::Invalid(format!(
                        "Invalid input {name}: {} dimension != {}",
                        1 + feature,
                        x_dims[2 + feature]
                    )));
                }
            }
        }
    }
    Ok(())
}

/// The kernel of BatchNormalization.
struct BatchNorm {
    epsilon: f32,
    momentum: f32,
    is_spatial: bool,
    is_train: bool,
}

impl BatchNorm {
    /// The original's training mode: each channel's mean and variance over the batch (`saved_mean`, and the
    /// variance turned into `saved_inv_std`), the running statistics moved towards them by `momentum`, and the
    /// output normalized with the batch's own statistics.
    fn train<T: Float>(
        &self,
        ctx: &mut KernelContext<'_>,
        x: &[T],
        (n, c, sample_size): (usize, usize, usize),
    ) -> Result<(Vec<T>, Vec<T>), KernelError> {
        let input_mean = ctx.required_input(3)?;
        let input_var = ctx.required_input(4)?;
        let (mean_shape, var_shape) = (*input_mean.shape(), *input_var.shape());
        let count = T::from_usize(n * sample_size);
        let mut saved_mean = vec![T::from_f64(0.0); c];
        for nc in 0..n * c {
            let col = &x[nc * sample_size..(nc + 1) * sample_size];
            saved_mean[nc % c] =
                saved_mean[nc % c] + col.iter().fold(T::from_f64(0.0), |a, &v| a + v);
        }
        saved_mean.iter_mut().for_each(|m| *m = *m / count);
        let mut saved_var = vec![T::from_f64(0.0); c];
        for nc in 0..n * c {
            let col = &x[nc * sample_size..(nc + 1) * sample_size];
            let m = saved_mean[nc % c];
            saved_var[nc % c] = saved_var[nc % c]
                + col.iter().fold(T::from_f64(0.0), |a, &v| a + (v - m) * (v - m));
        }
        saved_var.iter_mut().for_each(|v| *v = *v / count);
        let momentum = T::from_f64(f64::from(self.momentum));
        let keep = T::from_f64(1.0 - f64::from(self.momentum));
        let running = |input: &[T], saved: &[T]| -> Vec<T> {
            input.iter().zip(saved).map(|(&i, &s)| i * momentum + s * keep).collect()
        };
        let running_mean = running(input_mean.as_slice::<T>()?, &saved_mean);
        let running_var = running(input_var.as_slice::<T>()?, &saved_var);
        let epsilon = T::from_f64(f64::from(self.epsilon));
        let one = T::from_f64(1.0);
        let inv_std: Vec<T> = saved_var.iter().map(|&v| (one / (v + epsilon)).sqrt()).collect();
        for (index, shape, values) in [
            (1, mean_shape, &running_mean),
            (2, var_shape, &running_var),
            (3, mean_shape, &saved_mean),
            (4, var_shape, &inv_std),
        ] {
            if let Some(out) = ctx.output(index, shape)? {
                out.as_mut_slice::<T>()?.copy_from_slice(values);
            }
        }
        Ok((inv_std, saved_mean))
    }

    fn run<T: Float>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let scale = ctx.required_input(1)?;
        let bias = ctx.required_input(2)?;
        let mean = ctx.required_input(3)?;
        let var = ctx.required_input(4)?;
        validate_inputs(x, [scale, bias, mean, var], self.is_spatial)?;
        let dims = x.shape().dims();
        let n = dims[0];
        let c = if dims.len() == 1 { 1 } else { dims[1] };
        let sample_size: usize = dims.iter().skip(2).product();
        let (rows, row_len, params_len) = if self.is_spatial {
            (n * c, sample_size, c)
        } else {
            (n, sample_size * c, sample_size * c)
        };
        let shape = *x.shape();
        let x = x.as_slice::<T>()?;
        let (inv_std, mean): (Vec<T>, Vec<T>) = if self.is_train {
            self.train(ctx, x, (n, c, sample_size))?
        } else {
            let epsilon = T::from_f64(f64::from(self.epsilon));
            let one = T::from_f64(1.0);
            let inv_std = var.as_slice::<T>()?[..params_len]
                .iter()
                .map(|&v| one / (v + epsilon).sqrt())
                .collect();
            (inv_std, mean.as_slice::<T>()?[..params_len].to_vec())
        };
        let new_scale: Vec<T> =
            inv_std.iter().zip(scale.as_slice::<T>()?).map(|(&i, &s)| i * s).collect();
        let new_bias: Vec<T> = bias
            .as_slice::<T>()?
            .iter()
            .zip(&mean)
            .zip(&new_scale)
            .map(|((&b, &m), &s)| b - m * s)
            .collect();
        let y = ctx.required_output(0, shape)?.as_mut_slice::<T>()?;
        for row in 0..rows {
            let span = row * row_len..(row + 1) * row_len;
            for (k, (out, &v)) in y[span.clone()].iter_mut().zip(&x[span]).enumerate() {
                let p = if self.is_spatial { row % c } else { k };
                *out = v * new_scale[p] + new_bias[p];
            }
        }
        Ok(())
    }
}

impl OpKernel for BatchNorm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => self.run::<f32>(ctx),
            DataType::F64 => self.run::<f64>(ctx),
            other => Err(KernelError::Invalid(format!(
                "BatchNormalization: type {other} is not supported"
            ))),
        }
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let is_spatial = info.attr_int_or("spatial", 1)? == 1;
    let is_train = if info.node().version >= 14 {
        info.attr_int_or("training_mode", 0)? == 1
    } else {
        info.output_count() > 1
    };
    let momentum = if is_train { info.attr_float_or("momentum", 0.9)? } else { 0.0 };
    if is_train && !is_spatial {
        return Err(KernelError::Invalid("Training mode only supports spatial BN".into()));
    }
    Ok(Box::new(BatchNorm {
        epsilon: info.attr_float_or("epsilon", 1e-5)?,
        momentum,
        is_spatial,
        is_train,
    }))
}

/// Registers the kernels of BatchNormalization.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        let constraints: &[(&str, &[DataType])] = match range.0 {
            14 => &[("T", TYPES), ("U", TYPES)],
            15 => &[("T", TYPES), ("T1", TYPES), ("T2", TYPES)],
            _ => &[("T", TYPES)],
        };
        registry.register(def_with("BatchNormalization", range, constraints), create)?;
    }
    Ok(())
}
