// Origin: e131dc9e31717b6df3d38c2ef3c15a56d5fac2ebed95490e3f15c00fe3c03676
// Origin: 35670b19eeb3e1ede29b6b4e3519f4316df38725fcd466175314951a0df94332
// Origin: 5ba7412746725c126f14151e9bea4a15548fc1d12a3359944b8bd9f7ff4aa5f3
// Origin: a6ab9e60354031c211a6597de4d0692844b5e2421e272d145fa1e3f08a7a287b
// Origin: 9d1ff8feb3443a95cb507f71cd71f2622aa197624433a9552642cadd75c36bb9
// Origin: 21cfaba67e1ca24e38c93dd091f105a925c5541993fdc84516303932ee921f79
// Origin: 9171302e73cab386f782fcc3316315d91de21194b904cc095b3bb3dacd57c16b
// Origin: e8f2b8002cb56bf04417c6f29cd619bf6276534b5945b8b2134fffc7fbba51eb
// Origin: 1bf59c6788cd280916c1a658089958282fd6cb45d6d3d97ea5db06152558f5b7
//! The unary element-wise operators (026 T238, T230, FR-117), from the original's element-wise kernels, its Tanh
//! and its Round, Sign, IsNaN and IsInf kernels on the CPU: each output element is a function of the input element at
//! its place, and the output has the input's shape.
//!
//! The kernels are registered as the original registers them, by operator, version range and element type, in the
//! types of contracts/graph-runtime.md; the 16-bit floats stay out. The original computes them with Eigen's array
//! functions, which here are the functions of Rust's library on each element (D-237): absolute value, negation,
//! floor, ceiling, reciprocal, square root, natural logarithm, the trigonometric and hyperbolic functions, rounding to
//! the nearest even integer, the sign (0 for a zero or a NaN), the tests of NaN and infinity, logical and bitwise
//! negation. The absolute value and the negation of the least integer of a signed type give that integer, as the
//! original's two's complement arithmetic does. The float kernels of Exp, Erf and Tanh run the vectorized exponential,
//! error function and hyperbolic tangent of `teseladb-infer-math` with the fastest kernel of the CPU, as the original
//! runs those of its math library; their double kernels, Eigen's in the original, the functions of Rust's library.
//!
//! The work is split over the job's threads as each original kernel splits it ([`Split`]): the kernels of the
//! original's `ElementWiseRangedTransform` (Abs, Neg, Floor, Ceil, Reciprocal, Sqrt, Exp, Log and Tanh) by the cost of
//! their functor, Erf in its stretches of [`ELEMENTS_PER_TASK`] elements, and the rest, which the original computes
//! with Eigen in one call, on the calling thread.

use std::marker::PhantomData;

use teseladb_infer::exec::parallel::{
    TensorOpCost, try_batch_parallel_for_stretches, try_parallel_for_result,
};
use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::func::{self, FuncError};
use teseladb_infer_math::platform::FloatKernel;

/// Elements of one task of the original's Erf (`math/element_wise_ops.cc:2041`) and Gelu (`tensor/gelu.cc:59`).
pub const ELEMENTS_PER_TASK: usize = 4096;

/// How a kernel splits its element-wise work over the job's threads, as its original kernel does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Split {
    /// On the calling thread, in one call: the original computes with Eigen without its thread pool.
    None,
    /// The original's `TryParallelFor` over the elements with the cost of its functor, `{sizeof(T), sizeof(T),
    /// Cost()}` (`element_wise_ranged_transform.h:101`): the functor's cycles per element.
    Cost(f64),
    /// The original's tasks of a fixed number of elements handed to `TryBatchParallelFor` with 0 batches.
    Stretches(usize),
}

/// `f` over `x` into `y`, of the same length, split over the job's threads by `split`; `f` gets a stretch of `x` and
/// the same stretch of `y`. The first error of a stretch, in their order.
pub(crate) fn split_map<I: Element + Sync, O: Element + Send, E: Send>(
    parallel: &dyn Parallel,
    split: Split,
    x: &[I],
    y: &mut [O],
    f: &(dyn Fn(&[I], &mut [O]) -> Result<(), E> + Sync),
) -> Result<(), E> {
    match split {
        Split::None => f(x, y),
        Split::Cost(cycles) => {
            let cost = TensorOpCost {
                bytes_loaded: size_of::<I>() as f64,
                bytes_stored: size_of::<O>() as f64,
                compute_cycles: cycles,
            };
            try_parallel_for_result(parallel, y, 1, &cost, |range, out| f(&x[range], out))
        }
        Split::Stretches(stretch) => {
            try_batch_parallel_for_stretches(parallel, y, stretch, |first, out| {
                f(&x[first..first + out.len()], out)
            })
        }
    }
}

