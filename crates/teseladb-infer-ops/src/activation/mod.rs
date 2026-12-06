// Origin: 1bf59c6788cd280916c1a658089958282fd6cb45d6d3d97ea5db06152558f5b7
// Origin: 0e8fd0b7980dd9ea26f1759757cecf969f9efaf5008ed284796015b0255c100b
// Origin: 92e89e877b27e4d6d2f2f72af2b23c16579611608294d05db1d6748e2fd99c27
// Origin: bec79585650718ef147d96452d39d114595895235bb9e1658b1e0dfd2c8ba8d3
// Origin: 375a5d994c7516cb2d837c7eccb51543b31a3f2b4df7425ecbd47de66f285f7b
//! The activation operators (026 T242, FR-117), from the original's activation kernels on the CPU and its Clip, Gelu
//! and Shrink: each output element is a function of the input element at its place, with the operator's attributes.
//! Softmax, LogSoftmax and Hardmax, which take a whole row, are in [`softmax`]. Tanh is in math/unary and PRelu in
//! math/binary, as their kernels sit with those families.
//!
//! The kernels are registered as the original registers them, by operator, version range and element type, in the
//! types of contracts/graph-runtime.md; those of 16-bit floats stay out. The original computes them with Eigen's array
//! expressions, which here are the same expressions on each element; where it calls its math library (Sigmoid of
//! float, the two Gelu), the kernels call the vectorized functions of `teseladb-infer-math` with the CPU's fastest
//! kernel. An attribute missing from the node takes the default of the operator's schema. The work is split over the
//! job's threads in stretches of [`ELEMENTS_PER_TASK`] elements.
//!
//! [`Activation`] is also the original's `ElementWiseRangedTransform`: [`Activation::create`] builds one by name, with
//! Tanh and the ScaledTanh and ParametricSoftplus of the original's own operators, for FusedGemm and for those two
//! kernels (`contrib::fused`); Gelu of the original's own domain is the kernel of Gelu here.

mod softmax;

use teseladb_infer::exec::{
    KernelContext, KernelCreateFn, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};
use teseladb_infer::model::AttrValue;
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::func::{self, FuncError};
use teseladb_infer_math::platform::FloatKernel;

use crate::math::binary::num::Num;
use crate::math::unary::{ELEMENTS_PER_TASK, Range, def, elements};

/// The name of the type constraint of the family.
const T: &str = "T";

/// Writes `f` of each element of `x` into `y`, in stretches over the job's threads.
fn map<I: Element + Sync, O: Element + Send>(
    parallel: &dyn Parallel,
    x: &[I],
    y: &mut [O],
    f: &(dyn Fn(I) -> O + Sync),
) {
    let apply = |out: &mut [O], input: &[I]| {
        for (o, &v) in out.iter_mut().zip(input) {
            *o = f(v);
        }
    };
    if parallel.degree_of_parallelism() <= 1 || x.len() <= ELEMENTS_PER_TASK {
        apply(y, x);
        return;
    }
    let mut tasks: Vec<_> = y
        .chunks_mut(ELEMENTS_PER_TASK)
        .zip(x.chunks(ELEMENTS_PER_TASK))
        .map(|(out, input)| move || apply(out, input))
        .collect();
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
}

/// Output 0, of the shape of input 0, each element `f` of the input's.
fn unary<E: Element + Sync + Send>(
    ctx: &mut KernelContext<'_>,
    f: &(dyn Fn(E) -> E + Sync),
) -> Result<(), KernelError> {
    let input = ctx.required_input(0)?;
    let parallel = ctx.parallel();
    let x = elements::<E>(input)?;
    let y = ctx.required_output(0, *input.shape())?;
    map(parallel, &x, y.as_mut_slice::<E>()?, f);
    Ok(())
}

/// A refusal of a function of `teseladb-infer-math` as a kernel's error.
pub(crate) fn func_error(e: FuncError) -> KernelError {
    KernelError::Invalid(e.to_string())
}

