// Origin: 0474404b6845d2e07e2595f1207b84c0b4aae8a70c47176a412fdf50a27a1d14
// Origin: 857aea118e16e677eddc6348b224ce9c95ab47c23ce72a65b5d72fc9ce02cf26
// Origin: 56c503131f5d3e899f5cb6a361c7995a3c40c084bdeb8c7cff4d8c4b6ee3b93e
//! SkipLayerNormalization and SkipSimplifiedLayerNormalization (026 T262, FR-117), from the original's kernel on the
//! CPU (`contrib_ops/cpu/skip_layer_norm` and its shape checks): each row of `hidden_size` elements of `input` plus
//! the matching row of `skip` (which repeats over the batch when it has fewer rows) plus `bias`, normalized by its mean
//! and the square root of its variance plus `epsilon`, times `gamma` plus `beta`. The simplified operator leaves out
//! the mean and `beta`, and its fourth input is `bias`. Output 3, when the node asks for it, is the sum before the
//! normalization; outputs 1 and 2 are never produced on the CPU.
//!
//! The kernels are those of float and double; the original's 16-bit one stays out with its type. The original packs
//! 16-bit weights into floats when the graph loads, and the shapes of packed and unpacked weights go through the same
//! checks, with the same messages.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor, TensorShape};

use super::def;

const TYPES: &[DataType] = &[DataType::F32, DataType::F64];
/// The output of the sum of input, skip and bias.
const SUM_OUTPUT: usize = 3;

/// The kernel of the two operators: whether it is the simplified one, and its epsilon.
struct SkipLayerNorm {
    simplified: bool,
    epsilon: f32,
}

fn create(info: &KernelInfo<'_>, simplified: bool) -> Result<Box<dyn OpKernel>, KernelError> {
    let epsilon = info.attr_float("epsilon")?;
    if epsilon < 0.0 {
        return Err(KernelError::Invalid(format!("epsilon {epsilon} is negative")));
    }
    Ok(Box::new(SkipLayerNorm { simplified, epsilon }))
}

fn create_skip_layer_norm(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, false)
}

fn create_skip_simplified_layer_norm(
    info: &KernelInfo<'_>,
) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, true)
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `CheckSkipShape`.
fn check_skip(input: &TensorShape, skip: &TensorShape) -> Result<(), KernelError> {
    let (x, s) = (input.dims(), skip.dims());
    if s.len() != 3 && s.len() != 2 {
        return Err(invalid(format!(
            "skip is expected to have 3 or 2 dimensions, got {}",
            s.len()
        )));
    }
    if input != skip && ((s[0] != 1 || s.len() != 2) && x.len() != 3) {
        return Err(invalid(
            "skip is expected to have same shape as input or, a batch size of 1 or no batch size when input \
             has 3 dimensions",
        ));
    }
    if s[s.len() - 1] != x[x.len() - 1] || s[s.len() - 2] != x[x.len() - 2] {
        return Err(invalid("last two dimensions of skip needs to be same as input"));
    }
    Ok(())
}

/// The original's checks of gamma, beta and bias: one dimension of `hidden_size`.
fn check_vector(name: &str, shape: &TensorShape, hidden_size: usize) -> Result<(), KernelError> {
    let dims = shape.dims();
    if dims.len() != 1 {
        return Err(invalid(format!("{name} is expected to have 1 dimension, got {}", dims.len())));
    }
    if dims[0] != hidden_size {
        return Err(invalid(format!("Last dimension of {name} and input does not match")));
    }
    Ok(())
}

/// The floats of the kernel.
trait NormFloat: Element + Copy {
    fn of_f32(v: f32) -> Self;
    fn of_usize(v: usize) -> Self;
    fn add(self, o: Self) -> Self;
    fn sub(self, o: Self) -> Self;
    fn mul(self, o: Self) -> Self;
    fn div(self, o: Self) -> Self;
    fn sqrt(self) -> Self;
    /// `self * a + b` with one rounding, as the original's compiler contracts that expression on the nodes' CPU.
    fn mul_add(self, a: Self, b: Self) -> Self;
}

macro_rules! norm_float {
    ($t:ty) => {
        impl NormFloat for $t {
            fn of_f32(v: f32) -> $t {
                v as $t
            }
            fn of_usize(v: usize) -> $t {
                v as $t
            }
            fn add(self, o: $t) -> $t {
                self + o
            }
            fn sub(self, o: $t) -> $t {
                self - o
            }
            fn mul(self, o: $t) -> $t {
                self * o
            }
            fn div(self, o: $t) -> $t {
                self / o
            }
            fn sqrt(self) -> $t {
                <$t>::sqrt(self)
            }
            fn mul_add(self, a: $t, b: $t) -> $t {
                <$t>::mul_add(self, a, b)
            }
        }
    };
}

norm_float!(f32);
norm_float!(f64);

/// The inputs of one run, as slices.
struct Rows<'a, E> {
    input: &'a [E],
    skip: &'a [E],
    gamma: &'a [E],
    beta: Option<&'a [E]>,
    bias: Option<&'a [E]>,
    hidden_size: usize,
}

