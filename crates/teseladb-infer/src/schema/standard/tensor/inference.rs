// Origin: 416797c318ff768312171308af1b8b86888be2cd5f5826abd4e264e13e2f98cd
// Origin: 9eae0f2316fa0b82d39d889f77a32d7111e01e658d2d0d65ec8d31f09e9e3306
// Origin: 30100f1cdfec092030571342864d9376990c054748c2ca5094ad2698e2aa246d
// Origin: 18b680ff4557a80b9388ab42c241828a1521a6cb56214fa7fb308082dbd973de
//! The inference functions of the family `tensor`, from its schemas of the format, version by version.

use crate::shape::data_propagation as dp;
use crate::shape::symbolic::{self, fail, fail_type, merge_dim};
use crate::shape::{
    DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn, ShapeValue,
};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match (name, since) {
        ("Cast", _) => cast,
        ("CastLike", _) => cast_like,
        ("Identity", _) => identity,
        ("Reshape", 5 | 13) => reshape_5,
        ("Reshape", _) => reshape_14,
        ("Shape", 1 | 13) => shape_1,
        ("Shape", _) => shape_15,
        ("Size", _) => size,
        ("Concat", 4) => concat_4,
        ("Concat", _) => concat_11,
        ("Split", 2 | 11) => split_2,
        ("Split", 13) => split_13,
        ("Split", _) => split_18,
        ("Transpose", _) => transpose,
        ("Gather", _) => gather,
        ("Squeeze", 1) => squeeze_1,
        ("Squeeze", 11) => squeeze_11,
        ("Squeeze", _) => squeeze_13,
        ("Unsqueeze", 1) => unsqueeze_1,
        ("Unsqueeze", 11) => unsqueeze_11,
        ("Unsqueeze", _) => unsqueeze_13,
        ("Slice", 1) => slice_1,
        ("Slice", 10 | 11) => slice_10,
        ("Slice", _) => slice_13,
        ("BitCast", _) => bit_cast,
        ("Compress", _) => compress,
        ("GatherElements", _) => gather_elements,
        ("GatherND", _) => gather_nd,
        ("IsInf" | "IsNaN", _) => is_inf,
        ("NonZero", _) => non_zero,
        ("OneHot", _) => one_hot,
        ("Pad", 2) => pad_2,
        ("Pad", 11 | 13) => pad_11,
        ("Pad", _) => pad_18,
        ("ReverseSequence", _) => reverse_sequence,
        ("Scatter" | "ScatterElements" | "ScatterND", _) => identity,
        ("TensorScatter", _) => tensor_scatter,
        ("Tile", _) => tile,
        ("Trilu", _) => trilu,
        ("Unique", _) => unique,
        ("Where", _) => where_,
        _ => return None,
    };
    Some(f)
}

fn bit_cast(ctx: Ctx<'_, '_, '_>) -> Res {
    if let (Some(input), Some(to)) = (ctx.input_type(0).and_then(|t| t.elem), ctx.attribute("to")) {
        let bits = |t: DataType| t.size() * 8;
        let to = to.as_int().unwrap_or(0);
        if let Ok(out) = DataType::from_format_code(i32::try_from(to).unwrap_or(0))
            && bits(input) != bits(out)
        {
            return Err(fail(format!(
                "BitCast requires input and output types to have the same bit-width, but input type has {} bits \
                 and output type has {} bits.",
                bits(input),
                bits(out)
            )));
        }
    }
    cast(ctx)
}

fn compress(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let axis = ctx.attribute("axis").and_then(|a| a.as_int());
    if let Some(shape) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) {
        let r = i64::try_from(shape.len()).unwrap_or(i64::MAX);
        if r < 1 {
            return Err(fail("Indices tensor must have rank >= 1"));
        }
        if let Some(axis) = axis {
            if axis < -r || axis >= r {
                return Err(fail("'axis' must be in [-rank(indices), rank(indices)-1]"));
            }
            let axis = usize::try_from(if axis < 0 { axis + r } else { axis }).unwrap_or(0);
            let mut out = shape;
            out[axis] = Dim::Unknown;
            ctx.set_shape(0, out);
        }
    }
    if axis.is_none() {
        ctx.set_shape(0, vec![Dim::Unknown]);
    }
    Ok(())
}

fn gather_elements(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if ctx.has_input_shape(1) {
        ctx.propagate_shape(1, 0);
    }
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
        return Err(fail(
            "Both `data` and `indices` input tensors in GatherND op need to have rank larger than 0.",
        ));
    }
    let Some(last) = symbolic::value(&indices[indices.len() - 1]) else { return Ok(()) };
    let last = last + ctx.attr_int("batch_dims", 0);
    if last > i64::try_from(data.len()).unwrap_or(i64::MAX) {
        return Err(fail(
            "Last dimension of `indices` input tensor in GatherND op must not be larger than the rank of `data` tensor",
        ));
    }
    let mut out = indices[..indices.len() - 1].to_vec();
    out.extend(data[usize::try_from(last).unwrap_or(0)..].iter().cloned());
    ctx.set_shape(0, out);
    Ok(())
}

fn is_inf(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::Bool)?;
    if ctx.has_input_shape(0) {
        ctx.propagate_shape(0, 0);
    }
    Ok(())
}

fn non_zero(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::I64)?;
    let rank = ctx.optional_input_shape(0).map_or(Dim::Unknown, |s| Dim::Value(s.len()));
    ctx.set_shape(0, vec![rank, Dim::Unknown]);
    Ok(())
}