/// `f` of each stretch of `stretch` elements of `x` into the same stretch of `y` (the last one shorter), over the
/// job's threads; the first error of a stretch, if any.
pub(crate) fn stretches<E: Send>(
    parallel: &dyn Parallel,
    x: &[f32],
    y: &mut [f32],
    stretch: usize,
    f: &(dyn Fn(&[f32], &mut [f32]) -> Result<(), E> + Sync),
) -> Result<(), E> {
    let stretch = stretch.max(1);
    if parallel.degree_of_parallelism() <= 1 || x.len() <= stretch {
        return x.chunks(stretch).zip(y.chunks_mut(stretch)).try_for_each(|(i, o)| f(i, o));
    }
    let mut results: Vec<Option<E>> = (0..x.len().div_ceil(stretch)).map(|_| None).collect();
    let mut tasks: Vec<_> = y
        .chunks_mut(stretch)
        .zip(x.chunks(stretch))
        .zip(results.iter_mut())
        .map(|((out, input), result)| move || *result = f(input, out).err())
        .collect();
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
    drop(tasks);
    results.into_iter().flatten().next().map_or(Ok(()), Err)
}

/// Output 0 of a function of `teseladb-infer-math` over input 0, a float, in stretches over the job's threads.
pub(crate) fn vectorized(
    ctx: &mut KernelContext<'_>,
    f: &(dyn Fn(&[f32], &mut [f32]) -> Result<(), FuncError> + Sync),
) -> Result<(), KernelError> {
    let input = ctx.required_input(0)?;
    let parallel = ctx.parallel();
    let x = elements::<f32>(input)?;
    let y = ctx.required_output(0, *input.shape())?.as_mut_slice::<f32>()?;
    if parallel.degree_of_parallelism() <= 1 {
        return f(&x, y).map_err(func_error);
    }
    stretches(parallel, &x, y, ELEMENTS_PER_TASK, f).map_err(func_error)
}

/// The floats of the family, with the functions of Eigen's array expressions.
trait Float: Num + std::ops::Neg<Output = Self> {
    const ZERO: Self;
    const ONE: Self;
    fn of(v: f32) -> Self;
    fn exp(self) -> Self;
    fn ln(self) -> Self;
    fn ln_1p(self) -> Self;
    fn abs(self) -> Self;
    fn tanh(self) -> Self;
}

macro_rules! float {
    ($($ty:ty),*) => {$(
        impl Float for $ty {
            const ZERO: $ty = 0.0;
            const ONE: $ty = 1.0;
            fn of(v: f32) -> $ty {
                <$ty>::from_f64(f64::from(v))
            }
            fn exp(self) -> $ty {
                <$ty>::exp(self)
            }
            fn ln(self) -> $ty {
                <$ty>::ln(self)
            }
            fn ln_1p(self) -> $ty {
                <$ty>::ln_1p(self)
            }
            fn abs(self) -> $ty {
                <$ty>::abs(self)
            }
            fn tanh(self) -> $ty {
                <$ty>::tanh(self)
            }
        }
    )*};
}
float!(f32, f64);

/// Eigen's `cwiseMax`: `b` where `a < b`, `a` otherwise.
fn max_of<E: PartialOrd>(a: E, b: E) -> E {
    if a < b { b } else { a }
}

/// Eigen's `cwiseMin`: `b` where `b < a`, `a` otherwise.
fn min_of<E: PartialOrd>(a: E, b: E) -> E {
    if b < a { b } else { a }
}

/// The element-wise activations with their attributes, the original's functors of `ElementWiseRangedTransform`
/// (with ScaledTanh and ParametricSoftplus of its own domain's `contrib_ops/cpu/activations.h`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Activation {
    Celu { alpha: f32 },
    Elu { alpha: f32 },
    HardSigmoid { alpha: f32, beta: f32 },
    LeakyRelu { alpha: f32 },
    ParametricSoftplus { alpha: f32, beta: f32 },
    Relu,
    ScaledTanh { alpha: f32, beta: f32 },
    Selu { alpha: f32, gamma: f32 },
    Sigmoid,
    Softplus,
    Softsign,
    Tanh,
    ThresholdedRelu { alpha: f32 },
}

