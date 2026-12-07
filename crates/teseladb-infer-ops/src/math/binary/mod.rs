// Origin: e131dc9e31717b6df3d38c2ef3c15a56d5fac2ebed95490e3f15c00fe3c03676
// Origin: 35670b19eeb3e1ede29b6b4e3519f4316df38725fcd466175314951a0df94332
// Origin: 1f34fc25892f558d36b43309548849bcd616f03a1461a6de4f9bce9f40aeae2d
//! The element-wise operators of two and of several inputs, with broadcasting (026 T240, FR-117), from the
//! original's element-wise kernels and its Where on the CPU: Add, Sub, Mul, Div, Mod, Pow, the comparisons, the
//! logical and bitwise operators, BitShift and PRelu of two inputs; Sum, Mean, Min and Max of one or more; Where of
//! three. The output has the broadcast shape of the inputs ([`broadcast`]); the versions before 8 of Sum, Mean, Min and
//! Max take inputs of one shape only, as the original's.
//!
//! The kernels are registered as the original registers them, by operator, version range and element type, in the
//! types of contracts/graph-runtime.md; those of 16-bit floats and of strings stay out. The arithmetic of each type is
//! the original's ([`num`]); an integer division or modulus by 0 fails, as the original checks the divisor first.
//!
//! The work is split over the job's threads as the original's kernel splits it: the operators of two inputs it
//! broadcasts with `UntypedBroadcastTwo(context, funcs, 1.0)` (Add, Sub, Mul, Div, Pow, the comparisons, And, Or,
//! Xor, the bitwise operators, BitShift, PRelu, and Max of two inputs from version 8; `math/element_wise_ops.cc`)
//! by [`broadcast::Split::of_two`] with a cost of 1 cycle per element, and the rest (Mod, Where, Sum, Mean and Min,
//! Max of one or of three or more inputs, and the versions before 8) on the calling thread, as the original
//! broadcasts them without its thread pool.

pub(crate) mod broadcast;
pub(crate) mod num;

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use self::broadcast::{Layout, Split};
use self::num::{Num, pow};
use crate::math::unary::{Range, def, elements};

/// The name of the type constraint of the inputs.
const T: &str = "T";
/// The name of the second type constraint: the output of a comparison, or the exponent of Pow.
const T1: &str = "T1";

fn unsupported(op: &str, dtype: DataType) -> KernelError {
    KernelError::Invalid(format!("{op} of {dtype}"))
}

/// Runs `body` with `$t` the Rust type of the numeric element type `$dtype`, or fails for another type.
macro_rules! numeric {
    ($op:expr, $dtype:expr, |$t:ident| $body:expr) => {
        match $dtype {
            DataType::F32 => {
                type $t = f32;
                $body
            }
            DataType::F64 => {
                type $t = f64;
                $body
            }
            DataType::I8 => {
                type $t = i8;
                $body
            }
            DataType::I16 => {
                type $t = i16;
                $body
            }
            DataType::I32 => {
                type $t = i32;
                $body
            }
            DataType::I64 => {
                type $t = i64;
                $body
            }
            DataType::U8 => {
                type $t = u8;
                $body
            }
            DataType::U16 => {
                type $t = u16;
                $body
            }
            DataType::U32 => {
                type $t = u32;
                $body
            }
            DataType::U64 => {
                type $t = u64;
                $body
            }
            other => Err(unsupported($op, other)),
        }
    };
}

/// The inputs of the node, every one of them required.
fn inputs<'a>(ctx: &KernelContext<'a>) -> Result<Vec<&'a Tensor<'a>>, KernelError> {
    (0..ctx.input_count()).map(|i| ctx.required_input(i)).collect()
}

/// The cycles per element of the original's `UntypedBroadcastTwo` for the operators it splits.
const UNIT_COST: f64 = 1.0;

