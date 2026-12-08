// Origin: 4c0b6972d5933d32f69fbd5c3fe502aa8453a4cf7fb63dfb9c61f7b94dfe2d8f
// Origin: 0d3b28ca0e41f14ab0ec477a4805f8de8414256f83a05df71d4ed1991c6cf7dd
// Origin: a76a4f2d1839458bd193135dc5e68d4f5adc17165680fbc8b4cf8ac299fb09b3
// Origin: a413c91af6c6982cc45a73f798fcad7b1936874793fbfa5677e4be120d88dffb
//! The inference functions of the family `generator`, from its schemas of the format, version by version.

use crate::model::{AttrValue, Attribute, TensorValue};
use crate::shape::symbolic::{self, fail, fail_type};
use crate::shape::{
    DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn, ShapeValue,
};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The attributes of `Constant` that give its value.
const CONSTANT_VALUES: [&str; 8] = [
    "value",
    "sparse_value",
    "value_int",
    "value_ints",
    "value_float",
    "value_floats",
    "value_string",
    "value_strings",
];

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, _since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match name {
        "Constant" => constant,
        "ConstantOfShape" => constant_of_shape,
        "EyeLike" => eye_like,
        "Range" => range,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

fn constant(ctx: Ctx<'_, '_, '_>) -> Res {
    let given: Vec<&Attribute> = CONSTANT_VALUES.iter().filter_map(|n| ctx.attribute(n)).collect();
    let [attr] = given[..] else {
        return Err(fail(
            "One and only one of the attributes 'value', 'value_*' or 'sparse_value' must be specified for a \
             Constant node.",
        ));
    };
    match &attr.value {
        AttrValue::Tensor(TensorValue::Inline { dtype, dims, .. }) => {
            ctx.set_elem(0, *dtype)?;
            ctx.set_shape(0, dims.iter().map(|&d| Dim::Value(d)).collect());
        }
        AttrValue::Int(_) => {
            ctx.set_elem(0, DataType::I64)?;
            ctx.set_shape(0, Vec::new());
        }
        AttrValue::Ints(v) => {
            ctx.set_elem(0, DataType::I64)?;
            ctx.set_shape(0, vec![Dim::Value(v.len())]);
        }
        AttrValue::Float(_) => {
            ctx.set_elem(0, DataType::F32)?;
            ctx.set_shape(0, Vec::new());
        }
        AttrValue::Floats(v) => {
            ctx.set_elem(0, DataType::F32)?;
            ctx.set_shape(0, vec![Dim::Value(v.len())]);
        }
        // A tensor kept in the model's table gives the output its type and sizes, as one held in the attribute.
        AttrValue::Tensor(TensorValue::Table(index)) => {
            if attr.name == "value"
                && let Some((dtype, dims)) = ctx.table_tensor(*index)
            {
                ctx.set_elem(0, dtype)?;
                ctx.set_shape(0, dims.into_iter().map(Dim::Value).collect());
            }
        }
        _ => {
            return Err(fail(format!(
                "Attribute '{}' expect a value the executor takes.",
                attr.name
            )));
        }
    }
    Ok(())
}

fn constant_of_shape(ctx: Ctx<'_, '_, '_>) -> Res {
    match ctx.attribute("value").map(|a| a.value.clone()) {
        Some(AttrValue::Tensor(TensorValue::Inline { dtype, dims, .. })) => {
            if dims.len() != 1 {
                return Err(fail_type(format!(
                    "Attribute expected to have a one-dim tensor in {}.",
                    ctx.display_name()
                )));
            }
            ctx.set_elem(0, dtype)?;
        }
        Some(AttrValue::Tensor(TensorValue::Table(_))) => {}
        Some(_) => {
            return Err(fail_type(format!(
                "Attribute expected to have tensor or sparse tensor type in {}.",
                ctx.display_name()
            )));
        }
        None => ctx.set_elem(0, DataType::F32)?,
    }
    if let Some(shape) = ctx.shape_input(0)? {
        if shape.iter().any(|d| d.value().is_some_and(|v| v < 0)) {
            return Err(fail("shape input tensor must have non-negative elements"));
        }
        ctx.set_shape(0, shape.iter().map(ShapeValue::to_dim).collect());
    }
    Ok(())
}

fn eye_like(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.attribute("dtype").is_some() {
        ctx.elem_from_attribute("dtype", 0, None)?;
    } else {
        ctx.propagate_elem(0, 0)?;
    }
    if ctx.has_input_shape(0) {
        if ctx.input_shape(0)?.len() != 2 {
            return Err(fail("Input tensor must be 2-dimensional"));
        }
        ctx.propagate_shape(0, 0);
    }
    Ok(())
}

fn range(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let mut len = Dim::Unknown;
    if let (Some(start), Some(limit), Some(delta)) =
        (ctx.input_data(0), ctx.input_data(1), ctx.input_data(2))
    {
        if start.dtype != limit.dtype || start.dtype != delta.dtype {
            return Err(fail("All inputs to 'Range' op must be of the same type"));
        }
        if matches!(start.dtype, DataType::F32 | DataType::I32 | DataType::I64 | DataType::F64) {
            if !start.dims.is_empty() || !limit.dims.is_empty() || !delta.dims.is_empty() {
                return Err(fail(
                    "Input to 'Range' op should be scalars (Tensor with only one element and shape empty)",
                ));
            }
            let first =
                |d: &crate::shape::ConstData<'_>| d.numbers().and_then(|v| v.first().copied());
            if let (Some(s), Some(l), Some(d)) = (first(&start), first(&limit), first(&delta)) {
                len = symbolic::dim(range_len(start.dtype, s, l, d));
            }
        }
    }
    ctx.set_shape(0, vec![len]);
    Ok(())
}

/// `ceil((limit - start) / delta)`, at least zero, computed in the type of the inputs as the original does: the
/// difference is taken in that type, then divided as a double.
fn range_len(dtype: DataType, start: f64, limit: f64, delta: f64) -> i64 {
    let diff = match dtype {
        DataType::F32 => f64::from(limit as f32 - start as f32),
        _ => limit - start,
    };
    // The cast saturates, and a NaN gives zero.
    ((diff / delta).ceil() as i64).max(0)
}
