// Origin: 76588c8e52771252155b7d9adcac5a0514270f15b717aadafbafea30c280b0e1
// Origin: 34de2e0176840360786b16dd6f64a46d87e65bbe959f39d71f84c9adda5df42f
// Origin: 85678dfb9ebe019a7f23d0ff6a502b8adff7646f210c597ab1e94a0ae4b91b26
// Origin: 78351e020052a94e83e54b02d64fcd9c8fcf70dd0f355422102273bbe52175ae
//! BiasGelu and FastGelu of the original's own domain (026 T264, FR-117), from its `BiasGelu<float, false>` and
//! `BiasGelu<float, true>` (`bias_gelu.cc`, `bias_gelu.h`, `fast_gelu.cc`) with the checks of `bias_gelu_helper.h`:
//! the input, with the bias of its last dimension added when the node has one, through GELU, with the error function
//! for BiasGelu and with its approximation by the hyperbolic tangent, `0.5 * x * (1 + tanh(x * (C * x * x + B)))`, for
//! FastGelu. The error function and the hyperbolic tangent are those of `teseladb-infer-math`, as the original calls
//! its math library; the original's split of the rows, or of stretches of 4096 elements without a bias, over its
//! thread pool is a split over the job's threads (D-237, T280).

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer_math::func;
use teseladb_infer_math::platform::FloatKernel;

use crate::activation::func_error;
use crate::math::unary::{ELEMENTS_PER_TASK, Split, split_map};

/// `sqrt(2 / pi)`, the original's `B` of the approximation.
const B: f32 = 0.797_884_6;
/// `0.044715 * sqrt(2 / pi)`, the original's `C` of the approximation.
const C: f32 = 0.035_677_407;
/// `1 / sqrt(2)` in float, the original's `T{1} / std::numbers::sqrt2_v<T>`.
const FRAC_1_SQRT_2: f32 = 1.0 / std::f32::consts::SQRT_2;

/// The kernel of BiasGelu (`use_approximation` false) and FastGelu (true).
struct BiasGelu {
    use_approximation: bool,
    kernel: FloatKernel,
}

fn invalid(message: String) -> KernelError {
    KernelError::Invalid(message)
}

/// The original's `bias_gelu_helper::CheckInputs`.
fn check_inputs(input_dims: &[usize], bias_dims: Option<&[usize]>) -> Result<(), KernelError> {
    let Some(&last) = input_dims.last() else {
        return Err(invalid(format!(
            "Input 0 is expected to have 1 or more dimensions, got {}",
            input_dims.len()
        )));
    };
    if let Some(bias_dims) = bias_dims {
        if bias_dims.len() != 1 {
            return Err(invalid(format!(
                "Input 1 is expected to have 1 dimensions, got {}",
                bias_dims.len()
            )));
        }
        if bias_dims[0] != last {
            return Err(invalid(
                "Input 1 dimension 0 should have same length as the last dimension of input 0"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

impl BiasGelu {
    /// The original's loop without a bias, FastGelu alone: one stretch.
    fn without_bias(&self, input: &[f32], output: &mut [f32]) {
        for (o, &value) in output.iter_mut().zip(input) {
            *o = value * (C * value * value + B);
        }
        func::tanh_in_place(self.kernel, output);
        for (o, &value) in output.iter_mut().zip(input) {
            *o = 0.5 * value * (*o + 1.0);
        }
    }

    /// The original's `AddBiasGelu` on rows of the bias's length: the bias added, then GELU.
    fn add_bias_gelu(
        &self,
        input: &[f32],
        bias: &[f32],
        output: &mut [f32],
    ) -> Result<(), func::FuncError> {
        let mut temp = vec![0.0f32; bias.len()];
        let mut scaled = if self.use_approximation { Vec::new() } else { vec![0.0f32; bias.len()] };
        for (input, output) in input.chunks(bias.len()).zip(output.chunks_mut(bias.len())) {
            if self.use_approximation {
                for (((o, t), &x), &b) in output.iter_mut().zip(&mut temp).zip(input).zip(bias) {
                    let value = x + b;
                    *o = value * (C * value * value + B);
                    *t = value * 0.5;
                }
                func::tanh_in_place(self.kernel, output);
            } else {
                for (((s, t), &x), &b) in scaled.iter_mut().zip(&mut temp).zip(input).zip(bias) {
                    let value = x + b;
                    *s = value * FRAC_1_SQRT_2;
                    *t = value * 0.5;
                }
                func::erf(self.kernel, &scaled, output)?;
            }
            for (o, &t) in output.iter_mut().zip(&temp) {
                *o = t * (*o + 1.0);
            }
        }
        Ok(())
    }
}

impl OpKernel for BiasGelu {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let bias = ctx.input(1);
        check_inputs(input.shape().dims(), bias.map(|b| b.shape().dims()))?;
        let parallel = ctx.parallel();
        let x = input.as_slice::<f32>()?;
        let y = ctx.required_output(0, *input.shape())?.as_mut_slice::<f32>()?;
        if x.is_empty() {
            return Ok(());
        }
        let Some(bias) = bias else {
            if !self.use_approximation {
                return Err(invalid("BiasGelu needs its bias".to_string()));
            }
            // `contrib_ops/cpu/bert/bias_gelu.cc:49-70`: tasks of 4,096 elements.
            let split = Split::Stretches(ELEMENTS_PER_TASK);
            return split_map(parallel, split, x, y, &|input, output| {
                self.without_bias(input, output);
                Ok::<(), KernelError>(())
            });
        };
        let bias = bias.as_slice::<f32>()?;
        // `contrib_ops/cpu/bert/bias_gelu.cc:84-95`: one task per row of the bias's length.
        split_map(parallel, Split::Stretches(bias.len()), x, y, &|input, output| {
            self.add_bias_gelu(input, bias, output).map_err(func_error)
        })
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

pub(super) fn create_bias_gelu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(BiasGelu { use_approximation: false, kernel: crate::cpu::float_kernel(info) }))
}

pub(super) fn create_fast_gelu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(BiasGelu { use_approximation: true, kernel: crate::cpu::float_kernel(info) }))
}