/// Output 0 of the broadcast of inputs 0 and 1, each element `f` of theirs; split over the job's threads by `unit_cost`
/// cycles per element as the original's `UntypedBroadcastTwo`, or on the calling thread without it.
fn binary<A: Element + Sync, B: Element + Sync, O: Element + Send>(
    ctx: &mut KernelContext<'_>,
    unit_cost: Option<f64>,
    f: &(dyn Fn(A, B) -> O + Sync),
) -> Result<(), KernelError> {
    let (a, b) = (ctx.required_input(0)?, ctx.required_input(1)?);
    let layout = Layout::new(&[*a.shape(), *b.shape()])?;
    let sizes = (size_of::<A>(), size_of::<B>(), size_of::<O>());
    let split =
        unit_cost.map(|cost| Split::of_two(a.shape().dims(), b.shape().dims(), sizes, cost));
    let (x, y) = (elements::<A>(a)?, elements::<B>(b)?);
    let parallel = ctx.parallel();
    let out = ctx.required_output(0, layout.shape())?.as_mut_slice::<O>()?;
    layout.fill(parallel, split.as_ref(), out, &|o: &[usize]| f(x[o[0]], y[o[1]]));
    Ok(())
}

/// Fails with `reason` when an element of `divisor` is 0, for an integer type.
fn check_zero<T: Num>(divisor: &Tensor<'_>, reason: &str) -> Result<(), KernelError> {
    if T::FLOAT {
        return Ok(());
    }
    if elements::<T>(divisor)?.iter().any(|v| v.is_zero()) {
        return Err(KernelError::Invalid(reason.to_string()));
    }
    Ok(())
}

/// Fails with `reason` when an element of input 1 is 0: the original's check of an integer divisor at each run, which
/// it skips when the kernel checked the constant divisor once at its creation (`validated`).
fn check_divisor<T: Num>(
    ctx: &KernelContext<'_>,
    reason: &str,
    validated: bool,
) -> Result<(), KernelError> {
    if validated {
        return Ok(());
    }
    check_zero::<T>(ctx.required_input(1)?, reason)
}

/// The original's check of a constant divisor when it builds the kernel (`TryGetConstantInput(1)` in the
/// constructors of Div and Mod): a 0 of an integer type fails the creation; `true` when the divisor is a constant and
/// passed, so the runs do not check it again.
fn validate_constant_divisor(info: &KernelInfo<'_>, reason: &str) -> Result<bool, KernelError> {
    let Some(divisor) = info.try_get_constant_input(1) else { return Ok(false) };
    numeric!(info.node().op_type.as_str(), divisor.dtype(), |E| check_zero::<E>(divisor, reason))?;
    Ok(true)
}

/// The arithmetic operators of two inputs; Div knows whether its divisor is a constant checked at its creation.
#[derive(Clone, Copy)]
enum Arith {
    Add,
    Sub,
    Mul,
    Div { divisor_is_validated_constant: bool },
}

impl Arith {
    fn compute_typed<T: Num>(self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let f: fn(T, T) -> T = match self {
            Arith::Add => T::add,
            Arith::Sub => T::sub,
            Arith::Mul => T::mul,
            Arith::Div { divisor_is_validated_constant } => {
                check_divisor::<T>(ctx, "Integer division by zero", divisor_is_validated_constant)?;
                T::div
            }
        };
        binary::<T, T, T>(ctx, Some(UNIT_COST), &f)
    }
}

impl OpKernel for Arith {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(0)?.dtype();
        numeric!(ctx.op_type(), dtype, |E| self.compute_typed::<E>(ctx))
    }
}

/// The kernel of Mod: with `fmod` the remainder truncated toward 0, otherwise the integer modulus.
struct Mod {
    fmod: bool,
    /// Whether the divisor is a constant checked at the creation.
    divisor_is_validated_constant: bool,
}