impl Activation {
    /// The activation of one element of type `E`.
    fn apply<E: Float>(self, x: E) -> E {
        match self {
            Activation::Celu { alpha } => {
                let a = E::of(alpha);
                max_of(x, E::ZERO).add(min_of(a.mul(x.div(a).exp().sub(E::ONE)), E::ZERO))
            }
            Activation::Elu { alpha } => {
                if x >= E::ZERO {
                    x
                } else {
                    E::of(alpha).mul(x.exp().sub(E::ONE))
                }
            }
            Activation::HardSigmoid { alpha, beta } => {
                max_of(min_of(E::of(alpha).mul(x).add(E::of(beta)), E::ONE), E::ZERO)
            }
            Activation::LeakyRelu { alpha } => {
                if x >= E::ZERO {
                    x
                } else {
                    E::of(alpha).mul(x)
                }
            }
            Activation::Relu => max_of(x, E::ZERO),
            Activation::Selu { alpha, gamma } => {
                if x > E::ZERO {
                    E::of(gamma).mul(x)
                } else {
                    E::of(gamma).mul(E::of(alpha)).mul(x.exp().sub(E::ONE))
                }
            }
            Activation::Sigmoid => {
                let s = E::ONE.div(E::ONE.add((-x.abs()).exp()));
                if x >= E::ZERO { s } else { E::ONE.sub(s) }
            }
            Activation::Softplus => {
                if x > E::ZERO {
                    x.add((-x).exp().ln_1p())
                } else {
                    x.exp().ln_1p()
                }
            }
            Activation::Softsign => E::ONE.div(E::ONE.add(x.abs())).mul(x),
            Activation::ThresholdedRelu { alpha } => {
                if x > E::of(alpha) {
                    x
                } else {
                    E::ZERO
                }
            }
            Activation::Tanh => x.tanh(),
            Activation::ScaledTanh { alpha, beta } => E::of(alpha).mul(x.mul(E::of(beta)).tanh()),
            Activation::ParametricSoftplus { alpha, beta } => {
                let bx = x.mul(E::of(beta));
                let softplus = if bx > E::ZERO {
                    bx.add((-bx).exp().add(E::ONE).ln())
                } else {
                    bx.exp().add(E::ONE).ln()
                };
                E::of(alpha).mul(softplus)
            }
        }
    }

    /// The activation of `data` of float in place: the logistic function and the hyperbolic tangent on the
    /// vectorized functions of `teseladb-infer-math`, as the original's functors of float call its math library,
    /// the rest element by element.
    pub(crate) fn apply_in_place(self, kernel: FloatKernel, data: &mut [f32]) {
        match self {
            Activation::Sigmoid => func::logistic_in_place(kernel, data),
            Activation::Tanh => func::tanh_in_place(kernel, data),
            a => {
                for v in data {
                    *v = a.apply(*v);
                }
            }
        }
    }

    /// The activation of `data` of double in place, element by element.
    pub(crate) fn apply_in_place_f64(self, data: &mut [f64]) {
        for v in data {
            *v = self.apply(*v);
        }
    }

    /// The original's `ElementWiseRangedTransform<float>::Create`: the activation named `kind`, each parameter its
    /// functor reads taken by `attribute` from the attributes of that name ([`float_param`]), or the original's
    /// errors.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] for an unknown kind or a parameter missing or not a float.
    pub(crate) fn create<'v>(
        kind: &str,
        attribute: &dyn Fn(&str) -> Option<&'v AttrValue>,
    ) -> Result<Activation, KernelError> {
        let param = |name: &str| float_param(name, attribute(name));
        Ok(match kind {
            "Celu" => Activation::Celu { alpha: param("alpha")? },
            "Elu" => Activation::Elu { alpha: param("alpha")? },
            "HardSigmoid" => {
                Activation::HardSigmoid { alpha: param("alpha")?, beta: param("beta")? }
            }
            "LeakyRelu" => Activation::LeakyRelu { alpha: param("alpha")? },
            "Softplus" => Activation::Softplus,
            "Relu" => Activation::Relu,
            "Sigmoid" => Activation::Sigmoid,
            "Softsign" => Activation::Softsign,
            "Tanh" => Activation::Tanh,
            "ThresholdedRelu" => Activation::ThresholdedRelu { alpha: param("alpha")? },
            "Selu" => Activation::Selu { alpha: param("alpha")?, gamma: param("gamma")? },
            "ParametricSoftplus" => {
                Activation::ParametricSoftplus { alpha: param("alpha")?, beta: param("beta")? }
            }
            "ScaledTanh" => Activation::ScaledTanh { alpha: param("alpha")?, beta: param("beta")? },
            _ => return Err(KernelError::Invalid("unknown kernel type".to_string())),
        })
    }
}