/// The name of the type constraint of the input and the output of most of the family.
const T: &str = "T";
/// The type constraint of the input of IsNaN and IsInf.
const T1: &str = "T1";
/// The type constraint of the output of IsNaN and IsInf.
const T2: &str = "T2";

/// An element-wise function of one input: the input element type, the output one and the function.
pub trait UnaryFn: 'static {
    /// Element type of the input.
    type In: Element + Sync;
    /// Element type of the output.
    type Out: Element + Send;
    /// How the work splits over the job's threads: none unless the original's kernel is a functor with a cost.
    const SPLIT: Split = Split::None;
    /// The output element of an input element.
    fn apply(x: Self::In) -> Self::Out;
}

/// The kernel of an element-wise function.
struct Unary<F>(PhantomData<fn() -> F>);

/// The elements of a tensor, read where they lie: an owned buffer or a weight over the bytes of the model file.
pub(crate) fn elements<'t, E: Element>(tensor: &'t Tensor<'_>) -> Result<&'t [E], KernelError> {
    Ok(tensor.as_slice::<E>()?)
}

/// Writes `f` of each element of `x` to `y`, split over the job's threads by `split`.
pub(crate) fn map<I: Element + Sync, O: Element + Send>(
    parallel: &dyn Parallel,
    split: Split,
    x: &[I],
    y: &mut [O],
    f: &(dyn Fn(I) -> O + Sync),
) {
    let done: Result<(), std::convert::Infallible> = split_map(parallel, split, x, y, &|x, y| {
        for (o, &v) in y.iter_mut().zip(x) {
            *o = f(v);
        }
        Ok(())
    });
    let Ok(()) = done;
}

/// Computes output 0, of the shape of input 0, element by element with `f`, split by `split`.
fn compute_with<I: Element + Sync, O: Element + Send>(
    ctx: &mut KernelContext<'_>,
    split: Split,
    f: fn(I) -> O,
) -> Result<(), KernelError> {
    let input = ctx.required_input(0)?;
    let parallel = ctx.parallel();
    let x = elements::<I>(input)?;
    let y = ctx.required_output(0, *input.shape())?;
    map(parallel, split, x, y.as_mut_slice::<O>()?, &f);
    Ok(())
}

impl<F: UnaryFn> OpKernel for Unary<F> {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        compute_with::<F::In, F::Out>(ctx, F::SPLIT, F::apply)
    }
}

/// Builds the kernel of `F`.
fn create<F: UnaryFn>(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Unary::<F>(PhantomData)))
}

/// A vectorized function of `teseladb-infer-math` from one buffer of `f32` into another of the same length.
type VectorFn = fn(FloatKernel, &[f32], &mut [f32]) -> Result<(), FuncError>;

/// The float kernel of Exp, Erf or Tanh: the vectorized function on the float kernel of the CPU the model is prepared
/// for, chosen when the kernel is built, split over the job's threads as the original's kernel splits it.
struct Vectorized {
    f: VectorFn,
    kernel: FloatKernel,
    split: Split,
}

fn func_error(e: FuncError) -> KernelError {
    KernelError::Invalid(e.to_string())
}