impl Mod {
    fn compute_typed<T: Num>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        check_divisor::<T>(ctx, "Integer modulo by zero", self.divisor_is_validated_constant)?;
        if T::FLOAT && !self.fmod {
            return Err(KernelError::Invalid(
                "fmod attribute must be true for floating point types".to_string(),
            ));
        }
        let f: fn(T, T) -> T = if self.fmod { T::fmod } else { T::modulus };
        // `math/element_wise_ops.cc:2158-2242`: `UntypedBroadcastTwo` without a cost, on the calling thread.
        binary::<T, T, T>(ctx, None, &f)
    }
}

impl OpKernel for Mod {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(0)?.dtype();
        numeric!("Mod", dtype, |E| self.compute_typed::<E>(ctx))
    }
}

fn create_mod(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let fmod = info.attr_int_or("fmod", 0)?;
    if fmod != 0 && fmod != 1 {
        return Err(KernelError::Invalid("fmod must have value either 0 or 1".to_string()));
    }
    let divisor_is_validated_constant = validate_constant_divisor(info, "Integer modulo by zero")?;
    Ok(Box::new(Mod { fmod: fmod == 1, divisor_is_validated_constant }))
}

fn create_div(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let divisor_is_validated_constant =
        validate_constant_divisor(info, "Integer division by zero")?;
    Ok(Box::new(Arith::Div { divisor_is_validated_constant }))
}

/// The kernel of Pow: the base's type for the output, the exponent of its own type.
struct Pow;

/// Pow of base `B` by exponent `E`. An exponent of one element that is 2 or 3 multiplies the base by itself in its
/// own type, as the original does for a base of more than one element.
fn pow_typed<B: Num, E: Num>(ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (base, exponent) = (ctx.required_input(0)?, ctx.required_input(1)?);
    let y = elements::<E>(exponent)?;
    if y.len() == 1 && base.shape().size().is_ok_and(|n| n != 1) {
        let e = y[0].to_f64();
        if e == 2.0 {
            return binary::<B, E, B>(ctx, Some(UNIT_COST), &|x: B, _| x.mul(x));
        }
        if e == 3.0 {
            return binary::<B, E, B>(ctx, Some(UNIT_COST), &|x: B, _| x.mul(x).mul(x));
        }
    }
    binary::<B, E, B>(ctx, Some(UNIT_COST), &pow::<B, E>)
}

fn pow_base<B: Num>(ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    match ctx.required_input(1)?.dtype() {
        DataType::I32 => pow_typed::<B, i32>(ctx),
        DataType::I64 => pow_typed::<B, i64>(ctx),
        DataType::F32 => pow_typed::<B, f32>(ctx),
        DataType::F64 => pow_typed::<B, f64>(ctx),
        other => Err(KernelError::Invalid(format!("Unsupported Y type: {other}"))),
    }
}

impl OpKernel for Pow {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::I32 => pow_base::<i32>(ctx),
            DataType::I64 => pow_base::<i64>(ctx),
            DataType::F32 => pow_base::<f32>(ctx),
            DataType::F64 => pow_base::<f64>(ctx),
            other => Err(KernelError::Invalid(format!("Unsupported X type: {other}"))),
        }
    }
}

/// The operators of one or more inputs.
#[derive(Clone, Copy)]
enum Variadic {
    Sum,
    Mean,
    Min,
    Max,
}

/// The kernel of a variadic operator; `same_shape` for the versions before 8, which do not broadcast.
struct VariadicKernel {
    op: Variadic,
    same_shape: bool,
}

