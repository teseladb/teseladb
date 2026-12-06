// Origin: 181cce8b4f157c6e66017d57fe9bba8eb0b81fc7c0d5815fc0048bdf5f5b16df
//! The inference functions of the original's own operators on channels-last tensors, from their schemas. An input of
//! layout NHWC is read as NCHW for the format's convolution and pooling inference, and the result written back as
//! NHWC, as the original's adapter context does.

use crate::schema::standard::nn::inference::conv_pool_shape;
use crate::shape::symbolic::fail_type;
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, _since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match name {
        "QLinearGlobalAveragePool" => qlinear_global_average_pool,
        "QLinearAveragePool" => qlinear_average_pool,
        "QLinearConv" => qlinear_conv,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

/// Checks a scale or zero point of a quantized operator: its type, and that it is a scalar.
pub(crate) fn scalar_quant_param(
    ctx: &InferenceContext<'_, '_>,
    i: usize,
    expected: Option<DataType>,
) -> Res {
    if ctx.num_inputs() > i {
        let t = ctx
            .input_type(i)
            .ok_or_else(|| fail_type("Input data type does not match the expected data type"))?;
        if t.elem != expected {
            return Err(fail_type(format!(
                "Input data type does not match the expected data type. Current data type is {}",
                t.elem.map_or(0, DataType::format_code)
            )));
        }
    }
    if ctx.optional_input_shape(i).is_some_and(|s| !s.is_empty()) {
        return Err(fail_type("Scale and Zero-point must be a scalar"));
    }
    Ok(())
}

/// Runs the format's convolution or pooling inference on a channels-last input.
fn conv_pool_nhwc(
    ctx: Ctx<'_, '_, '_>,
    use_dilation: bool,
    require_kernel: bool,
    x: usize,
    w: usize,
) -> Res {
    let original = ctx.inputs.get(x).cloned().flatten();
    if let Some(Some(t)) = ctx.inputs.get_mut(x)
        && let Some(s) = &mut t.shape
        && s.len() >= 3
    {
        let c = s.remove(s.len() - 1);
        s.insert(1, c);
    }
    let result = conv_pool_shape(ctx, use_dilation, require_kernel, x, w);
    if let Some(slot) = ctx.inputs.get_mut(x) {
        *slot = original;
    }
    result?;
    if let Some(s) = &mut ctx.output(0).shape
        && s.len() >= 3
    {
        let c = s.remove(1);
        s.push(c);
    }
    Ok(())
}

fn qlinear_global_average_pool(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let channels_last = ctx.attr_int("channels_last", 0) != 0;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    if shape.len() < 2 {
        return Ok(());
    }
    let first = if channels_last { 1 } else { 2 };
    let mut out = shape.clone();
    for d in out.iter_mut().skip(first).take(shape.len() - 2) {
        *d = Dim::Value(1);
    }
    ctx.set_shape(0, out);
    Ok(())
}

fn qlinear_average_pool(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let x = ctx
        .input_type(0)
        .map(|t| t.elem)
        .ok_or_else(|| fail_type("inputs are expected to have tensor type."))?;
    scalar_quant_param(ctx, 1, Some(DataType::F32))?;
    scalar_quant_param(ctx, 2, x)?;
    scalar_quant_param(ctx, 3, Some(DataType::F32))?;
    scalar_quant_param(ctx, 4, x)?;
    if ctx.attr_int("channels_last", 0) == 0 {
        conv_pool_shape(ctx, false, true, 0, 5)
    } else {
        conv_pool_nhwc(ctx, false, true, 0, 5)
    }
}

fn qlinear_conv(ctx: Ctx<'_, '_, '_>) -> Res {
    let elem = |ctx: &InferenceContext<'_, '_>, i: usize| ctx.input_type(i).map(|t| t.elem);
    let (Some(x), Some(w)) = (elem(ctx, 0), elem(ctx, 3)) else {
        return Err(fail_type("inputs are expected to have tensor type."));
    };
    if elem(ctx, 2).is_none_or(|z| z != x) {
        return Err(fail_type("input and zero_point pair is expected to have be same type."));
    }
    if elem(ctx, 5).is_none_or(|z| z != w) {
        return Err(fail_type("weight and zero_point pair is expected to have same type."));
    }
    ctx.propagate_elem(7, 0)?;
    if ctx.attr_int("channels_last", 0) == 0 {
        conv_pool_shape(ctx, true, false, 0, 3)
    } else {
        conv_pool_nhwc(ctx, true, false, 0, 3)
    }
}
