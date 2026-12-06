// Origin: f1aff2c6a039be7b159ed456d1ba023758ab696795e8705c4d5b86ef6288acff
//! What the quantized kernels of the original's own domain share (026 T266): their definitions, the reading of a
//! scalar scale or zero point, and the original's `qlinear_util.h`.

use teseladb_infer::exec::{KernelContext, KernelDef, KernelError, KernelInfo};
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::quant::{QuantByte, QuantError};
use teseladb_names::ONNX_DOMAIN_CONTRIB;

pub(crate) use crate::quantization::common::{invalid, is_scalar_or_1_element_vector};

/// The version of every kernel of the original's own domain.
const CONTRIB_VERSION: i64 = 1;
/// The 8-bit types.
pub(crate) const BYTES: &[DataType] = &[DataType::U8, DataType::I8];

/// The definition of a kernel of `op` of the original's own domain, with `constraints`.
pub(crate) fn def(op: &'static str, constraints: &[(&'static str, &[DataType])]) -> KernelDef {
    let builder = KernelDef::builder(op).domain(ONNX_DOMAIN_CONTRIB).since_version(CONTRIB_VERSION);
    constraints.iter().fold(builder, |b, (name, types)| b.type_constraint(name, types)).build()
}

/// An 8-bit type of the quantized kernels: a tensor element the math crate's kernels take.
pub(crate) trait Q8: Element + QuantByte + Default {}

impl Q8 for u8 {}
impl Q8 for i8 {}

/// The error of a kernel of `teseladb-infer-math`.
pub(crate) fn quant_error(e: QuantError) -> KernelError {
    invalid(format!("{e:?}"))
}

/// The first value of a tensor of `T`.
pub(crate) fn first<T: Element>(t: &Tensor<'_>) -> Result<T, KernelError> {
    t.as_slice::<T>()?
        .first()
        .copied()
        .ok_or_else(|| invalid("a quantization parameter has no value"))
}

/// The scale at `index`: a float scalar or one-value vector, else `what` as the error.
pub(crate) fn scale_at(
    ctx: &KernelContext<'_>,
    index: usize,
    what: &str,
) -> Result<f32, KernelError> {
    let t = ctx.required_input(index)?;
    if !is_scalar_or_1_element_vector(t) {
        return Err(invalid(what.to_string()));
    }
    first::<f32>(t)
}

/// The zero point at `index`, `T`'s zero when the optional input is missing; `what` is the error of a zero point that
/// is not a scalar or a one-value vector.
pub(crate) fn zero_point_at<T: Element + Default>(
    ctx: &KernelContext<'_>,
    index: usize,
    what: &str,
) -> Result<T, KernelError> {
    match ctx.input(index) {
        None => Ok(T::default()),
        Some(t) if is_scalar_or_1_element_vector(t) => first::<T>(t),
        Some(_) => Err(invalid(what.to_string())),
    }
}

/// The original's `has_same_scale` of `qlinear_util.h`: whether two float scales are equal.
pub(crate) fn has_same_scale(
    x_scale: &Tensor<'_>,
    y_scale: &Tensor<'_>,
) -> Result<bool, KernelError> {
    Ok(first::<f32>(x_scale)? == first::<f32>(y_scale)?)
}

/// The original's `has_same_zero_point` of `qlinear_util.h`: whether two zero points of `T` are equal, a missing one
/// being 0.
pub(crate) fn has_same_zero_point<T: Element + Default + PartialEq>(
    x_zero_point: Option<&Tensor<'_>>,
    y_zero_point: Option<&Tensor<'_>>,
) -> Result<bool, KernelError> {
    let value = |t: Option<&Tensor<'_>>| t.map_or(Ok(T::default()), first::<T>);
    Ok(value(x_zero_point)? == value(y_zero_point)?)
}

/// The constant input at `index` of a kernel being built, `None` when the input is not a weight of the graph; a
/// missing optional input is `Some(None)`.
pub(crate) fn constant_or_missing<'a>(
    info: &KernelInfo<'a>,
    index: usize,
) -> Option<Option<&'a Tensor<'a>>> {
    let given = info.node().inputs.get(index).is_some_and(Option::is_some);
    if given { info.try_get_constant_input(index).map(Some) } else { Some(None) }
}