impl VariadicKernel {
    fn compute_typed<T: Num>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let inputs = inputs(ctx)?;
        let shapes: Vec<_> = inputs.iter().map(|t| *t.shape()).collect();
        if self.same_shape && shapes.iter().any(|s| *s != shapes[0]) {
            return Err(KernelError::Invalid("All inputs must have the same shape".to_string()));
        }
        let layout = Layout::new(&shapes)?;
        let data = inputs.iter().map(|t| elements::<T>(t)).collect::<Result<Vec<_>, _>>()?;
        let f: fn(T, T) -> T = match self.op {
            Variadic::Sum | Variadic::Mean => T::add,
            Variadic::Min => T::min_nan,
            Variadic::Max => T::max_nan,
        };
        let weight = T::from_f64(1.0 / data.len() as f64);
        let mean = matches!(self.op, Variadic::Mean);
        // `math/element_wise_ops.cc:1057-1061`: Max of two inputs from version 8 is `UntypedBroadcastTwo` with a cost;
        // the rest is `UntypedBroadcastVariadic`, on the calling thread (`element_wise_ops.cc:2403-2443`).
        let split = (matches!(self.op, Variadic::Max) && !self.same_shape && shapes.len() == 2)
            .then(|| {
                let size = size_of::<T>();
                Split::of_two(shapes[0].dims(), shapes[1].dims(), (size, size, size), UNIT_COST)
            });
        let parallel = ctx.parallel();
        let out = ctx.required_output(0, layout.shape())?.as_mut_slice::<T>()?;
        layout.fill(parallel, split.as_ref(), out, &|o: &[usize]| {
            let sum = data.iter().zip(o).skip(1).fold(data[0][o[0]], |acc, (d, &i)| f(acc, d[i]));
            if mean { sum.mul(weight) } else { sum }
        });
        Ok(())
    }
}

impl OpKernel for VariadicKernel {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(0)?.dtype();
        numeric!(ctx.op_type(), dtype, |E| self.compute_typed::<E>(ctx))
    }
}

/// The comparisons, of two inputs of one type into booleans.
#[derive(Clone, Copy)]
enum Compare {
    Equal,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

impl Compare {
    fn compute_typed<T: Element + PartialOrd + Sync>(
        self,
        ctx: &mut KernelContext<'_>,
    ) -> Result<(), KernelError> {
        let f: fn(T, T) -> bool = match self {
            Compare::Equal => |a, b| a == b,
            Compare::Less => |a, b| a < b,
            Compare::LessOrEqual => |a, b| a <= b,
            Compare::Greater => |a, b| a > b,
            Compare::GreaterOrEqual => |a, b| a >= b,
        };
        binary::<T, T, bool>(ctx, Some(UNIT_COST), &f)
    }
}

impl OpKernel for Compare {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(0)?.dtype();
        if dtype == DataType::Bool {
            return self.compute_typed::<bool>(ctx);
        }
        numeric!(ctx.op_type(), dtype, |E| self.compute_typed::<E>(ctx))
    }
}

/// And, Or and Xor of booleans.
#[derive(Clone, Copy)]
enum Logical {
    And,
    Or,
    Xor,
}

impl OpKernel for Logical {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let f: fn(bool, bool) -> bool = match self {
            Logical::And => |a, b| a && b,
            Logical::Or => |a, b| a || b,
            Logical::Xor => |a, b| a != b,
        };
        binary::<bool, bool, bool>(ctx, Some(UNIT_COST), &f)
    }
}

/// BitwiseAnd, BitwiseOr and BitwiseXor of integers.
#[derive(Clone, Copy)]
enum Bitwise {
    And,
    Or,
    Xor,
}

/// An integer element type of the bitwise operators and of BitShift.
trait Bits: Num + std::ops::BitAnd<Output = Self> + std::ops::BitOr<Output = Self> {
    /// `self ^ other`.
    fn xor(self, other: Self) -> Self;
    /// `self` shifted left by `by`, 0 for a shift of the type's width or more.
    fn shift_left(self, by: Self) -> Self;
    /// `self` shifted right by `by`, 0 for a shift of the type's width or more.
    fn shift_right(self, by: Self) -> Self;
}