impl OpKernel for Vectorized {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let parallel = ctx.parallel();
        let x = elements::<f32>(input)?;
        let y = ctx.required_output(0, *input.shape())?;
        let y = y.as_mut_slice::<f32>()?;
        let (f, kernel) = (self.f, self.kernel);
        split_map(parallel, self.split, x, y, &|x, y| f(kernel, x, y)).map_err(func_error)
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// Builds the float kernel of `f` on the float kernel of the CPU of `info`, split by `split`.
fn create_vectorized(info: &KernelInfo<'_>, f: VectorFn, split: Split) -> Box<dyn OpKernel> {
    Box::new(Vectorized { f, kernel: crate::cpu::float_kernel(info), split })
}

/// The cycles per element of the original's functors (`math/element_wise_ops.h:35-196`,
/// `activation/activations.h:189`): Abs, Neg, Floor, Ceil, Reciprocal and Tanh 1, Sqrt and Exp 2, Log 15.
const CYCLES_OF_ONE: f64 = 1.0;
const CYCLES_OF_SQRT_AND_EXP: f64 = 2.0;
const CYCLES_OF_LOG: f64 = 15.0;

fn create_exp(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(create_vectorized(info, func::exp, Split::Cost(CYCLES_OF_SQRT_AND_EXP)))
}

fn create_erf(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(create_vectorized(info, func::erf, Split::Stretches(ELEMENTS_PER_TASK)))
}

fn create_tanh(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(create_vectorized(info, func::tanh, Split::Cost(CYCLES_OF_ONE)))
}

/// Declares an element-wise function per element type: `name<type> = |x| expression`, or
/// `name<type> @ cycles = |x| expression` for a kernel the original splits by the cost of its functor.
macro_rules! unary_fns {
    ($($name:ident<$in:ty => $out:ty> $(@ $cycles:ident)? =|$x:ident| $body:expr;)*) => {
        $(
            #[doc = concat!("`", stringify!($name), "` over `", stringify!($in), "`.")]
            pub struct $name;
            impl UnaryFn for $name {
                type In = $in;
                type Out = $out;
                $(const SPLIT: Split = Split::Cost($cycles);)?
                fn apply($x: $in) -> $out {
                    $body
                }
            }
        )*
    };
}

/// The floating-point element types of the family.
trait Float: Element + Sync + Send {
    const ZERO: Self;
    const ONE: Self;
    fn is_nan_(self) -> bool;
    fn is_infinite_(self) -> bool;
    fn is_positive_infinity(self) -> bool;
    fn is_negative_infinity(self) -> bool;
    fn less(self, other: Self) -> bool;
    fn neg_(self) -> Self;
}

macro_rules! float {
    ($ty:ty) => {
        impl Float for $ty {
            const ZERO: $ty = 0.0;
            const ONE: $ty = 1.0;
            fn is_nan_(self) -> bool {
                self.is_nan()
            }
            fn is_infinite_(self) -> bool {
                self.is_infinite()
            }
            fn is_positive_infinity(self) -> bool {
                self == <$ty>::INFINITY
            }
            fn is_negative_infinity(self) -> bool {
                self == <$ty>::NEG_INFINITY
            }
            fn less(self, other: $ty) -> bool {
                self < other
            }
            fn neg_(self) -> $ty {
                -self
            }
        }
    };
}
float!(f32);
float!(f64);

/// The sign of a float as Eigen's `cwiseSign` gives it: 1, -1, or 0 for a zero or a NaN.
fn float_sign<E: Float>(x: E) -> E {
    if E::ZERO.less(x) {
        E::ONE
    } else if x.less(E::ZERO) {
        E::ONE.neg_()
    } else {
        E::ZERO
    }
}

unary_fns! {
    AbsF32<f32 => f32> @ CYCLES_OF_ONE = |x| x.abs();
    AbsF64<f64 => f64> @ CYCLES_OF_ONE = |x| x.abs();
    AbsI8<i8 => i8> @ CYCLES_OF_ONE = |x| x.wrapping_abs();
    AbsI16<i16 => i16> @ CYCLES_OF_ONE = |x| x.wrapping_abs();
    AbsI32<i32 => i32> @ CYCLES_OF_ONE = |x| x.wrapping_abs();
    AbsI64<i64 => i64> @ CYCLES_OF_ONE = |x| x.wrapping_abs();
    AbsU8<u8 => u8> @ CYCLES_OF_ONE = |x| x;
    AbsU16<u16 => u16> @ CYCLES_OF_ONE = |x| x;
    AbsU32<u32 => u32> @ CYCLES_OF_ONE = |x| x;
    AbsU64<u64 => u64> @ CYCLES_OF_ONE = |x| x;
    NegF32<f32 => f32> @ CYCLES_OF_ONE = |x| -x;
    NegF64<f64 => f64> @ CYCLES_OF_ONE = |x| -x;
    NegI8<i8 => i8> @ CYCLES_OF_ONE = |x| x.wrapping_neg();
    NegI16<i16 => i16> @ CYCLES_OF_ONE = |x| x.wrapping_neg();
    NegI32<i32 => i32> @ CYCLES_OF_ONE = |x| x.wrapping_neg();
    NegI64<i64 => i64> @ CYCLES_OF_ONE = |x| x.wrapping_neg();
    FloorF32<f32 => f32> @ CYCLES_OF_ONE = |x| x.floor();
    FloorF64<f64 => f64> @ CYCLES_OF_ONE = |x| x.floor();
    CeilF32<f32 => f32> @ CYCLES_OF_ONE = |x| x.ceil();
    CeilF64<f64 => f64> @ CYCLES_OF_ONE = |x| x.ceil();
    ReciprocalF32<f32 => f32> @ CYCLES_OF_ONE = |x| 1.0 / x;
    ReciprocalF64<f64 => f64> @ CYCLES_OF_ONE = |x| 1.0 / x;
    SqrtF32<f32 => f32> @ CYCLES_OF_SQRT_AND_EXP = |x| x.sqrt();
    SqrtF64<f64 => f64> @ CYCLES_OF_SQRT_AND_EXP = |x| x.sqrt();
    LogF32<f32 => f32> @ CYCLES_OF_LOG = |x| x.ln();
    LogF64<f64 => f64> @ CYCLES_OF_LOG = |x| x.ln();
    NotBool<bool => bool> = |x| !x;
    BitwiseNotI8<i8 => i8> = |x| !x;
    BitwiseNotI16<i16 => i16> = |x| !x;
    BitwiseNotI32<i32 => i32> = |x| !x;
    BitwiseNotI64<i64 => i64> = |x| !x;
    BitwiseNotU8<u8 => u8> = |x| !x;
    BitwiseNotU16<u16 => u16> = |x| !x;
    BitwiseNotU32<u32 => u32> = |x| !x;
    BitwiseNotU64<u64 => u64> = |x| !x;
    SinF32<f32 => f32> = |x| x.sin();
    SinF64<f64 => f64> = |x| x.sin();
    CosF32<f32 => f32> = |x| x.cos();
    CosF64<f64 => f64> = |x| x.cos();
    TanF32<f32 => f32> = |x| x.tan();
    AsinF32<f32 => f32> = |x| x.asin();
    AcosF32<f32 => f32> = |x| x.acos();
    AtanF32<f32 => f32> = |x| x.atan();
    SinhF32<f32 => f32> = |x| x.sinh();
    CoshF32<f32 => f32> = |x| x.cosh();
    AsinhF32<f32 => f32> = |x| x.asinh();
    AcoshF32<f32 => f32> = |x| x.acosh();
    AtanhF32<f32 => f32> = |x| x.atanh();
    RoundF32<f32 => f32> = |x| x.round_ties_even();
    RoundF64<f64 => f64> = |x| x.round_ties_even();
    IsNaNF32<f32 => bool> = |x| x.is_nan_();
    IsNaNF64<f64 => bool> = |x| x.is_nan_();
    ExpF64<f64 => f64> @ CYCLES_OF_SQRT_AND_EXP = |x| x.exp();
    TanhF64<f64 => f64> @ CYCLES_OF_ONE = |x| x.tanh();
}

/// The kernel of Sign: one kernel for every numeric type, as the original's, which dispatches on the input's type.
struct Sign;

impl OpKernel for Sign {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(0)?.dtype();
        match dtype {
            DataType::F32 => compute_with::<f32, f32>(ctx, Split::None, float_sign),
            DataType::F64 => compute_with::<f64, f64>(ctx, Split::None, float_sign),
            DataType::I8 => compute_with::<i8, i8>(ctx, Split::None, i8::signum),
            DataType::I16 => compute_with::<i16, i16>(ctx, Split::None, i16::signum),
            DataType::I32 => compute_with::<i32, i32>(ctx, Split::None, i32::signum),
            DataType::I64 => compute_with::<i64, i64>(ctx, Split::None, i64::signum),
            DataType::U8 => compute_with::<u8, u8>(ctx, Split::None, |x| u8::from(x > 0)),
            DataType::U16 => compute_with::<u16, u16>(ctx, Split::None, |x| u16::from(x > 0)),
            DataType::U32 => compute_with::<u32, u32>(ctx, Split::None, |x| u32::from(x > 0)),
            DataType::U64 => compute_with::<u64, u64>(ctx, Split::None, |x| u64::from(x > 0)),
            DataType::Bool => Err(KernelError::Invalid(format!("Sign of {dtype}"))),
        }
    }
}