fn one_hot(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.num_inputs() != 3 {
        return Err(fail_type("OneHot node must have three inputs."));
    }
    let mut depth = None;
    if ctx.has_input_shape(1) {
        let depth_shape = ctx.input_shape(1)?.to_vec();
        if let Some(d) = ctx.input_data(1) {
            depth = match d.dtype {
                DataType::I64 | DataType::I32 => d.ints().and_then(|v| v.first().copied()),
                DataType::F32 => d.numbers().and_then(|v| v.first().map(|x| *x as i64)),
                _ => None,
            };
        }
        if depth_shape.len() > 1 {
            return Err(fail_type("Input 'depth' must be a scalar or rank 1 tensor."));
        }
        if depth_shape.len() == 1 && symbolic::value(&depth_shape[0]).is_some_and(|v| v != 1) {
            return Err(fail_type("Input 'depth' must have exactly one element."));
        }
    }
    if ctx.has_input_shape(2) {
        let values = ctx.input_shape(2)?.to_vec();
        if values.len() != 1 {
            return Err(fail_type("Input 'values' must be rank 1 tensor."));
        }
        if symbolic::value(&values[0]).is_some_and(|v| v != 2) {
            return Err(fail_type("Input 'values' must have exactly two elements."));
        }
    }
    ctx.propagate_elem(2, 0)?;
    let Some(indices) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) else { return Ok(()) };
    if indices.is_empty() {
        return Err(fail("Indices tensor must have rank >= 1"));
    }
    let out_rank = i64::try_from(indices.len() + 1).unwrap_or(i64::MAX);
    let axis = ctx.attr_int("axis", -1);
    if axis < -out_rank || axis >= out_rank {
        return Err(fail("'axis' must be in [-rank(indices), rank(indices)-1]"));
    }
    let axis = usize::try_from(if axis < 0 { axis + out_rank } else { axis }).unwrap_or(0);
    let mut out = indices;
    out.insert(axis, depth.map_or(Dim::Unknown, symbolic::dim));
    ctx.set_shape(0, out);
    Ok(())
}

/// The output of `Pad` for pads of every axis in order: a padded dimension of a number grows by its pads, an unknown
/// one keeps itself where the pads add up to zero.
fn padded(shape: &[Dim], axes: &[usize], pads: &[i64], keep_names: bool) -> Vec<Dim> {
    let n = axes.len();
    let mut out: Vec<Dim> = shape
        .iter()
        .map(|d| match d {
            Dim::Value(_) => d.clone(),
            _ if keep_names => d.clone(),
            _ => Dim::Unknown,
        })
        .collect();
    for (i, &axis) in axes.iter().enumerate() {
        let total = pads[i] + pads[n + i];
        out[axis] = match symbolic::value(&shape[axis]) {
            Some(v) => symbolic::dim(v + total),
            None if total == 0 => shape[axis].clone(),
            None => Dim::Unknown,
        };
    }
    out
}

fn pad_2(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let pads = ctx.attr_ints("pads").ok_or_else(|| fail("Attribute value for pads is required"))?;
    if pads.len() != shape.len() * 2 {
        return Err(fail("Attribute pads has incorrect length"));
    }
    let axes: Vec<usize> = (0..shape.len()).collect();
    ctx.set_shape(0, padded(&shape, &axes, &pads, false));
    Ok(())
}

/// The pads of `Pad` from 11: a constant one-dimensional tensor of `int64`.
fn pads_input(
    ctx: &InferenceContext<'_, '_>,
    what: &str,
) -> Result<Option<Vec<i64>>, InferenceFailure> {
    let Some(d) = ctx.input_data(1) else { return Ok(None) };
    if d.dims.len() != 1 || d.dtype != DataType::I64 {
        return Err(fail(format!(
            "'pads' input must be a 1D (shape: [2 * {what}]) tensor of type int64"
        )));
    }
    Ok(d.ints())
}

fn pad_11(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let Some(pads) = pads_input(ctx, "input_rank")? else {
        ctx.set_shape(0, vec![Dim::Unknown; shape.len()]);
        return Ok(());
    };
    if pads.len() != 2 * shape.len() {
        return Err(fail("Pads has incorrect number of values"));
    }
    let axes: Vec<usize> = (0..shape.len()).collect();
    ctx.set_shape(0, padded(&shape, &axes, &pads, false));
    Ok(())
}

fn pad_18(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let rank = shape.len();
    let axes: Vec<i64> = if ctx.has_input_shape(3) {
        let Some(axes) = ctx.input_ints(3)? else { return Ok(()) };
        check_axes_range(&axes, rank)?;
        let axes = adjust_negative_axes(&axes, rank);
        check_duplicate_axes(&axes, rank)?;
        axes
    } else {
        (0..rank).map(|i| i64::try_from(i).unwrap_or(0)).collect()
    };
    let axes: Vec<usize> = axes.iter().map(|&a| usize::try_from(a).unwrap_or(0)).collect();
    let pads = if axes.is_empty() { None } else { pads_input(ctx, "num_axes")? };
    let Some(pads) = pads else {
        ctx.set_shape(0, vec![Dim::Unknown; rank]);
        return Ok(());
    };
    if pads.len() != 2 * axes.len() {
        return Err(fail(format!(
            "Pads has incorrect number of values. Expected 2 * {} values. Got {} values.",
            axes.len(),
            pads.len()
        )));
    }
    ctx.set_shape(0, padded(&shape, &axes, &pads, false));
    Ok(())
}

fn reverse_sequence(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(2) {
        return Ok(());
    }
    if ctx.input_shape(0)?.len() < 2 {
        return Err(fail("'input' must have rank >= 2"));
    }
    if ctx.input_shape(1)?.len() != 1 {
        return Err(fail("'sequence_lens' must have rank of 1"));
    }
    ctx.propagate_shape(0, 0);
    Ok(())
}