/// The original's `GetFloatParam`: the float of attribute `name`, which must be there and be a float.
///
/// # Errors
///
/// [`KernelError::Invalid`] with the original's messages.
pub(crate) fn float_param(name: &str, value: Option<&AttrValue>) -> Result<f32, KernelError> {
    match value {
        None => Err(KernelError::Invalid(format!("No attribute with name:'{name}'is defined."))),
        Some(AttrValue::Float(v)) => Ok(*v),
        Some(_) => {
            Err(KernelError::Invalid(format!("Attribute name and type don't match for '{name}'")))
        }
    }
}

/// The kernel of an element-wise activation; Sigmoid and Tanh of float on the functions of `teseladb-infer-math`.
struct ActivationKernel {
    activation: Activation,
    kernel: FloatKernel,
}

impl OpKernel for ActivationKernel {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = self.activation;
        let kernel = self.kernel;
        match ctx.required_input(0)?.dtype() {
            DataType::F32 if matches!(a, Activation::Sigmoid) => {
                vectorized(ctx, &|x, y| func::logistic(kernel, x, y))
            }
            DataType::F32 if matches!(a, Activation::Tanh) => {
                vectorized(ctx, &|x, y| func::tanh(kernel, x, y))
            }
            DataType::F32 => unary::<f32>(ctx, &|x| a.apply(x)),
            DataType::F64 => unary::<f64>(ctx, &|x| a.apply(x)),
            DataType::I8 if matches!(a, Activation::Relu) => unary::<i8>(ctx, &|x| max_of(x, 0)),
            DataType::I32 if matches!(a, Activation::Relu) => unary::<i32>(ctx, &|x| max_of(x, 0)),
            other => Err(KernelError::Invalid(format!("{} of {other}", ctx.op_type()))),
        }
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// The kernel of an element-wise activation.
pub(crate) fn boxed(
    info: &KernelInfo<'_>,
    activation: Activation,
) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(ActivationKernel { activation, kernel: crate::cpu::float_kernel(info) }))
}

fn create_celu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::Celu { alpha: info.attr_float_or("alpha", 1.0)? })
}

fn create_elu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::Elu { alpha: info.attr_float_or("alpha", 1.0)? })
}

fn create_hard_sigmoid(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(
        info,
        Activation::HardSigmoid {
            alpha: info.attr_float_or("alpha", 0.2)?,
            beta: info.attr_float_or("beta", 0.5)?,
        },
    )
}

fn create_leaky_relu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::LeakyRelu { alpha: info.attr_float_or("alpha", 0.01)? })
}

fn create_relu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::Relu)
}

/// The defaults of Selu's attributes in the operator's schema.
const SELU_ALPHA: f32 = 1.673_263_2;
const SELU_GAMMA: f32 = 1.050_701;

fn create_selu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(
        info,
        Activation::Selu {
            alpha: info.attr_float_or("alpha", SELU_ALPHA)?,
            gamma: info.attr_float_or("gamma", SELU_GAMMA)?,
        },
    )
}

fn create_sigmoid(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::Sigmoid)
}

fn create_softplus(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::Softplus)
}

fn create_softsign(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::Softsign)
}

fn create_thresholded_relu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    boxed(info, Activation::ThresholdedRelu { alpha: info.attr_float_or("alpha", 1.0)? })
}

/// The kernel of Gelu over floats: with the error function, or with its approximation by the hyperbolic tangent.
struct Gelu {
    tanh: bool,
    kernel: FloatKernel,
}

/// `sqrt(2 / pi)` and `0.044715 * sqrt(2 / pi)`, the original's constants of the approximation.
const GELU_B: f32 = 0.797_884_6;
const GELU_C: f32 = 0.035_677_407;