macro_rules! bits {
    ($($ty:ty),*) => {$(
        impl Bits for $ty {
            fn xor(self, other: $ty) -> $ty {
                self ^ other
            }
            fn shift_left(self, by: $ty) -> $ty {
                u32::try_from(by).ok().and_then(|by| self.checked_shl(by)).unwrap_or(0)
            }
            fn shift_right(self, by: $ty) -> $ty {
                u32::try_from(by).ok().and_then(|by| self.checked_shr(by)).unwrap_or(0)
            }
        }
    )*};
}
bits!(i8, i16, i32, i64, u8, u16, u32, u64);

impl Bitwise {
    fn compute_typed<T: Bits>(self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let f: fn(T, T) -> T = match self {
            Bitwise::And => |a, b| a & b,
            Bitwise::Or => |a, b| a | b,
            Bitwise::Xor => T::xor,
        };
        binary::<T, T, T>(ctx, Some(UNIT_COST), &f)
    }
}

/// Runs `body` with `$t` the Rust type of the integer element type `$dtype`, or fails for another type.
macro_rules! integer {
    ($op:expr, $dtype:expr, |$t:ident| $body:expr) => {
        match $dtype {
            DataType::I8 => {
                type $t = i8;
                $body
            }
            DataType::I16 => {
                type $t = i16;
                $body
            }
            DataType::I32 => {
                type $t = i32;
                $body
            }
            DataType::I64 => {
                type $t = i64;
                $body
            }
            DataType::U8 => {
                type $t = u8;
                $body
            }
            DataType::U16 => {
                type $t = u16;
                $body
            }
            DataType::U32 => {
                type $t = u32;
                $body
            }
            DataType::U64 => {
                type $t = u64;
                $body
            }
            other => Err(unsupported($op, other)),
        }
    };
}

impl OpKernel for Bitwise {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(0)?.dtype();
        integer!(ctx.op_type(), dtype, |E| self.compute_typed::<E>(ctx))
    }
}

/// The kernel of BitShift, to the left or to the right.
struct BitShift {
    left: bool,
}

impl BitShift {
    fn compute_typed<T: Bits>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let f: fn(T, T) -> T = if self.left { T::shift_left } else { T::shift_right };
        binary::<T, T, T>(ctx, Some(UNIT_COST), &f)
    }
}

impl OpKernel for BitShift {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(0)?.dtype();
        integer!("BitShift", dtype, |E| self.compute_typed::<E>(ctx))
    }
}

fn create_bit_shift(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let direction = info.attr_string("direction")?;
    let left = match direction {
        b"LEFT" => true,
        b"RIGHT" => false,
        other => {
            return Err(KernelError::Invalid(format!(
                "Invalid direction value of '{}'. Valid values are 'LEFT' or 'RIGHT'.",
                String::from_utf8_lossy(other)
            )));
        }
    };
    Ok(Box::new(BitShift { left }))
}

/// The kernel of Where: the element of input 1 where the condition holds, of input 2 where it does not.
struct Where;

fn where_typed<T: Element + Sync + Send>(ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (c, a, b) = (ctx.required_input(0)?, ctx.required_input(1)?, ctx.required_input(2)?);
    let layout = Layout::new(&[*c.shape(), *a.shape(), *b.shape()])?;
    let (cond, x, y) = (elements::<bool>(c)?, elements::<T>(a)?, elements::<T>(b)?);
    let parallel = ctx.parallel();
    let out = ctx.required_output(0, layout.shape())?.as_mut_slice::<T>()?;
    // `tensor/where_op.cc:217-247` broadcasts without the thread pool: on the calling thread.
    layout.fill(parallel, None, out, &|o: &[usize]| if cond[o[0]] { x[o[1]] } else { y[o[2]] });
    Ok(())
}

impl OpKernel for Where {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dtype = ctx.required_input(1)?.dtype();
        numeric!("Where", dtype, |E| where_typed::<E>(ctx))
    }
}

/// The kernel of PRelu over floats: the input where it is 0 or more, its product by the slope elsewhere.
struct PRelu;

