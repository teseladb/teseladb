// Origin: 8a1e5ad7260ab0d6f5ddce2b00475a8c42b0aee5414b08fd3cec280b4ca60d26
// Origin: a2fe79d0fe6dd05064bc72c63b0ec12525080df60e71dce4c97218a5d46793d6
//! Range of the standard domain (026 T244, FR-117), from the original's kernel on the CPU (`range` of
//! `core/providers/cpu/generator`): `start`, `start + delta`, ... while below `limit` (above it for a negative
//! `delta`), `delta` 1 without the third input. The count is `ceil((limit - start) / delta)` in double, 0 when it is
//! not positive; a count that is not finite or does not fit in int64 is refused, and so is a zero `delta`. Each next
//! element adds `delta` in the element type, integers wrapping where C++ leaves it undefined. The types are those the
//! original enables: float, double, int16, int32 and int64. The kernel of opset 27 stays out (the original loads the
//! standard domain up to opset 26).

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};

use super::{T, def, shape_of};
use crate::math::binary::num::Num;

const TYPES: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I16, DataType::I32, DataType::I64];

/// 2^63, the first count past int64 (`static_cast<double>(INT64_MAX)` rounds up to it).
const COUNT_LIMIT: f64 = 9_223_372_036_854_775_808.0;

/// The kernel of Range.
struct Range;

/// The kernel of Range, of the standard domain and of the original's own (`range.cc` registers both).
pub(crate) fn create_range(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Range))
}

/// The dimensions of `tensor` as the original prints a shape, `{2,3}`.
fn shape_text(tensor: &Tensor<'_>) -> String {
    let dims: Vec<String> = tensor.shape().dims().iter().map(ToString::to_string).collect();
    format!("{{{}}}", dims.join(","))
}

/// Whether `tensor` is a scalar as the original's `TensorShape::IsScalar` sees it: rank 0, or one dimension of 1.
fn is_scalar(tensor: &Tensor<'_>) -> bool {
    matches!(tensor.shape().dims(), [] | [1])
}

fn compute_range<E: Num>(
    ctx: &mut KernelContext<'_>,
    start: &Tensor<'_>,
    limit: &Tensor<'_>,
    delta: Option<&Tensor<'_>>,
) -> Result<(), KernelError> {
    let mut value = start.as_slice::<E>()?[0];
    let limit = limit.as_slice::<E>()?[0];
    let delta = match delta {
        None => E::from_f64(1.0),
        Some(delta) => delta.as_slice::<E>()?[0],
    };
    if delta.is_zero() {
        return Err(KernelError::Invalid("delta in Range operator can not be zero!".into()));
    }
    let count = ((limit.to_f64() - value.to_f64()) / delta.to_f64()).ceil();
    if !count.is_finite() {
        return Err(KernelError::Invalid(
            "Range: the computed number of elements is not a finite value.".into(),
        ));
    }
    if count >= COUNT_LIMIT {
        return Err(KernelError::Invalid(
            "Range: the computed number of elements exceeds the supported range.".into(),
        ));
    }
    let n = if count > 0.0 { count as usize } else { 0 };
    let output = ctx.required_output(0, shape_of(&[n])?)?;
    for y in output.as_mut_slice::<E>()? {
        *y = value;
        value = value.add(delta);
    }
    Ok(())
}

impl OpKernel for Range {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let start = ctx.required_input(0)?;
        let limit = ctx.required_input(1)?;
        let delta = ctx.input(2);
        for (name, tensor) in [("start", Some(start)), ("limit", Some(limit)), ("delta", delta)] {
            if let Some(tensor) = tensor.filter(|t| !is_scalar(t)) {
                return Err(KernelError::Invalid(format!(
                    "{name} in Range operator should be scalar like tensor, yet got shape:{}",
                    shape_text(tensor)
                )));
            }
        }
        match start.dtype() {
            DataType::F32 => compute_range::<f32>(ctx, start, limit, delta),
            DataType::F64 => compute_range::<f64>(ctx, start, limit, delta),
            DataType::I16 => compute_range::<i16>(ctx, start, limit, delta),
            DataType::I32 => compute_range::<i32>(ctx, start, limit, delta),
            DataType::I64 => compute_range::<i64>(ctx, start, limit, delta),
            other => Err(KernelError::Invalid(format!("Range: unsupported type {other}"))),
        }
    }
}

/// Registers the kernel of Range of the standard domain.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(def("Range", (11, Some(26)), &[(T, TYPES)]), create_range)
}
