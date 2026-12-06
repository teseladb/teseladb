// Origin: 52a8e591feb718b69b1e1c29116e704071a278b91f7f43a9fb06ca18641b5841
//! Cast (026 T244, FR-117), from the original's kernel on the CPU (`cast_op` of `core/providers/cpu/tensor`): each
//! element converted to the type `to` names, as C++'s `static_cast` converts it, which the original applies through
//! Eigen. A number becomes a bool when it is not 0 (NaN included) and a bool becomes 0 or 1; an integer narrows by
//! keeping its low bits; an integer or a double becomes a float rounded to the nearest; a float becomes an integer
//! truncated toward 0. Where C++ leaves a float out of the integer's range undefined, Rust's conversion saturates
//! (NaN gives 0). The same type is copied. `saturate` (from opset 19) only applies to float 8 types and `round_mode`
//! (from opset 24) only to float8e8m0, so for the types of contracts/graph-runtime.md the kernel refuses `saturate = 0`
//! and any `round_mode` other than `up`, with the original's messages. The kernels are those of the original's
//! registration by opset, for every pair of those types; strings, 16-bit floats, float 8, int4, int2 and float4 stay
//! out with their types.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, copy_elements, def};

const RANGES: &[Range] = &[
    (6, Some(12)),
    (13, Some(18)),
    (19, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
    (25, None),
];

/// The conversion of an element to `D`, as C++'s `static_cast`.
trait CastTo<D> {
    fn cast(self) -> D;
}

/// The numeric conversions of `$s` to each numeric type and to bool.
macro_rules! cast_from {
    ($($s:ty),*) => {
        $(
            cast_from!(@to $s => f32, f64, i8, u8, i16, u16, i32, u32, i64, u64);
            impl CastTo<bool> for $s {
                fn cast(self) -> bool {
                    self != (0 as $s)
                }
            }
            impl CastTo<$s> for bool {
                fn cast(self) -> $s {
                    u8::from(self) as $s
                }
            }
        )*
    };
    (@to $s:ty => $($d:ty),*) => {
        $(impl CastTo<$d> for $s {
            fn cast(self) -> $d {
                self as $d
            }
        })*
    };
}
cast_from!(f32, f64, i8, u8, i16, u16, i32, u32, i64, u64);

impl CastTo<bool> for bool {
    fn cast(self) -> bool {
        self
    }
}

/// Converts each element of `x`, of type `S`, into `y`, of type `D`.
fn convert<S: Element + CastTo<D>, D: Element>(
    x: &Tensor<'_>,
    y: &mut Tensor<'static>,
) -> Result<(), KernelError> {
    for (out, &value) in y.as_mut_slice::<D>()?.iter_mut().zip(x.as_slice::<S>()?) {
        *out = value.cast();
    }
    Ok(())
}

/// [`convert`] from `S` to the type of `y`.
fn convert_from<S>(x: &Tensor<'_>, y: &mut Tensor<'static>, to: DataType) -> Result<(), KernelError>
where
    S: Element
        + CastTo<bool>
        + CastTo<f32>
        + CastTo<f64>
        + CastTo<i8>
        + CastTo<u8>
        + CastTo<i16>
        + CastTo<u16>
        + CastTo<i32>
        + CastTo<u32>
        + CastTo<i64>
        + CastTo<u64>,
{
    with_element!(to, D => convert::<S, D>(x, y))
}

/// The kernel of Cast: the type `to` names.
struct Cast {
    to: DataType,
}

fn create_cast(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let code =
        info.attr_int("to").map_err(|_| KernelError::Invalid("Attribute to is not set.".into()))?;
    let to = i32::try_from(code)
        .ok()
        .and_then(|c| DataType::from_format_code(c).ok())
        .ok_or_else(|| KernelError::Invalid(format!("Cast: unsupported type {code} for 'to'")))?;
    if info.attr_int_or("saturate", 1)? == 0 {
        return Err(KernelError::Invalid(
            "Attribute saturate is only used for cast to float 8 types.".into(),
        ));
    }
    match info.attr_string_or("round_mode", b"up")? {
        b"up" => {}
        b"down" | b"nearest" => {
            return Err(KernelError::Invalid(
                "Attribute round_mode is only used for cast to float8e8m0.".into(),
            ));
        }
        _ => {
            return Err(KernelError::Invalid(
                "Attribute round_mode must be 'up', 'down', or 'nearest'.".into(),
            ));
        }
    }
    Ok(Box::new(Cast { to }))
}

impl OpKernel for Cast {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let from = x.dtype();
        let y = ctx.required_output(0, *x.shape())?;
        if x.is_empty() {
            return Ok(());
        }
        if from == self.to {
            return copy_elements(x, y);
        }
        with_element!(from, S => convert_from::<S>(x, y, self.to))
    }
}

/// Registers the kernels of Cast.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        let constraints: &[(&str, &[DataType])] = &[("T1", &DataType::ALL), ("T2", &DataType::ALL)];
        registry.register(def("Cast", range, constraints), create_cast)?;
    }
    Ok(())
}