impl<E: NormFloat> Rows<'_, E> {
    /// Element `h` of row `task` of input plus skip plus bias, the skip taken modulo its size as in the original.
    fn sum(&self, task: usize, h: usize) -> E {
        let offset = task * self.hidden_size;
        let mut val = self.input[offset + h].add(self.skip[offset % self.skip.len() + h]);
        if let Some(bias) = self.bias {
            val = val.add(bias[h]);
        }
        val
    }

    /// The original's `ComputeJob` for row `task`, into `out`.
    fn normalize(&self, task: usize, epsilon: f32, simplified: bool, out: &mut [E]) {
        let n = E::of_usize(self.hidden_size);
        let mut mean = E::of_f32(0.0);
        let mut mean_square = E::of_f32(0.0);
        for (h, o) in out.iter_mut().enumerate() {
            let val = self.sum(task, h);
            *o = val;
            mean = mean.add(val);
            mean_square = mean_square.add(val.mul(val));
        }
        mean = mean.div(n);
        let eps = E::of_f32(epsilon);
        let deviation = if simplified {
            mean_square.div(n).add(eps).sqrt()
        } else {
            // The original's compiler contracts `mean_square / n - mean * mean` into one fused multiply-subtract.
            E::of_f32(0.0).sub(mean).mul_add(mean, mean_square.div(n)).add(eps).sqrt()
        };
        for (h, o) in out.iter_mut().enumerate() {
            *o = if simplified {
                o.div(deviation).mul(self.gamma[h])
            } else {
                let normalized = o.sub(mean).div(deviation);
                match self.beta {
                    None => normalized.mul(self.gamma[h]),
                    // The original's compiler contracts `normalized * gamma + beta` into one fused multiply-add.
                    Some(beta) => normalized.mul_add(self.gamma[h], beta[h]),
                }
            };
        }
    }
}

fn optional<'a, E: Element>(t: Option<&'a Tensor<'a>>) -> Result<Option<&'a [E]>, KernelError> {
    t.map(|t| t.as_slice::<E>()).transpose().map_err(KernelError::from)
}

impl SkipLayerNorm {
    fn compute_typed<E: NormFloat>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let dims = input.shape().dims();
        if dims.len() != 3 && dims.len() != 2 {
            return Err(invalid(format!(
                "input is expected to have 3 or 2 dimensions, got {}",
                dims.len()
            )));
        }
        let hidden_size = dims[dims.len() - 1];
        if hidden_size == 0 || i32::try_from(hidden_size).is_err() {
            return Err(invalid(format!(
                "hidden_size must be positive and no greater than {}. Got {hidden_size}.",
                i32::MAX
            )));
        }
        let skip = ctx.input(1).ok_or_else(|| invalid("skip is expected but not provided"))?;
        check_skip(input.shape(), skip.shape())?;
        let gamma = ctx.input(2).ok_or_else(|| invalid("gamma is expected but not provided"))?;
        check_vector("gamma", gamma.shape(), hidden_size)?;
        let beta = if self.simplified { None } else { ctx.input(3) };
        let bias = ctx.input(if self.simplified { 3 } else { 4 });
        if let Some(beta) = beta {
            check_vector("beta", beta.shape(), hidden_size)?;
        }
        if let Some(bias) = bias {
            check_vector("bias", bias.shape(), hidden_size)?;
        }
        let rows = Rows {
            input: input.as_slice::<E>()?,
            skip: skip.as_slice::<E>()?,
            gamma: gamma.as_slice::<E>()?,
            beta: optional::<E>(beta)?,
            bias: optional::<E>(bias)?,
            hidden_size,
        };
        let shape = *input.shape();
        let tasks = rows.input.len() / hidden_size;
        let (epsilon, simplified) = (self.epsilon, self.simplified);
        let output = ctx.required_output(0, shape)?.as_mut_slice::<E>()?;
        for (task, out) in output.chunks_exact_mut(hidden_size).enumerate().take(tasks) {
            rows.normalize(task, epsilon, simplified, out);
        }
        if let Some(sum) = ctx.output(SUM_OUTPUT, shape)? {
            for (i, s) in sum.as_mut_slice::<E>()?.iter_mut().enumerate() {
                *s = rows.sum(i / hidden_size, i % hidden_size);
            }
        }
        Ok(())
    }
}

impl OpKernel for SkipLayerNorm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => self.compute_typed::<f32>(ctx),
            DataType::F64 => self.compute_typed::<f64>(ctx),
            other => Err(invalid(format!("{} of {other}", ctx.op_type()))),
        }
    }
}

/// Registers the kernels of SkipLayerNormalization and SkipSimplifiedLayerNormalization.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &dtype in TYPES {
        registry.register(def("SkipLayerNormalization", &[dtype]), create_skip_layer_norm)?;
        registry.register(
            def("SkipSimplifiedLayerNormalization", &[dtype]),
            create_skip_simplified_layer_norm,
        )?;
    }
    Ok(())
}
