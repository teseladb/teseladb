// Origin: 85441fbd74ca613b9b22c7d0915663a3436c2a13b9200e5c8ceb1c68bd0ffcf1
// Origin: 08b03b86c5429759ad7c6453423f41fe206b9cfad88c07e5fa0cc148cc9a0e72
// Origin: 0cef75106ec554256face03082fcba6229918bca732fadc0da0f91be74872e38
//! The inference functions of the original's own general operators, from their schemas.
//!
//! `AttnLSTM` and `CDist` have none. The original's `Pad` of its domain reads the pads only from data that is not
//! stored raw; the weights of a model file are always raw, so it never infers a shape, as the original does with any
//! exported model.

use crate::schema::standard::nn::inference::conv_pool_shape;
use crate::shape::symbolic::{self, fail, fail_type};
use crate::shape::{ConstData, DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, _since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match name {
        "Gelu" | "BiasGelu" | "QuickGelu" => first_input,
        "Inverse" => inverse,
        "Trilu" => trilu,
        "FusedConv" => fused_conv,
        "FusedGemm" => fused_gemm,
        "ExpandDims" => expand_dims,
        "MatMulInteger16" => matmul_integer16,
        "TransposeMatMul" | "FusedMatMul" => fused_matmul,
        "GatherND" => gather_nd,
        "Pad" => pad,
        "Unique" => unique,
        "Range" => range,
        "LayerNormalization" => layer_normalization,
        "SimplifiedLayerNormalization" => simplified_layer_normalization,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

fn first_input(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()
}

fn inverse(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if let Some(shape) = ctx.optional_input_shape(0) {
        let rank = shape.len();
        if rank < 2 {
            return Err(fail("Input rank must be >= 2."));
        }
        if let (Some(w), Some(h)) =
            (symbolic::value(&shape[rank - 1]), symbolic::value(&shape[rank - 2]))
            && w != h
        {
            return Err(fail(format!(
                "The inner-most 2 dimensions must have the same size (mat_w:{w} != mat_h:{h})."
            )));
        }
        ctx.propagate_shape(0, 0);
    }
    Ok(())
}

fn trilu(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if let Some(shape) = ctx.optional_input_shape(0) {
        if shape.len() < 2 {
            return Err(fail("Input rank must be >= 2."));
        }
        ctx.propagate_shape(0, 0);
    }
    Ok(())
}

fn fused_conv(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    conv_pool_shape(ctx, true, false, 0, 1)
}

fn fused_gemm(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(2) {
        return Ok(());
    }
    let ta = ctx.attr_int("transA", 0) != 0;
    let tb = ctx.attr_int("transB", 0) != 0;
    let a = ctx.input_shape(0)?.to_vec();
    let b = ctx.input_shape(1)?.to_vec();
    if a.len() != 2 {
        return Err(fail("First input does not have rank 2"));
    }
    if b.len() != 2 {
        return Err(fail("Second input does not have rank 2"));
    }
    ctx.set_shape(0, vec![a[usize::from(ta)].clone(), b[usize::from(!tb)].clone()]);
    Ok(())
}

/// The one element of a scalar of `int32`, as the original's `ParseScalar` reads it.
fn int32_scalar(d: &ConstData<'_>) -> Option<i64> {
    if d.dtype != DataType::I32 || !d.dims.is_empty() {
        return None;
    }
    d.ints().and_then(|v| v.first().copied())
}

fn expand_dims(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let Some(shape) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) else { return Ok(()) };
    let Some(data) = ctx.input_data(1) else { return Ok(()) };
    let axis = int32_scalar(&data)
        .ok_or_else(|| fail("Input axis must be a single int32 scalar initializer"))?;
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    if axis > rank || axis < -rank - 1 {
        return Err(fail(format!("Input axis is invalid: {axis}")));
    }
    let pos = usize::try_from(if axis >= 0 { axis } else { rank + axis + 1 }).unwrap_or(0);
    let mut out = shape;
    out.insert(pos, Dim::Value(1));
    ctx.set_shape(0, out);
    Ok(())
}

fn matmul_integer16(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.input_type(0).is_none() || ctx.input_type(1).is_none() {
        return Err(fail_type(
            "inputs are expected to have tensor type and output type should not be null.",
        ));
    }
    ctx.set_elem(0, DataType::I32)?;
    crate::schema::standard::math::inference::matmul_shape(ctx, 0, 1)
}

/// One operand of `FusedMatMul` with its batch and matrix transpositions applied.
fn fused_operand(raw: &[Dim], trans: bool, trans_batch: bool) -> Vec<Dim> {
    let rank = raw.len();
    if rank == 1 {
        return raw.to_vec();
    }
    let (start, end) = if trans_batch { (1, rank - 1) } else { (0, rank - 2) };
    let mut out = raw[start..end].to_vec();
    let row = if trans_batch { 0 } else { rank - 2 };
    let (first, second) = if trans { (rank - 1, row) } else { (row, rank - 1) };
    out.push(raw[first].clone());
    out.push(raw[second].clone());
    out
}

fn fused_matmul(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let (Some(a), Some(b)) = (
        ctx.optional_input_shape(0).map(<[Dim]>::to_vec),
        ctx.optional_input_shape(1).map(<[Dim]>::to_vec),
    ) else {
        return Ok(());
    };
    if a.is_empty() || b.is_empty() {
        return Err(fail("Input tensors of wrong rank (0)."));
    }
    let ta = ctx.attr_int("transA", 0) != 0 && a.len() != 1;
    let tb = ctx.attr_int("transB", 0) != 0 && b.len() != 1;
    let s0 = fused_operand(&a, ta, ctx.attr_int("transBatchA", 0) != 0);
    let s1 = fused_operand(&b, tb, ctx.attr_int("transBatchB", 0) != 0);
    let left = if s0.len() == 1 { vec![Dim::Value(1), s0[0].clone()] } else { s0.clone() };
    let right = if s1.len() == 1 { vec![s1[0].clone(), Dim::Value(1)] } else { s1.clone() };
    if let (Some(l), Some(r)) =
        (symbolic::value(&left[left.len() - 1]), symbolic::value(&right[right.len() - 2]))
        && l != r
    {
        return Err(fail("Incompatible dimensions for matrix multiplication"));
    }
    let mut out = symbolic::broadcast(&[&left[..left.len() - 2], &right[..right.len() - 2]])?;
    if s0.len() != 1 {
        out.push(left[left.len() - 2].clone());
    }
    if s1.len() != 1 {
        out.push(right[right.len() - 1].clone());
    }
    ctx.set_shape(0, out);
    Ok(())
}

fn gather_nd(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(2) {
        return Ok(());
    }
    let data = ctx.input_shape(0)?.to_vec();
    let indices = ctx.input_shape(1)?.to_vec();
    if data.is_empty() || indices.is_empty() {
        return Err(fail("both data and indices tensor need to have rank larger than zero."));
    }
    // The original reads the last dimension's size as zero when it is not a number.
    let last = symbolic::value(&indices[indices.len() - 1]).unwrap_or(0);
    if last > i64::try_from(data.len()).unwrap_or(i64::MAX) {
        return Err(fail("last dimension of indices must not be larger and rank of data tensor"));
    }
    let mut out = indices[..indices.len() - 1].to_vec();
    out.extend(data[usize::try_from(last).unwrap_or(0)..].iter().cloned());
    ctx.set_shape(0, out);
    Ok(())
}

fn pad(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let rank = ctx.input_shape(0)?.len();
    match ctx.input_data(1) {
        Some(pads) => {
            let first =
                ctx.optional_input_shape(1).and_then(|s| s.first()).and_then(symbolic::value);
            if (pads.dims.len() != 1 && pads.dims.len() != 2)
                || (pads.dims.len() == 2 && first.unwrap_or(0) != 1)
                || pads.dtype != DataType::I64
            {
                return Err(fail(
                    "'pads' input must be a 1D (shape: [input_rank]) or 2D tensor (shape: [1, input_rank]) of type \
                     int64",
                ));
            }
        }
        None => ctx.set_shape(0, vec![Dim::Unknown; rank]),
    }
    Ok(())
}

fn unique(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    ctx.set_elem(1, DataType::I64)?;
    ctx.set_elem(2, DataType::I64)?;
    ctx.set_shape(0, vec![Dim::Unknown]);
    ctx.set_shape(2, vec![Dim::Unknown]);
    if ctx.has_n_input_shapes(1) {
        ctx.propagate_shape(0, 1);
    }
    Ok(())
}

fn range(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let mut dim = Dim::Unknown;
    let n = ctx.num_inputs();
    let (start, limit) = (ctx.input_data(0), ctx.input_data(1));
    let delta = if n > 2 { ctx.input_data(2) } else { None };
    if let (Some(start), Some(limit), true) = (start, limit, n == 2 || delta.is_some()) {
        let dtype = ctx.input_elem(0)?;
        if !matches!(
            dtype,
            DataType::F32 | DataType::I32 | DataType::I64 | DataType::I16 | DataType::F64
        ) {
            return Err(fail(format!("Unsupported type:{}", dtype.format_code())));
        }
        let first = |d: &ConstData<'_>| {
            d.numbers().and_then(|v| v.first().copied()).ok_or_else(|| {
                fail("Range: raw_data size is smaller than the element size for the given data type.")
            })
        };
        let (s, l) = (first(&start)?, first(&limit)?);
        let d = match &delta {
            Some(d) => first(d)?,
            None => 1.0,
        };
        if d == 0.0 {
            return Err(fail("delta in Range operator can not be zero!"));
        }
        let count = ((l - s) / d).ceil();
        if !count.is_finite() {
            return Err(fail("Range: the computed number of elements is not a finite value."));
        }
        if count >= 9_223_372_036_854_775_808.0 {
            return Err(fail(
                "Range: the computed number of elements exceeds the supported range.",
            ));
        }
        dim = symbolic::dim(if count <= 0.0 { 0 } else { count as i64 });
    }
    ctx.set_shape(0, vec![dim]);
    Ok(())
}