impl OpKernel for PRelu {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        binary::<f32, f32, f32>(ctx, Some(UNIT_COST), &|x: f32, slope: f32| {
            if x >= 0.0 { x } else { x * slope }
        })
    }
}

/// Declares the builders of the kernels that read no attribute: `name => kernel;`.
macro_rules! builders {
    ($($name:ident => $kernel:expr;)*) => {$(
        fn $name(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
            Ok(Box::new($kernel))
        }
    )*};
}

builders! {
    create_add => Arith::Add;
    create_sub => Arith::Sub;
    create_mul => Arith::Mul;
    create_pow => Pow;
    create_sum_6 => VariadicKernel { op: Variadic::Sum, same_shape: true };
    create_sum => VariadicKernel { op: Variadic::Sum, same_shape: false };
    create_mean_6 => VariadicKernel { op: Variadic::Mean, same_shape: true };
    create_mean => VariadicKernel { op: Variadic::Mean, same_shape: false };
    create_min_6 => VariadicKernel { op: Variadic::Min, same_shape: true };
    create_min => VariadicKernel { op: Variadic::Min, same_shape: false };
    create_max_6 => VariadicKernel { op: Variadic::Max, same_shape: true };
    create_max => VariadicKernel { op: Variadic::Max, same_shape: false };
    create_equal => Compare::Equal;
    create_less => Compare::Less;
    create_less_or_equal => Compare::LessOrEqual;
    create_greater => Compare::Greater;
    create_greater_or_equal => Compare::GreaterOrEqual;
    create_and => Logical::And;
    create_or => Logical::Or;
    create_xor => Logical::Xor;
    create_bitwise_and => Bitwise::And;
    create_bitwise_or => Bitwise::Or;
    create_bitwise_xor => Bitwise::Xor;
    create_where => Where;
    create_prelu => PRelu;
}

const F32: &[DataType] = &[DataType::F32];
const FLOATS: &[DataType] = &[DataType::F32, DataType::F64];
const BOOL: &[DataType] = &[DataType::Bool];
/// The types of Add, Sub, Mul and Div before version 14.
const ARITH_7: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I32, DataType::I64, DataType::U32, DataType::U64];
/// The numeric types of contracts/graph-runtime.md.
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
/// The integer types of contracts/graph-runtime.md.
const INTEGERS: &[DataType] = &[
    DataType::I8,
    DataType::I16,
    DataType::I32,
    DataType::I64,
    DataType::U8,
    DataType::U16,
    DataType::U32,
    DataType::U64,
];
/// The types of Min and Max from version 12.
const MIN_MAX_12: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I8,
    DataType::I32,
    DataType::U32,
    DataType::I64,
    DataType::U8,
    DataType::U64,
];
/// The types of Equal before version 11.
const EQUAL_7: &[DataType] =
    &[DataType::Bool, DataType::I32, DataType::I64, DataType::F32, DataType::F64];
/// The types of Equal from version 11.
const EQUAL: &[DataType] = &[
    DataType::Bool,
    DataType::I8,
    DataType::I16,
    DataType::I32,
    DataType::I64,
    DataType::U8,
    DataType::U16,
    DataType::U32,
    DataType::U64,
    DataType::F32,
    DataType::F64,
];
/// The types of the base and of the exponent of Pow from version 12.
const POW_12: &[DataType] = &[DataType::I32, DataType::I64, DataType::F32, DataType::F64];
const SHIFT: &[DataType] = &[DataType::U8, DataType::U32, DataType::U64];
const WHERE: &[DataType] =
    &[DataType::U8, DataType::I32, DataType::I64, DataType::F32, DataType::F64];

type Create = teseladb_infer::exec::KernelCreateFn;

