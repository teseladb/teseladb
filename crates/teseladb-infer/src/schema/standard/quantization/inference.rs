// Origin: 38c8760f3bc263ef02675fd7109c9c1fd6ab20151b37d60a176d92ef7349eab3
// Origin: 0a77431f7ebc545011efeb342c0fe48f2f3080f49e70e4e111f9a46b2426b8ea
//! The inference functions of the family `quantization`, from its schemas of the format, version by version.

use crate::shape::symbolic::fail_type;
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::DataType;
use crate::tensor::dtype::format_type_name;

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match (name, since) {
        ("QuantizeLinear", _) => quantize_linear,
        ("DequantizeLinear", 10 | 13) => dequantize_linear_10,
        ("DequantizeLinear", _) => dequantize_linear,
        ("DynamicQuantizeLinear", _) => dynamic_quantize_linear,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

/// The output shape of a (de)quantization: the input's.
fn same_shape(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.has_input_shape(0) {
        let shape = ctx.input_shape(0)?.to_vec();
        ctx.set_shape(0, shape);
    }
    Ok(())
}

/// A type as the format's enum names it (`UINT8`).
fn enum_name(t: Option<DataType>) -> String {
    t.map_or_else(|| "UNDEFINED".to_string(), |t| t.name().to_uppercase())
}

fn quantize_linear(ctx: Ctx<'_, '_, '_>) -> Res {
    let output_dtype = ctx.attr_int("output_dtype", 0);
    if ctx.has_input(2) && ctx.input_type(2).is_some() {
        let zp = ctx.input_type(2).and_then(|t| t.elem);
        if output_dtype != 0 {
            let code = i32::try_from(output_dtype).unwrap_or(0);
            if DataType::from_format_code(code).ok() != zp {
                return Err(fail_type(format!(
                    "output_dtype {} does not match y_zero_point type {}.",
                    format_type_name(code).to_uppercase(),
                    enum_name(zp)
                )));
            }
        }
        ctx.propagate_elem(2, 0)?;
    } else if output_dtype != 0 {
        ctx.elem_from_attribute("output_dtype", 0, None)?;
    } else {
        ctx.set_elem(0, DataType::U8)?;
    }
    same_shape(ctx)
}

fn dequantize_linear_10(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::F32)?;
    same_shape(ctx)
}

fn dequantize_linear(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.attr_int("output_dtype", 0) != 0 {
        ctx.elem_from_attribute("output_dtype", 0, None)?;
    } else {
        ctx.propagate_elem(1, 0)?;
    }
    same_shape(ctx)
}

fn dynamic_quantize_linear(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::U8)?;
    ctx.set_elem(1, DataType::F32)?;
    ctx.set_elem(2, DataType::U8)?;
    ctx.set_shape(1, Vec::new());
    ctx.set_shape(2, Vec::new());
    same_shape(ctx)
}