/// The axis made positive, as the original's `HandleNegativeAxis` checks it.
fn handle_negative_axis(axis: i64, rank: i64) -> Result<i64, InferenceFailure> {
    if axis < -rank || axis > rank - 1 {
        return Err(fail(format!("axis {axis} is not in valid range [-{rank},{}]", rank - 1)));
    }
    Ok(if axis < 0 { axis + rank } else { axis })
}

fn layer_normalization(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(1, 0)?;
    let stash = ctx.attr_int("stash_type", i64::from(DataType::F32.format_code()));
    for o in 1..ctx.num_outputs().min(3) {
        ctx.set_elem_code(o, stash)?;
    }
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let axis = usize::try_from(handle_negative_axis(ctx.attr_int("axis", -1), rank)?).unwrap_or(0);
    let mut saved = shape;
    for d in saved.iter_mut().skip(axis) {
        *d = Dim::Value(1);
    }
    for o in 1..ctx.num_outputs().min(3) {
        ctx.set_shape(o, saved.clone());
    }
    Ok(())
}

fn simplified_layer_normalization(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(1, 0)?;
    let stash = ctx.attr_int("stash_type", i64::from(DataType::F32.format_code()));
    if ctx.num_outputs() > 1 {
        ctx.set_elem_code(1, stash)?;
    }
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let axis = usize::try_from(handle_negative_axis(ctx.attr_int("axis", -1), rank)?).unwrap_or(0);
    if ctx.num_outputs() > 1 {
        let mut saved = shape;
        saved[axis] = Dim::Value(1);
        ctx.set_shape(1, saved);
    }
    Ok(())
}