impl OpKernel for Gelu {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let kernel = self.kernel;
        if !self.tanh {
            return vectorized(ctx, &|x, y| func::gelu_erf(kernel, x, y));
        }
        vectorized(ctx, &|x, y| {
            for (o, &v) in y.iter_mut().zip(x) {
                *o = v * (GELU_C * v * v + GELU_B);
            }
            let inner = y.to_vec();
            func::tanh(kernel, &inner, y)?;
            for (o, &v) in y.iter_mut().zip(x) {
                *o = 0.5 * v * (*o + 1.0);
            }
            Ok(())
        })
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// The kernel of Gelu, of the standard domain and of the original's own (`gelu.cc` registers both).
pub(crate) fn create_gelu(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let approximate = info.attr_string_or("approximate", b"none")?;
    let tanh = match approximate {
        b"none" => false,
        b"tanh" => true,
        other => {
            return Err(KernelError::Invalid(format!(
                "Unsupported approximation_algorithm: {}",
                String::from_utf8_lossy(other)
            )));
        }
    };
    Ok(Box::new(Gelu { tanh, kernel: crate::cpu::float_kernel(info) }))
}

/// The kernel of Clip before version 11, its bounds in attributes.
struct Clip6 {
    min: f32,
    max: f32,
}

impl OpKernel for Clip6 {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let (min, max) = (self.min, self.max);
        unary::<f32>(ctx, &|x| min_of(max_of(x, min), max))
    }
}

fn create_clip_6(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Clip6 {
        min: info.attr_float_or("min", f32::MIN)?,
        max: info.attr_float_or("max", f32::MAX)?,
    }))
}

/// Whether a shape is a scalar as the original takes it: no axis, or one axis of size 1.
fn is_scalar(tensor: &Tensor<'_>) -> bool {
    matches!(tensor.shape().dims(), [] | [1])
}

/// The kernel of Clip from version 11: its bounds in inputs 1 and 2, each optional, the type's lowest and largest
/// values without them.
struct Clip;

/// The bound in input `index`, or `default` without it.
fn bound<E: Num>(
    ctx: &KernelContext<'_>,
    index: usize,
    name: &str,
    default: E,
) -> Result<E, KernelError> {
    let Some(tensor) = ctx.input(index) else { return Ok(default) };
    if !is_scalar(tensor) {
        return Err(KernelError::Invalid(format!("{name} should be a scalar.")));
    }
    Ok(elements::<E>(tensor)?[0])
}

fn clip_typed<E: Num + Bounded>(ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let min = bound(ctx, 1, "min", E::LOWEST)?;
    let max = bound(ctx, 2, "max", E::HIGHEST)?;
    unary::<E>(ctx, &|x| min_of(max_of(x, min), max))
}

/// The lowest and largest values of a type.
trait Bounded {
    const LOWEST: Self;
    const HIGHEST: Self;
}

macro_rules! bounded {
    ($($ty:ty),*) => {$(
        impl Bounded for $ty {
            const LOWEST: $ty = <$ty>::MIN;
            const HIGHEST: $ty = <$ty>::MAX;
        }
    )*};
}
bounded!(f32, f64, i8, i16, i32, i64, u8, u16, u32, u64);

impl OpKernel for Clip {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => clip_typed::<f32>(ctx),
            DataType::F64 => clip_typed::<f64>(ctx),
            DataType::I8 => clip_typed::<i8>(ctx),
            DataType::U8 => clip_typed::<u8>(ctx),
            DataType::I32 => clip_typed::<i32>(ctx),
            DataType::U32 => clip_typed::<u32>(ctx),
            DataType::I64 => clip_typed::<i64>(ctx),
            DataType::U64 => clip_typed::<u64>(ctx),
            other => Err(KernelError::Invalid(format!("Clip of {other}"))),
        }
    }
}

fn create_clip(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Clip))
}

/// The kernel of Shrink: each element as a float, moved toward 0 by `bias` beyond `lambd` on either side and 0
/// within it, converted back to the input's type.
struct Shrink {
    bias: f32,
    lambd: f32,
}

impl Shrink {
    fn apply<E: Num>(&self, x: E) -> E {
        let v = x.to_f64() as f32;
        let y = if v < -self.lambd {
            v + self.bias
        } else if v > self.lambd {
            v - self.bias
        } else {
            0.0
        };
        E::from_f64(f64::from(y))
    }