fn create_sign(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Sign))
}

/// The kernel of IsInf: which infinities it detects, from its attributes `detect_positive` and `detect_negative`
/// (1 by default).
struct IsInf {
    positive: bool,
    negative: bool,
}

impl IsInf {
    fn test<E: Float>(&self) -> fn(E) -> bool {
        match (self.positive, self.negative) {
            (true, true) => E::is_infinite_,
            (true, false) => E::is_positive_infinity,
            (false, true) => E::is_negative_infinity,
            (false, false) => |_| false,
        }
    }
}

impl OpKernel for IsInf {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(0)?.dtype();
        match dtype {
            DataType::F32 => compute_with::<f32, bool>(ctx, Split::None, self.test()),
            DataType::F64 => compute_with::<f64, bool>(ctx, Split::None, self.test()),
            other => Err(KernelError::Invalid(format!("IsInf of {other}"))),
        }
    }
}

fn create_is_inf(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(IsInf {
        positive: info.attr_int_or("detect_positive", 1)? != 0,
        negative: info.attr_int_or("detect_negative", 1)? != 0,
    }))
}

/// A version range as the original registers it: closed, or open at its end (`None`).
pub(crate) type Range = (i64, Option<i64>);

/// The definition of a kernel of `op` for `range`, with `constraints`.
pub(crate) fn def(
    op: &'static str,
    range: Range,
    constraints: &[(&'static str, &[DataType])],
) -> KernelDef {
    let builder = KernelDef::builder(op);
    let builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    constraints.iter().fold(builder, |b, (name, types)| b.type_constraint(name, types)).build()
}

/// Registers `F` for each range of `ranges`, its type constraint `T` the input type of `F`.
fn typed<F: UnaryFn>(
    registry: &mut KernelRegistry,
    op: &'static str,
    ranges: &[Range],
) -> Result<(), KernelRegistryError> {
    for &range in ranges {
        registry.register(def(op, range, &[(T, &[F::In::DATA_TYPE])]), create::<F>)?;
    }
    Ok(())
}

/// Registers `F` for each range of `ranges` with input constraint `T1` and output constraint `T2`, as IsNaN.
fn typed_t1_t2<F: UnaryFn>(
    registry: &mut KernelRegistry,
    op: &'static str,
    ranges: &[Range],
) -> Result<(), KernelRegistryError> {
    for &range in ranges {
        let constraints: [(&'static str, &[DataType]); 2] =
            [(T1, &[F::In::DATA_TYPE]), (T2, &[F::Out::DATA_TYPE])];
        registry.register(def(op, range, &constraints), create::<F>)?;
    }
    Ok(())
}

const V6_12_AND_13: &[Range] = &[(6, Some(12)), (13, None)];
const V7_21_AND_22: &[Range] = &[(7, Some(21)), (22, None)];
const V9_21_AND_22: &[Range] = &[(9, Some(21)), (22, None)];
const V9_12_13_19_AND_20: &[Range] = &[(9, Some(12)), (13, Some(19)), (20, None)];
const V9_12_AND_13: &[Range] = &[(9, Some(12)), (13, None)];
const V10_19_AND_20: &[Range] = &[(10, Some(19)), (20, None)];
const V11_21_AND_22: &[Range] = &[(11, Some(21)), (22, None)];
const V1: &[Range] = &[(1, None)];
const V18: &[Range] = &[(18, None)];

/// The numeric types of contracts/graph-runtime.md, the types of the original's Sign in this executor.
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

/// Registers the kernels of the family in `registry`.
///
/// # Errors
///
/// [`KernelRegistryError::Conflict`] for a kernel already registered.
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let r = registry;
    typed::<AbsF32>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsF64>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsI8>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsI16>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsI32>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsI64>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsU8>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsU16>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsU32>(r, "Abs", V6_12_AND_13)?;
    typed::<AbsU64>(r, "Abs", V6_12_AND_13)?;
    typed::<NegF32>(r, "Neg", V6_12_AND_13)?;
    typed::<NegF64>(r, "Neg", V6_12_AND_13)?;
    typed::<NegI8>(r, "Neg", V6_12_AND_13)?;
    typed::<NegI16>(r, "Neg", V6_12_AND_13)?;
    typed::<NegI32>(r, "Neg", V6_12_AND_13)?;
    typed::<NegI64>(r, "Neg", V6_12_AND_13)?;
    typed::<FloorF32>(r, "Floor", V6_12_AND_13)?;
    typed::<FloorF64>(r, "Floor", V6_12_AND_13)?;
    typed::<CeilF32>(r, "Ceil", V6_12_AND_13)?;
    typed::<CeilF64>(r, "Ceil", V6_12_AND_13)?;
    typed::<ReciprocalF32>(r, "Reciprocal", V6_12_AND_13)?;
    typed::<ReciprocalF64>(r, "Reciprocal", V6_12_AND_13)?;
    typed::<SqrtF32>(r, "Sqrt", V6_12_AND_13)?;
    typed::<SqrtF64>(r, "Sqrt", V6_12_AND_13)?;
    typed::<LogF32>(r, "Log", V6_12_AND_13)?;
    typed::<LogF64>(r, "Log", V6_12_AND_13)?;
    typed::<NotBool>(r, "Not", V1)?;
    typed::<BitwiseNotI8>(r, "BitwiseNot", V18)?;
    typed::<BitwiseNotI16>(r, "BitwiseNot", V18)?;
    typed::<BitwiseNotI32>(r, "BitwiseNot", V18)?;
    typed::<BitwiseNotI64>(r, "BitwiseNot", V18)?;
    typed::<BitwiseNotU8>(r, "BitwiseNot", V18)?;
    typed::<BitwiseNotU16>(r, "BitwiseNot", V18)?;
    typed::<BitwiseNotU32>(r, "BitwiseNot", V18)?;
    typed::<BitwiseNotU64>(r, "BitwiseNot", V18)?;
    typed::<SinF32>(r, "Sin", V7_21_AND_22)?;
    typed::<SinF64>(r, "Sin", V7_21_AND_22)?;
    typed::<CosF32>(r, "Cos", V7_21_AND_22)?;
    typed::<CosF64>(r, "Cos", V7_21_AND_22)?;
    typed::<TanF32>(r, "Tan", V7_21_AND_22)?;
    typed::<AsinF32>(r, "Asin", V7_21_AND_22)?;
    typed::<AcosF32>(r, "Acos", V7_21_AND_22)?;
    typed::<AtanF32>(r, "Atan", V7_21_AND_22)?;
    typed::<SinhF32>(r, "Sinh", V9_21_AND_22)?;
    typed::<CoshF32>(r, "Cosh", V9_21_AND_22)?;
    typed::<AsinhF32>(r, "Asinh", V9_21_AND_22)?;
    typed::<AcoshF32>(r, "Acosh", V9_21_AND_22)?;
    typed::<AtanhF32>(r, "Atanh", V9_21_AND_22)?;
    typed::<RoundF32>(r, "Round", V11_21_AND_22)?;
    typed::<RoundF64>(r, "Round", V11_21_AND_22)?;
    typed_t1_t2::<IsNaNF32>(r, "IsNaN", V9_12_13_19_AND_20)?;
    typed_t1_t2::<IsNaNF64>(r, "IsNaN", V9_12_13_19_AND_20)?;
    for &range in V9_12_AND_13 {
        r.register(def("Sign", range, &[(T, NUMERIC)]), create_sign)?;
    }
    let floats: &[DataType] = &[DataType::F32, DataType::F64];
    for &range in V10_19_AND_20 {
        r.register(def("IsInf", range, &[(T1, floats), (T2, &[DataType::Bool])]), create_is_inf)?;
    }
    let f32_only: &[DataType] = &[DataType::F32];
    for &range in V6_12_AND_13 {
        r.register(def("Exp", range, &[(T, f32_only)]), create_exp)?;
        r.register(def("Tanh", range, &[(T, f32_only)]), create_tanh)?;
    }
    for &range in V9_12_AND_13 {
        r.register(def("Erf", range, &[(T, f32_only)]), create_erf)?;
    }
    typed::<ExpF64>(r, "Exp", V6_12_AND_13)?;
    typed::<TanhF64>(r, "Tanh", V6_12_AND_13)?;
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