/// Registers `create` for `op` over each range of `ranges`, its inputs of `types` and, for a comparison, its output
/// of booleans.
fn each(
    registry: &mut KernelRegistry,
    op: &'static str,
    ranges: &[(Range, &'static [DataType])],
    output_bool: bool,
    create: Create,
) -> Result<(), KernelRegistryError> {
    for &(range, types) in ranges {
        let def = if output_bool {
            def(op, range, &[(T, types), (T1, BOOL)])
        } else {
            def(op, range, &[(T, types)])
        };
        registry.register(def, create)?;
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
    let arith: &[(Range, &[DataType])] =
        &[((7, Some(12)), ARITH_7), ((13, Some(13)), ARITH_7), ((14, None), NUMERIC)];
    each(r, "Add", arith, false, create_add)?;
    each(r, "Sub", arith, false, create_sub)?;
    each(r, "Mul", arith, false, create_mul)?;
    each(r, "Div", arith, false, create_div)?;
    each(r, "Mod", &[((10, Some(12)), NUMERIC), ((13, None), NUMERIC)], false, create_mod)?;
    each(r, "Pow", &[((7, Some(11)), FLOATS)], false, create_pow)?;
    for range in [(12, Some(12)), (13, Some(14)), (15, None)] {
        r.register(def("Pow", range, &[(T, POW_12), (T1, POW_12)]), create_pow)?;
    }
    each(r, "Sum", &[((6, Some(7)), FLOATS)], false, create_sum_6)?;
    each(r, "Sum", &[((8, Some(12)), FLOATS), ((13, None), FLOATS)], false, create_sum)?;
    each(r, "Mean", &[((6, Some(7)), F32)], false, create_mean_6)?;
    each(r, "Mean", &[((8, Some(12)), F32), ((13, None), F32)], false, create_mean)?;
    let min_max: &[(Range, &[DataType])] =
        &[((8, Some(11)), FLOATS), ((12, Some(12)), MIN_MAX_12), ((13, None), MIN_MAX_12)];
    each(r, "Min", &[((6, Some(7)), F32)], false, create_min_6)?;
    each(r, "Min", min_max, false, create_min)?;
    each(r, "Max", &[((6, Some(7)), F32)], false, create_max_6)?;
    each(r, "Max", min_max, false, create_max)?;
    let ordered: &[(Range, &[DataType])] =
        &[((7, Some(8)), FLOATS), ((9, Some(12)), NUMERIC), ((13, None), NUMERIC)];
    each(r, "Less", ordered, true, create_less)?;
    each(r, "Greater", ordered, true, create_greater)?;
    let or_equal: &[(Range, &[DataType])] = &[((12, Some(15)), NUMERIC), ((16, None), NUMERIC)];
    each(r, "LessOrEqual", or_equal, true, create_less_or_equal)?;
    each(r, "GreaterOrEqual", or_equal, true, create_greater_or_equal)?;
    let equal: &[(Range, &[DataType])] = &[
        ((7, Some(10)), EQUAL_7),
        ((11, Some(12)), EQUAL),
        ((13, Some(18)), EQUAL),
        ((19, None), EQUAL),
    ];
    each(r, "Equal", equal, true, create_equal)?;
    for (op, create) in [("And", create_and as Create), ("Or", create_or), ("Xor", create_xor)] {
        r.register(def(op, (7, None), &[(T, BOOL), (T1, BOOL)]), create)?;
    }
    each(r, "BitShift", &[((11, None), SHIFT)], false, create_bit_shift)?;
    each(r, "BitwiseAnd", &[((18, None), INTEGERS)], false, create_bitwise_and)?;
    each(r, "BitwiseOr", &[((18, None), INTEGERS)], false, create_bitwise_or)?;
    each(r, "BitwiseXor", &[((18, None), INTEGERS)], false, create_bitwise_xor)?;
    each(r, "Where", &[((9, Some(15)), WHERE), ((16, None), WHERE)], false, create_where)?;
    let prelu: &[(Range, &[DataType])] =
        &[((7, Some(8)), F32), ((9, Some(15)), F32), ((16, None), F32)];
    each(r, "PRelu", prelu, false, create_prelu)?;
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod constant_divisor_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod pow_exact_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