    fn compute_typed<E: Num>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        unary::<E>(ctx, &|x| self.apply(x))
    }
}

impl OpKernel for Shrink {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => self.compute_typed::<f32>(ctx),
            DataType::F64 => self.compute_typed::<f64>(ctx),
            DataType::I8 => self.compute_typed::<i8>(ctx),
            DataType::I16 => self.compute_typed::<i16>(ctx),
            DataType::I32 => self.compute_typed::<i32>(ctx),
            DataType::I64 => self.compute_typed::<i64>(ctx),
            DataType::U8 => self.compute_typed::<u8>(ctx),
            DataType::U16 => self.compute_typed::<u16>(ctx),
            DataType::U32 => self.compute_typed::<u32>(ctx),
            DataType::U64 => self.compute_typed::<u64>(ctx),
            other => Err(KernelError::Invalid(format!("Shrink of {other}"))),
        }
    }
}

fn create_shrink(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Shrink {
        bias: info.attr_float_or("bias", 0.0)?,
        lambd: info.attr_float_or("lambd", 0.5)?,
    }))
}

const F32: &[DataType] = &[DataType::F32];
const FLOATS: &[DataType] = &[DataType::F32, DataType::F64];
const RELU_14: &[DataType] = &[DataType::F32, DataType::F64, DataType::I8, DataType::I32];
const CLIP_12: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I8,
    DataType::U8,
    DataType::I32,
    DataType::U32,
    DataType::I64,
    DataType::U64,
];
const NUMERIC: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I8,
    DataType::I16,
    DataType::I32,
    DataType::I64,
    DataType::U8,
    DataType::U16,
    DataType::U32,
    DataType::U64,
];

/// Registers `create` for `op` over each range of `ranges` with its types.
fn each(
    registry: &mut KernelRegistry,
    op: &'static str,
    ranges: &[(Range, &'static [DataType])],
    create: KernelCreateFn,
) -> Result<(), KernelRegistryError> {
    for &(range, types) in ranges {
        registry.register(def(op, range, &[(T, types)]), create)?;
    }
    Ok(())
}

/// Registers the kernels of the family in `registry`.
///
/// # Errors
///
/// [`KernelRegistryError::Conflict`] for a kernel already registered.
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let r = registry;
    let to_21: &[(Range, &[DataType])] = &[((6, Some(21)), F32), ((22, None), F32)];
    each(r, "Elu", to_21, create_elu)?;
    each(r, "HardSigmoid", to_21, create_hard_sigmoid)?;
    each(r, "Selu", to_21, create_selu)?;
    each(r, "LeakyRelu", &[((6, Some(15)), F32), ((16, None), F32)], create_leaky_relu)?;
    let relu: &[(Range, &[DataType])] =
        &[((6, Some(12)), FLOATS), ((13, Some(13)), FLOATS), ((14, None), RELU_14)];
    each(r, "Relu", relu, create_relu)?;
    each(r, "Sigmoid", &[((6, Some(12)), FLOATS), ((13, None), FLOATS)], create_sigmoid)?;
    let from_1: &[(Range, &[DataType])] = &[((1, Some(21)), F32), ((22, None), F32)];
    each(r, "Softplus", from_1, create_softplus)?;
    each(r, "Softsign", from_1, create_softsign)?;
    let thresholded: &[(Range, &[DataType])] =
        &[((1, Some(9)), F32), ((10, Some(21)), F32), ((22, None), F32)];
    each(r, "ThresholdedRelu", thresholded, create_thresholded_relu)?;
    each(r, "Celu", &[((12, None), F32)], create_celu)?;
    each(r, "Gelu", &[((20, None), F32)], create_gelu)?;
    each(r, "Clip", &[((6, Some(10)), F32)], create_clip_6)?;
    let clip: &[(Range, &[DataType])] =
        &[((11, Some(11)), F32), ((12, Some(12)), CLIP_12), ((13, None), CLIP_12)];
    each(r, "Clip", clip, create_clip)?;
    each(r, "Shrink", &[((9, None), NUMERIC)], create_shrink)?;
    softmax::register(r)
}

#[cfg(test)]
mod softmax_tests;
#[cfg(test)]
mod tests;