/// Unifies dimension `index` of input `i`, when its shape is known, into `dim`.
pub(crate) fn unify_input_dim(
    ctx: &InferenceContext<'_, '_>,
    i: usize,
    index: usize,
    dim: &mut Dim,
) -> Res {
    let Some(shape) = ctx.optional_input_shape(i) else { return Ok(()) };
    let Some(d) = shape.get(index) else {
        return Err(fail(format!(
            "Input {i} expected to have rank >{index} but has rank {} in {}.",
            shape.len(),
            ctx.display_name()
        )));
    };
    symbolic::unify_dim(d, dim)
}

fn tensor_scatter(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if ctx.has_input_shape(0) && ctx.has_input_shape(1) {
        let rank = ctx.input_shape(0)?.len();
        let update_rank = ctx.input_shape(1)?.len();
        if rank != update_rank {
            return Err(fail(format!(
                "past_cache and update must have the same rank. past_cache_rank={rank}, update_rank={update_rank}"
            )));
        }
        let r = i64::try_from(rank).unwrap_or(i64::MAX);
        let mut axis = ctx.attr_int("axis", -2);
        if axis < 0 {
            axis += r;
        }
        if axis <= 0 || axis >= r {
            return Err(fail(format!("axis {axis} is out of range for rank {rank}")));
        }
        for i in 0..rank {
            if i64::try_from(i).ok() != Some(axis) {
                let mut dim = Dim::Unknown;
                unify_input_dim(ctx, 0, i, &mut dim)?;
                unify_input_dim(ctx, 1, i, &mut dim)?;
            }
        }
        if ctx.has_input_shape(2) {
            ctx.check_input_rank(2, 1)?;
            let mut batch = Dim::Unknown;
            unify_input_dim(ctx, 0, 0, &mut batch)?;
            unify_input_dim(ctx, 2, 0, &mut batch)?;
        }
    }
    if ctx.has_n_input_shapes(1) {
        ctx.propagate_shape(0, 0);
    }
    Ok(())
}

