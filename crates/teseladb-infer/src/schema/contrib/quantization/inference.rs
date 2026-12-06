// Origin: de215366d115e5b49fbc7ac0bbd09af19738cb05b9278469dd8a0a2537d28d6c
// Origin: aeef8ccac464c8c57112952cdd42e3cea27f69a1a36633051c74f771fa3e8b50
//! The inference functions of the original's own quantized operators, from their schemas. `QAttention` and
//! `QEmbedLayerNormalization` share the functions of their float operators, `DynamicQuantizeLSTM` the format's one of
//! the recurrent operators.

use super::super::bert::inference::{attention_shape, embed_layer_normalization};
use super::super::nhwc::inference::scalar_quant_param;
use crate::schema::standard::math::inference::{broadcast_shapes, matmul_shape};
use crate::schema::standard::rnn::inference::rnn;
use crate::shape::symbolic::{self, fail, fail_type, merge_dim};
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// Index of `past` of `QAttention`.
const QATTENTION_PAST: usize = 8;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, _since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match name {
        "QuantizeLinear" => quantize_linear,
        "DequantizeLinear" => dequantize_linear,
        "DynamicQuantizeLSTM" => rnn,
        "DynamicQuantizeMatMul" => dynamic_quantize_matmul,
        "MatMulIntegerToFloat" => matmul_integer_to_float,
        "QAttention" => qattention,
        "QEmbedLayerNormalization" => qembed_layer_normalization,
        "QGemm" => qgemm,
        "QLinearAdd" | "QLinearMul" => qlinear_math,
        "QLinearConcat" => qlinear_concat,
        "QLinearLeakyRelu" | "QLinearSigmoid" => first_input,
        "QLinearSoftmax" => qlinear_softmax,
        "QLinearWhere" => qlinear_where,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

/// The original's inference of `QEmbedLayerNormalization` of 1.31.1: the segment inputs (ids, embedding, its scale
/// and its zero point) come all together or not at all, then the float operator's function.
fn qembed_layer_normalization(ctx: Ctx<'_, '_, '_>) -> Res {
    let has_segment_ids = ctx.input_type(1).is_some();
    if [4, 10, 15].iter().any(|&i| ctx.input_type(i).is_some() != has_segment_ids) {
        return Err(fail_type(
            "segment_ids, segment_embedding, segment_embedding_scale, and segment_embedding_zero_point must either \
             all be provided or all be omitted",
        ));
    }
    embed_layer_normalization(ctx)
}

fn first_input(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()
}

fn quantize_linear(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.num_inputs() == 3 && ctx.input_type(2).is_some() {
        ctx.propagate_elem(2, 0)?;
    } else {
        ctx.set_elem(0, DataType::U8)?;
    }
    ctx.propagate_shape(0, 0);
    Ok(())
}

fn dequantize_linear(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::F32)?;
    ctx.propagate_shape(0, 0);
    Ok(())
}

fn dynamic_quantize_matmul(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    matmul_shape(ctx, 0, 1)
}

fn matmul_integer_to_float(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(2, 0)?;
    matmul_shape(ctx, 0, 1)
}

fn qattention(ctx: Ctx<'_, '_, '_>) -> Res {
    attention_shape(ctx, QATTENTION_PAST)
}

/// The element types of the operands of a binary quantized operator, both required.
fn operand_types(
    ctx: &InferenceContext<'_, '_>,
    a: usize,
    b: usize,
) -> Result<(Option<DataType>, Option<DataType>), InferenceFailure> {
    match (ctx.input_type(a), ctx.input_type(b)) {
        (Some(x), Some(y)) => Ok((x.elem, y.elem)),
        _ => Err(fail_type("inputs are expected to have tensor type.")),
    }
}

/// `QLinearAdd` and `QLinearMul`: the scales and zero points are scalars of their types, and the output broadcasts
/// the operands.
fn qlinear_math(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let (a, b) = operand_types(ctx, 0, 3)?;
    let f32 = Some(DataType::F32);
    for (i, expected) in [(1, f32), (2, a), (4, f32), (5, b), (6, f32), (7, a)] {
        scalar_quant_param(ctx, i, expected)?;
    }
    if ctx.has_input_shape(0) && ctx.has_input_shape(3) {
        broadcast_shapes(ctx, 0, &[0, 3])?;
    }
    Ok(())
}

fn qlinear_concat(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let n = ctx.num_inputs();
    if n < 5 || !(n - 2).is_multiple_of(3) || !ctx.has_n_input_shapes(n) {
        return Ok(());
    }
    let rank = ctx.input_shape(2)?.len();
    let axis = ctx
        .attribute("axis")
        .map(|a| a.as_int().unwrap_or(0))
        .ok_or_else(|| fail("Required attribute axis is missing"))?;
    let r = i64::try_from(rank).unwrap_or(i64::MAX);
    if r <= axis || axis < -r {
        return Err(fail("axis must be in [-rank, rank)"));
    }
    let axis = usize::try_from(if axis < 0 { axis + r } else { axis }).unwrap_or(0);
    let mut out = vec![Dim::Unknown; rank];
    let mut total: Option<i64> = Some(0);
    for i in (2..n).step_by(3) {
        let shape = ctx.input_shape(i)?.to_vec();
        if shape.len() != rank {
            return Err(fail("All inputs to Concat must have same rank"));
        }
        for (j, d) in shape.iter().enumerate() {
            if j == axis {
                total = total.zip(symbolic::value(d)).map(|(t, v)| t + v);
            } else {
                merge_dim(d, &mut out[j], j)?;
            }
        }
    }
    if let Some(t) = total {
        out[axis] = symbolic::dim(t);
    }
    ctx.set_shape(0, out);
    Ok(())
}

fn qlinear_where(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(1, 0)?;
    if ctx.has_n_input_shapes(9) {
        broadcast_shapes(ctx, 0, &[0, 1, 4])?;
    }
    Ok(())
}

fn qlinear_softmax(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let r = i64::try_from(ctx.input_shape(0)?.len()).unwrap_or(i64::MAX);
    let axis = ctx.attr_int("axis", -1);
    if axis < -r || axis >= r {
        return Err(fail(format!(
            "'axis' must be in [{} , {}]. Its actual value is: {axis}",
            -r,
            r - 1
        )));
    }
    ctx.propagate_shape(0, 0);
    Ok(())
}

fn qgemm(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.num_inputs() == 9 && ctx.input_type(8).is_some() {
        ctx.propagate_elem(8, 0)?;
    } else {
        ctx.set_elem(0, DataType::F32)?;
    }
    if !(ctx.has_input_shape(0) && ctx.has_input_shape(3)) {
        return Ok(());
    }
    let trans_a = ctx.attr_int("transA", 0) != 0;
    let trans_b = ctx.attr_int("transB", 0) != 0;
    let a = ctx.input_shape(0)?.to_vec();
    let b = ctx.input_shape(3)?.to_vec();
    if a.len() != 2 {
        return Err(fail("First input does not have rank 2"));
    }
    if b.len() != 2 {
        return Err(fail("Second input does not have rank 2"));
    }
    ctx.set_shape(0, vec![a[usize::from(trans_a)].clone(), b[usize::from(!trans_b)].clone()]);
    Ok(())
}