fn tile(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    if let (Some(repeats), true) = (ctx.input_data(1), ctx.has_n_input_shapes(2)) {
        if ctx.input_shape(1)?.len() != 1 || repeats.dtype != DataType::I64 {
            return Err(fail("'Repeats' input must be 1D tensor of type int64"));
        }
        let repeats = repeats.ints().unwrap_or_default();
        if repeats.len() != shape.len() {
            return Err(fail(
                "'Repeats' input has incorrect number of values. The number of values in 'repeats' must be equal \
                 to the number of input dimensions.",
            ));
        }
        let out = shape
            .iter()
            .zip(&repeats)
            .map(|(d, &r)| {
                symbolic::value(d).map_or(Dim::Unknown, |v| symbolic::dim(v.saturating_mul(r)))
            })
            .collect();
        ctx.set_shape(0, out);
    } else {
        ctx.set_shape(0, vec![Dim::Unknown; shape.len()]);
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

fn unique(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    for o in 1..ctx.num_outputs().min(4) {
        ctx.set_elem(o, DataType::I64)?;
        ctx.set_shape(o, vec![Dim::Unknown]);
    }
    let Some(axis) = ctx.attribute("axis").and_then(|a| a.as_int()) else {
        ctx.set_shape(0, vec![Dim::Unknown]);
        return Ok(());
    };
    let Some(shape) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) else { return Ok(()) };
    let r = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let axis = if axis < 0 { axis + r } else { axis };
    if axis < 0 || axis >= r {
        return Err(fail("Invalid value for attribute axis"));
    }
    let mut out = shape;
    out[usize::try_from(axis).unwrap_or(0)] = Dim::Unknown;
    ctx.set_shape(0, out);
    Ok(())
}

fn where_(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(1, 0)?;
    if ctx.has_n_input_shapes(3) {
        let shapes: Vec<Vec<Dim>> =
            (0..3).filter_map(|i| ctx.optional_input_shape(i).map(<[Dim]>::to_vec)).collect();
        let refs: Vec<&[Dim]> = shapes.iter().map(Vec::as_slice).collect();
        let out = symbolic::broadcast(&refs)?;
        ctx.set_shape(0, out);
    }
    Ok(())
}

fn slice_1(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let (Some(mut starts), Some(mut ends)) = (ctx.attr_ints("starts"), ctx.attr_ints("ends"))
    else {
        return Err(fail("Incorrect or missing attribute value for starts and ends"));
    };
    if starts.len() != ends.len() {
        return Err(fail("Incorrect or missing attribute value for starts and ends"));
    }
    let axes = match ctx.attr_ints("axes") {
        None => (0..starts.len()).map(|i| i64::try_from(i).unwrap_or(0)).collect(),
        Some(a) if a.len() != starts.len() => {
            return Err(fail("Attribute axes has incorrect length"));
        }
        Some(a) if !a.is_sorted() => return Ok(()),
        Some(a) => a,
    };
    let shape = ctx.input_shape(0)?.to_vec();
    if axes.iter().any(|&a| a < 0) {
        ctx.set_shape(0, vec![Dim::Unknown; shape.len()]);
        return Ok(());
    }
    let mut out = Vec::with_capacity(shape.len());
    let mut j = 0;
    for (i, d) in shape.iter().enumerate() {
        if j < axes.len() && usize::try_from(axes[j]).ok() == Some(i) {
            let mut nd = Dim::Unknown;
            if let Some(v) = symbolic::value(d) {
                if starts[j] < 0 {
                    starts[j] += v;
                }
                if ends[j] < 0 {
                    ends[j] += v;
                }
                if starts[j] >= 0 && ends[j] >= 0 {
                    let n = v.min(ends[j]) - starts[j];
                    if n >= 0 {
                        nd = symbolic::dim(n);
                    }
                }
            }
            out.push(nd);
            j += 1;
        } else {
            out.push(d.clone());
        }
    }
    ctx.set_shape(0, out);
    Ok(())
}

/// The data of an input of `Slice` as integers of 32 or 64 bits.
fn slice_ints(ctx: &InferenceContext<'_, '_>, i: usize) -> Result<Vec<i64>, InferenceFailure> {
    ctx.input_data(i).and_then(|d| d.ints()).ok_or_else(|| {
        fail("Only supports `int32_t` or `int64_t` inputs for starts/ends/axes/steps")
    })
}

/// The shape and the constant inputs of a `Slice` from 10.
struct SliceInputs {
    shape: Vec<Dim>,
    starts: Vec<i64>,
    ends: Vec<i64>,
    axes: Option<Vec<i64>>,
    steps: Option<Vec<i64>>,
}

/// The common start of `Slice` from 10: `None` when an input it needs has no data, and then the output has the
/// input's rank with every size unknown.
fn slice_inputs(ctx: Ctx<'_, '_, '_>) -> Result<Option<SliceInputs>, InferenceFailure> {
    let n = ctx.num_inputs();
    if !(3..=5).contains(&n) {
        return Err(fail_type("Slice op must have either three, four or five inputs."));
    }
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(None);
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let missing = |i: usize| ctx.input_data(i).is_none();
    if missing(1)
        || missing(2)
        || (ctx.has_input_shape(3) && missing(3))
        || (ctx.has_input_shape(4) && missing(4))
    {
        ctx.set_shape(0, vec![Dim::Unknown; shape.len()]);
        return Ok(None);
    }
    let starts = slice_ints(ctx, 1)?;
    let ends = slice_ints(ctx, 2)?;
    if starts.len() != ends.len() {
        return Err(fail("Incorrect or missing input value for starts and ends"));
    }
    let axes = if ctx.has_input_shape(3) { Some(slice_ints(ctx, 3)?) } else { None };
    if axes.as_ref().is_some_and(|a| a.len() != starts.len()) {
        return Err(fail("Input axes has incorrect length"));
    }
    let steps = if ctx.has_input_shape(4) { Some(slice_ints(ctx, 4)?) } else { None };
    Ok(Some(SliceInputs { shape, starts, ends, axes, steps }))
}

fn slice_10(ctx: Ctx<'_, '_, '_>) -> Res {
    let Some(SliceInputs { shape, starts, ends, axes, steps }) = slice_inputs(ctx)? else {
        return Ok(());
    };
    let axes =
        axes.unwrap_or_else(|| (0..starts.len()).map(|i| i64::try_from(i).unwrap_or(0)).collect());
    let steps = steps.unwrap_or_else(|| vec![1; starts.len()]);
    if steps.len() != starts.len() {
        return Err(fail("Input steps has incorrect length"));
    }
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let mut out = shape.clone();
    let mut unique = std::collections::BTreeSet::new();
    for (k, &a) in axes.iter().enumerate() {
        let axis = if a < 0 { a + rank } else { a };
        if axis >= rank || axis < 0 {
            return Err(fail("Input axes has invalid data"));
        }
        if !unique.insert(axis) {
            return Err(fail("'axes' has duplicates"));
        }
        let axis = usize::try_from(axis).unwrap_or(0);
        let Some(v) = symbolic::value(&shape[axis]) else {
            out[axis] = Dim::Unknown;
            continue;
        };
        if v == 0 {
            out[axis] = Dim::Value(0);
            continue;
        }
        let step = steps[k];
        if step == 0 {
            return Err(fail("'step' cannot be 0"));
        }
        let start = if starts[k] < 0 { starts[k].saturating_add(v) } else { starts[k] };
        let start = if step < 0 { start.clamp(0, v - 1) } else { start.clamp(0, v) };
        let end = if ends[k] < 0 { ends[k].saturating_add(v) } else { ends[k] };
        let end = if step < 0 { end.clamp(-1, v) } else { end.clamp(0, v) };
        out[axis] = symbolic::dim(slice_len(start, end, step));
    }
    ctx.set_shape(0, out);
    Ok(())
}

/// The number of elements a slice takes: `ceil((end - start) / step)`, at least zero.
fn slice_len(start: i64, end: i64, step: i64) -> i64 {
    let d = end - start;
    let (q, r) = (d / step, d % step);
    let n = if r != 0 && ((r > 0) == (step > 0)) { q + 1 } else { q };
    n.max(0)
}

fn slice_13(ctx: Ctx<'_, '_, '_>) -> Res {
    let Some(SliceInputs { shape, starts, ends, axes, steps }) = slice_inputs(ctx)? else {
        return Ok(());
    };
    let rank = shape.len();
    let axes =
        axes.unwrap_or_else(|| (0..starts.len()).map(|i| i64::try_from(i).unwrap_or(0)).collect());
    check_axes_range(&axes, rank)?;
    let axes = adjust_negative_axes(&axes, rank);
    check_duplicate_axes(&axes, rank)?;
    let steps = steps.unwrap_or_else(|| vec![1; starts.len()]);
    if steps.len() != axes.len() {
        return Err(fail("Input steps has incorrect length"));
    }
    let mut out = shape.clone();
    for (k, &a) in axes.iter().enumerate() {
        let axis = usize::try_from(a).unwrap_or(0);
        let Some(v) = symbolic::value(&shape[axis]) else {
            out[axis] = Dim::Unknown;
            continue;
        };
        let (start, end) = dp::slice_bounds(v, starts[k], ends[k], steps[k])?;
        out[axis] = symbolic::dim(slice_len(start, end, steps[k]));
    }
    ctx.set_shape(0, out);
    Ok(())
}

/// Checks that each axis is in `[-rank, rank)`.
pub(crate) fn check_axes_range(axes: &[i64], rank: usize) -> Res {
    let r = i64::try_from(rank).unwrap_or(i64::MAX);
    match axes.iter().find(|&&a| a < -r || a > r - 1) {
        Some(a) => Err(fail(format!("Unexpected axis value: {a}. Expected range [{}, {r})", -r))),
        None => Ok(()),
    }
}

/// Each axis made positive against a rank.
pub(crate) fn adjust_negative_axes(axes: &[i64], rank: usize) -> Vec<i64> {
    let r = i64::try_from(rank).unwrap_or(i64::MAX);
    axes.iter().map(|&a| if a < 0 { a + r } else { a }).collect()
}

/// Checks that no axis is named twice, counting a negative one by its place.
pub(crate) fn check_duplicate_axes(axes: &[i64], rank: usize) -> Res {
    let mut seen = vec![false; rank];
    for (&a, &p) in axes.iter().zip(&adjust_negative_axes(axes, rank)) {
        let slot = usize::try_from(p).ok().and_then(|p| seen.get_mut(p));
        match slot {
            Some(s) if *s => return Err(fail(format!("Axis {a} is referred to more than once."))),
            Some(s) => *s = true,
            None => {}
        }
    }
    Ok(())
}

/// The shape each output of `Split` gets: the input's, with the split axis of the given size or unknown.
fn split_outputs(ctx: Ctx<'_, '_, '_>, shape: &[Dim], axis: usize, split: Option<&[i64]>) {
    for o in 0..ctx.num_outputs() {
        let mut s = shape.to_vec();
        s[axis] = split.map_or(Dim::Unknown, |sp| symbolic::dim(sp[o]));
        ctx.set_shape(o, s);
    }
}

/// The common start of `Split`: element types, the input shape and the axis; `None` when the shape is unknown or the
/// split dimension is not a number (then every output takes the shape with that dimension unknown).
fn split_start(ctx: Ctx<'_, '_, '_>) -> Result<Option<(Vec<Dim>, usize, i64)>, InferenceFailure> {
    for o in 0..ctx.num_outputs() {
        ctx.propagate_elem(0, o)?;
    }
    if !ctx.has_n_input_shapes(1) {
        return Ok(None);
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let axis = ctx.attr_int("axis", 0);
    if axis < -rank || axis >= rank {
        return Err(fail_type(format!(
            "Invalid value of attribute 'axis'. Rank={rank} Value={axis}"
        )));
    }
    let axis = usize::try_from(if axis < 0 { axis + rank } else { axis }).unwrap_or(0);
    match symbolic::value(&shape[axis]) {
        Some(v) => Ok(Some((shape, axis, v))),
        None => {
            split_outputs(ctx, &shape, axis, None);
            Ok(None)
        }
    }
}

fn check_split(ctx: &InferenceContext<'_, '_>, split: &[i64], total: i64) -> Res {
    if split.len() != ctx.num_outputs() {
        return Err(fail(format!(
            "Mismatch between number of splits ({}) and outputs ({})",
            split.len(),
            ctx.num_outputs()
        )));
    }
    let sum: i64 = split.iter().sum();
    if sum != total {
        return Err(fail(format!(
            "Mismatch between the sum of 'split' ({sum}) and the split dimension of the input ({total})"
        )));
    }
    Ok(())
}

fn even_split(ctx: &InferenceContext<'_, '_>, total: i64) -> Result<Vec<i64>, InferenceFailure> {
    let n = i64::try_from(ctx.num_outputs()).unwrap_or(i64::MAX);
    if n == 0 || total % n != 0 {
        return Err(fail("The input is not evenly splittable"));
    }
    Ok(vec![total / n; ctx.num_outputs()])
}

fn split_2(ctx: Ctx<'_, '_, '_>) -> Res {
    let Some((shape, axis, total)) = split_start(ctx)? else { return Ok(()) };
    let split = match ctx.attr_ints("split") {
        Some(split) => {
            check_split(ctx, &split, total)?;
            split
        }
        None => even_split(ctx, total)?,
    };
    split_outputs(ctx, &shape, axis, Some(&split));
    Ok(())
}

fn split_13(ctx: Ctx<'_, '_, '_>) -> Res {
    let Some((shape, axis, total)) = split_start(ctx)? else { return Ok(()) };
    let split = if ctx.num_inputs() == 2 && ctx.input_type(1).is_some() {
        let Some(split) = ctx.input_ints(1)? else { return Ok(()) };
        check_split(ctx, &split, total)?;
        split
    } else {
        even_split(ctx, total)?
    };
    split_outputs(ctx, &shape, axis, Some(&split));
    Ok(())
}

fn split_18(ctx: Ctx<'_, '_, '_>) -> Res {
    let Some((shape, axis, total)) = split_start(ctx)? else { return Ok(()) };
    let num_outputs = ctx.attribute("num_outputs").and_then(|a| a.as_int());
    if ctx.has_input(1) && num_outputs.is_some() {
        return Err(fail("Both 'split' input and 'num_outputs' attribute were given"));
    }
    let split = if ctx.has_input(1) {
        let Some(split) = ctx.input_ints(1)? else { return Ok(()) };
        check_split(ctx, &split, total)?;
        split
    } else {
        let n = num_outputs.ok_or_else(|| {
            fail("Neither 'split' input nor 'num_outputs' attribute has been given")
        })?;
        if n < 1 {
            return Err(fail("Attribute `num_outputs` value cannot be lower than 1"));
        }
        let count = usize::try_from(n).unwrap_or(0);
        if total % n == 0 {
            vec![total / n; count]
        } else {
            let chunk = total / n + 1;
            let mut split = vec![chunk; count - 1];
            split.push(total - chunk * (n - 1));
            split
        }
    };
    if split.len() < ctx.num_outputs() {
        return Err(fail(format!(
            "Mismatch between number of splits ({}) and outputs ({})",
            split.len(),
            ctx.num_outputs()
        )));
    }
    split_outputs(ctx, &shape, axis, Some(&split));
    Ok(())
}

fn transpose(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let rank = shape.len();
    let perm = match ctx.attr_ints("perm") {
        None => (0..rank).rev().map(|i| i64::try_from(i).unwrap_or(0)).collect(),
        Some(perm) => {
            let mut seen = vec![false; rank];
            for &p in &perm {
                let Some(slot) = usize::try_from(p).ok().and_then(|p| seen.get_mut(p)) else {
                    let list = perm.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
                    let dims = shape.iter().map(|d| symbolic::value(d).unwrap_or(0).to_string());
                    let dims = dims.collect::<Vec<_>>().join(", ");
                    let tail = if rank > 0 { format!("{dims}}}") } else { String::new() };
                    return Err(fail_type(format!(
                        "Invalid attribute perm {{{list}}}, input shape = {{{tail}"
                    )));
                };
                if *slot {
                    return Err(fail_type(format!(
                        "Attribute perm for Transpose has repeated value: {p}"
                    )));
                }
                *slot = true;
            }
            perm
        }
    };
    let out = perm.iter().map(|&p| shape[usize::try_from(p).unwrap_or(0)].clone()).collect();
    ctx.set_shape(0, out);
    Ok(())
}

fn gather(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(2) {
        return Ok(());
    }
    let data = ctx.input_shape(0)?.to_vec();
    let indices = ctx.input_shape(1)?.to_vec();
    let r = i64::try_from(data.len()).unwrap_or(i64::MAX);
    if r < 1 {
        return Err(fail("data tensor must have rank >= 1"));
    }
    let axis = ctx.attr_int("axis", 0);
    if axis < -r || axis >= r {
        return Err(fail("axis must be in [-r, r-1]"));
    }
    let axis = usize::try_from(if axis < 0 { axis + r } else { axis }).unwrap_or(0);
    let mut out = data[..axis].to_vec();
    out.extend(indices.iter().cloned());
    out.extend(data[axis + 1..].iter().cloned());
    ctx.set_shape(0, out);
    Ok(())
}

/// The dimensions of a shape without those of the given axes, each checked to be 1 where it is a number.
fn squeezed(shape: &[Dim], axes: &[i64]) -> Result<Vec<Dim>, InferenceFailure> {
    let mut out = Vec::with_capacity(shape.len());
    for (i, d) in shape.iter().enumerate() {
        if axes.contains(&i64::try_from(i).unwrap_or(i64::MAX)) {
            if let Some(v) = symbolic::value(d).filter(|&v| v != 1) {
                return Err(fail(format!("Dimension of input {i} must be 1 instead of {v}")));
            }
        } else {
            out.push(d.clone());
        }
    }
    Ok(out)
}

/// The axes of size 1 of a shape whose every dimension is a number; `None` otherwise.
fn ones(shape: &[Dim]) -> Option<Vec<i64>> {
    let mut axes = Vec::new();
    for (i, d) in shape.iter().enumerate() {
        if symbolic::value(d)? == 1 {
            axes.push(i64::try_from(i).unwrap_or(i64::MAX));
        }
    }
    Some(axes)
}

fn squeeze_1(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let axes = match ctx.attr_ints("axes") {
        Some(a) => a,
        None => match ones(&shape) {
            Some(a) => a,
            None => return Ok(()),
        },
    };
    // The original walks the axes in their order against the dimensions, so only an ascending list squeezes.
    let mut out = Vec::new();
    let mut j = 0;
    for (i, d) in shape.iter().enumerate() {
        if axes.get(j) == Some(&i64::try_from(i).unwrap_or(i64::MAX)) {
            if let Some(v) = symbolic::value(d).filter(|&v| v != 1) {
                return Err(fail(format!("Dimension of input {i} must be 1 instead of {v}")));
            }
            j += 1;
        } else {
            out.push(d.clone());
        }
    }
    ctx.set_shape(0, out);
    Ok(())
}

fn squeeze_11(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let axes = match ctx.attr_ints("axes") {
        Some(a) => adjust_negative_axes(&a, shape.len()),
        None => match ones(&shape) {
            Some(a) => a,
            None => return Ok(()),
        },
    };
    let out = squeezed(&shape, &axes)?;
    ctx.set_shape(0, out);
    Ok(())
}

fn squeeze_13(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let axes = if ctx.num_inputs() == 2 && ctx.input_type(1).is_some() {
        let Some(axes) = ctx.input_ints(1)? else { return Ok(()) };
        check_axes_range(&axes, shape.len())?;
        adjust_negative_axes(&axes, shape.len())
    } else {
        match ones(&shape) {
            Some(a) => a,
            None => return Ok(()),
        }
    };
    let out = squeezed(&shape, &axes)?;
    ctx.set_shape(0, out);
    Ok(())
}

/// The shape with a dimension of 1 at each of the sorted output axes.
fn unsqueezed(shape: &[Dim], axes: &mut [i64]) -> Vec<Dim> {
    axes.sort_unstable();
    let mut out = Vec::with_capacity(shape.len() + axes.len());
    let mut j = 0;
    let fill = |out: &mut Vec<Dim>, j: &mut usize| {
        while *j < axes.len() && usize::try_from(axes[*j]).ok() == Some(out.len()) {
            out.push(Dim::Value(1));
            *j += 1;
        }
    };
    for d in shape {
        fill(&mut out, &mut j);
        out.push(d.clone());
    }
    fill(&mut out, &mut j);
    out
}

fn unsqueeze_1(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let Some(mut axes) = ctx.attr_ints("axes") else { return Ok(()) };
    let shape = ctx.input_shape(0)?.to_vec();
    ctx.set_shape(0, unsqueezed(&shape, &mut axes));
    Ok(())
}

fn unsqueeze_11(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let Some(axes) = ctx.attr_ints("axes") else { return Ok(()) };
    let mut seen = std::collections::BTreeSet::new();
    if axes.iter().any(|a| !seen.insert(*a)) {
        return Err(fail("'axes' attribute must not contain any duplicates"));
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let out_rank = shape.len() + axes.len();
    let r = i64::try_from(out_rank).unwrap_or(i64::MAX);
    if axes.iter().any(|&a| a < -r || a >= r) {
        return Err(fail("values in 'axes' are beyond the bounds of the computed output shape"));
    }
    let mut axes = adjust_negative_axes(&axes, out_rank);
    ctx.set_shape(0, unsqueezed(&shape, &mut axes));
    Ok(())
}

fn unsqueeze_13(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let Some(axes) = ctx.input_ints(1)? else { return Ok(()) };
    let shape = ctx.input_shape(0)?.to_vec();
    let out_rank = shape.len() + axes.len();
    check_axes_range(&axes, out_rank)?;
    let mut adjusted = adjust_negative_axes(&axes, out_rank);
    check_duplicate_axes(&axes, out_rank)?;
    ctx.set_shape(0, unsqueezed(&shape, &mut adjusted));
    Ok(())
}

/// The data propagation function of a version of an operator of the family.
pub(super) fn data_propagation(name: &str, since: i64) -> Option<DataPropagationFn> {
    let f: DataPropagationFn = match (name, since) {
        ("Cast", 13..) | ("Identity", _) => dp::pass_through,
        ("Shape", _) => dp::shape,
        ("Size", 13..) => dp::size,
        ("Concat", 13..) => dp::concat,
        ("Gather", _) => dp::gather,
        ("Squeeze", _) => dp::squeeze,
        ("Unsqueeze", _) => dp::unsqueeze,
        ("Slice", 13..) => dp::slice,
        _ => return None,
    };
    Some(f)
}

fn cast(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.elem_from_attribute("to", 0, None)?;
    if ctx.has_n_input_shapes(1) {
        ctx.propagate_shape(0, 0);
    }
    Ok(())
}

/// `CastLike`, every version: the element type of `target_type` and the shape of `input`.
fn cast_like(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(1, 0)?;
    if ctx.has_n_input_shapes(1) {
        ctx.propagate_shape(0, 0);
    }
    Ok(())
}

fn identity(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()
}

/// `Reshape` 5 and 13: the target shape only from a constant.
fn reshape_5(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let Some(target) = ctx.input_ints(1)? else { return Ok(()) };
    let target: Vec<ShapeValue> = target.into_iter().map(ShapeValue::Value).collect();
    reshape(ctx, &target, false, " dimensions", "")
}

/// `Reshape` from 14: the target shape from a constant, the data of shapes or its length, and `allowzero`.
fn reshape_14(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let Some(target) = ctx.shape_input(1)? else { return Ok(()) };
    let allowzero = ctx.attr_int("allowzero", 0) != 0;
    reshape(ctx, &target, allowzero, " dimensions.", ".")
}

fn reshape(
    ctx: Ctx<'_, '_, '_>,
    target: &[ShapeValue],
    allowzero: bool,
    multiple: &str,
    stop: &str,
) -> Res {
    let data = ctx.optional_input_shape(0).map(<[Dim]>::to_vec);
    let mut out = Vec::with_capacity(target.len());
    let mut negative_one: Option<usize> = None;
    let mut unresolved = vec![false; target.len()];
    let mut product: i64 = 1;
    let mut product_valid = true;
    let overflow = || fail("Dimension product overflow in Reshape");
    for (i, t) in target.iter().enumerate() {
        match t {
            ShapeValue::Param(p) => {
                out.push(Dim::Param(p.clone()));
                product_valid = false;
            }
            ShapeValue::Unknown => {
                out.push(Dim::Unknown);
                product_valid = false;
            }
            ShapeValue::Value(-1) => {
                if negative_one.is_some() {
                    return Err(fail(format!("Target shape may not have multiple -1{multiple}")));
                }
                negative_one = Some(i);
                out.push(Dim::Unknown);
            }
            ShapeValue::Value(0) if !allowzero => {
                unresolved[i] = true;
                let mut d = Dim::Unknown;
                if let Some(shape) = &data {
                    let input =
                        shape.get(i).ok_or_else(|| fail(format!("Invalid position of 0{stop}")))?;
                    match input {
                        Dim::Value(v) => {
                            let v = i64::try_from(*v).map_err(|_| overflow())?;
                            product = product.checked_mul(v).ok_or_else(overflow)?;
                            unresolved[i] = false;
                            d = input.clone();
                        }
                        Dim::Param(_) => d = input.clone(),
                        Dim::Unknown => {}
                    }
                }
                out.push(d);
            }
            &ShapeValue::Value(v) if v >= 0 => {
                product = product.checked_mul(v).ok_or_else(overflow)?;
                out.push(symbolic::dim(v));
            }
            ShapeValue::Value(v) => return Err(fail(format!("Invalid dimension value: {v}"))),
        }
    }
    if let (Some(n), true) = (negative_one, product_valid) {
        if product == 0 {
            return Err(fail(if stop.is_empty() {
                "Invalid Target shape product of 0".to_string()
            } else {
                "Invalid Target shape product of 0. Product cannot be 0 in combination with -1"
                    .to_string()
            }));
        }
        if let Some(shape) = &data {
            let mut input: i64 = 1;
            let mut valid = true;
            for (i, d) in shape.iter().enumerate() {
                match d {
                    Dim::Value(v) => {
                        let v = i64::try_from(*v).map_err(|_| overflow())?;
                        input = input.checked_mul(v).ok_or_else(overflow)?;
                    }
                    _ if unresolved.get(i).copied().unwrap_or(false) => {}
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                if input % product != 0 {
                    return Err(fail("Dimension could not be inferred: incompatible shapes"));
                }
                out[n] = symbolic::dim(input / product);
            }
        }
    }
    ctx.set_shape(0, out);
    Ok(())
}

/// The rank of input 0 as a number.
fn rank_of(ctx: &InferenceContext<'_, '_>, i: usize) -> Option<i64> {
    ctx.optional_input_shape(i).map(|s| i64::try_from(s.len()).unwrap_or(i64::MAX))
}

fn shape_1(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::I64)?;
    let len = if ctx.has_n_input_shapes(1) {
        rank_of(ctx, 0).map_or(Dim::Unknown, symbolic::dim)
    } else {
        Dim::Unknown
    };
    ctx.set_shape(0, vec![len]);
    Ok(())
}

fn shape_15(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::I64)?;
    let mut len = Dim::Unknown;
    if let (true, Some(rank)) = (ctx.has_n_input_shapes(1), rank_of(ctx, 0)) {
        let clamp = |v: i64| (if v < 0 { v + rank } else { v }).clamp(0, rank);
        let start = clamp(ctx.attr_int("start", 0));
        let end = clamp(ctx.attr_int("end", rank));
        len = symbolic::dim((end - start).max(0));
    }
    ctx.set_shape(0, vec![len]);
    Ok(())
}

fn size(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::I64)?;
    ctx.set_shape(0, Vec::new());
    Ok(())
}

/// The shapes of every input of a node, when all are known.
fn all_input_shapes(ctx: &InferenceContext<'_, '_>) -> Option<Vec<Vec<Dim>>> {
    (0..ctx.num_inputs()).map(|i| ctx.optional_input_shape(i).map(<[Dim]>::to_vec)).collect()
}

/// The axis of a `Concat`, which every version requires.
fn concat_axis(ctx: &InferenceContext<'_, '_>) -> Result<i64, InferenceFailure> {
    let axis = ctx.attribute("axis").ok_or_else(|| fail("Required attribute axis is missing"))?;
    Ok(axis.as_int().unwrap_or(0))
}

fn concat_4(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let n = ctx.num_inputs();
    if n < 1 || !ctx.has_n_input_shapes(n) {
        return Ok(());
    }
    let shapes = all_input_shapes(ctx).unwrap_or_default();
    let rank = i64::try_from(shapes[0].len()).unwrap_or(i64::MAX);
    let axis = concat_axis(ctx)?;
    if rank <= axis {
        return Err(fail("rank must be greater than axis"));
    }
    if axis < 0 {
        return Ok(());
    }
    concat_shapes(ctx, &shapes, usize::try_from(axis).unwrap_or(0), |_, _| {
        fail("All inputs to Concat must have same rank")
    })
}

fn concat_11(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let n = ctx.num_inputs();
    if n < 1 || !ctx.has_n_input_shapes(n) {
        return Ok(());
    }
    let shapes = all_input_shapes(ctx).unwrap_or_default();
    let rank = i64::try_from(shapes[0].len()).unwrap_or(i64::MAX);
    let axis = concat_axis(ctx)?;
    if axis < -rank || axis >= rank {
        return Err(fail("axis must be in [-rank, rank-1]."));
    }
    let axis = usize::try_from(if axis < 0 { axis + rank } else { axis }).unwrap_or(0);
    if n == 1 {
        ctx.propagate_shape(0, 0);
        return Ok(());
    }
    concat_shapes(ctx, &shapes, axis, |i, r| {
        fail(format!("All inputs to Concat must have same rank. Input {i} has rank {r} != {rank}"))
    })
}

fn concat_shapes(
    ctx: Ctx<'_, '_, '_>,
    shapes: &[Vec<Dim>],
    axis: usize,
    rank_error: impl Fn(usize, usize) -> InferenceFailure,
) -> Res {
    let rank = shapes[0].len();
    let mut out = vec![Dim::Unknown; rank];
    let mut total: Option<usize> = Some(0);
    for (i, shape) in shapes.iter().enumerate() {
        if shape.len() != rank {
            return Err(rank_error(i, shape.len()));
        }
        for (j, d) in shape.iter().enumerate() {
            if j == axis {
                total = match (total, d) {
                    (Some(t), Dim::Value(v)) => t.checked_add(*v),
                    _ => None,
                };
            } else {
                merge_dim(d, &mut out[j], j)?;
            }
        }
    }
    if let Some(t) = total {
        out[axis] = Dim::Value(t);
    }
    ctx.set_shape(0, out);
    Ok(())
}
