// Origin: e8d20eefed4f713a10d98ffd55cd86f9d5f5b47d6a74ad901ded67da3fe1b4e5
// Origin: acf91bffeaf2231f6f0640e583abf137f5db9a36214393ac7be1e87f62b78896
// Origin: beb560833e0a5594a962d1ecba6cfd18f413798ccaa9662a09c656de179a545c
//! The inference functions of the family `reduction`, from its schemas of the format, version by version.

use crate::shape::symbolic::fail;
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match (name, since) {
        ("ArgMax" | "ArgMin", 1) => arg_reduce_1,
        ("ArgMax" | "ArgMin", _) => arg_reduce,
        ("ReduceSum", 13..) | (_, 18..) => reduce,
        (n, _) if n.starts_with("Reduce") => reduce_old,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

/// The shape of a reduction over `axes` (all when empty), each axis checked against the rank.
fn reduced(
    shape: &[Dim],
    axes: &[i64],
    keepdims: bool,
    input_word: &str,
) -> Result<Vec<Dim>, InferenceFailure> {
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let mut adjusted = Vec::with_capacity(axes.len());
    for &a in axes {
        if a < -rank || a >= rank {
            return Err(fail(format!(
                "axis must be in [-rank, rank-1]. {input_word} rank was {rank}"
            )));
        }
        adjusted.push(if a < 0 { a + rank } else { a });
    }
    let mut out = Vec::with_capacity(shape.len());
    for (i, d) in shape.iter().enumerate() {
        let i = i64::try_from(i).unwrap_or(i64::MAX);
        if !adjusted.is_empty() && !adjusted.contains(&i) {
            out.push(d.clone());
        } else if keepdims {
            out.push(Dim::Value(1));
        }
    }
    Ok(out)
}

/// The reductions before 18 (and `ReduceSum` before 13): the axes are an attribute.
fn reduce_old(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let keepdims = ctx.attr_int("keepdims", 1) == 1;
    let axes = ctx.attr_ints("axes").unwrap_or_default();
    let shape = ctx.input_shape(0)?.to_vec();
    let out = reduced(&shape, &axes, keepdims, "input")?;
    ctx.set_shape(0, out);
    Ok(())
}

/// The reductions from 18 (and `ReduceSum` from 13): the axes are an input, and `noop_with_empty_axes`.
fn reduce(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let keepdims = ctx.attr_int("keepdims", 1) == 1;
    let noop = ctx.attr_int("noop_with_empty_axes", 0) != 0;
    let axes = if ctx.has_input(1) {
        if ctx.attribute("axes").is_some() {
            return Err(fail(
                "axes as an input and attribute cannot be specified at the same time.",
            ));
        }
        let Some(axes) = ctx.input_ints(1)? else { return Ok(()) };
        axes
    } else {
        ctx.attr_ints("axes").unwrap_or_default()
    };
    if noop && axes.is_empty() {
        ctx.propagate_shape(0, 0);
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let out = reduced(&shape, &axes, keepdims, "Input")?;
    ctx.set_shape(0, out);
    Ok(())
}

fn arg_reduce_with(ctx: Ctx<'_, '_, '_>, check: bool) -> Res {
    ctx.set_elem(0, DataType::I64)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let mut axis = 0;
    if let Some(a) = ctx.attribute("axis").and_then(|a| a.as_int()) {
        axis = a;
        if check && (axis < -rank || axis >= rank) {
            return Err(fail("'axis' must be in [-rank(indices), rank(indices)-1]"));
        }
        if axis < 0 {
            axis += rank;
        }
    }
    let keepdims = ctx.attr_int("keepdims", 1) == 1;
    let mut out = Vec::with_capacity(shape.len());
    for (i, d) in shape.iter().enumerate() {
        if i64::try_from(i).ok() != Some(axis) {
            out.push(d.clone());
        } else if keepdims {
            out.push(Dim::Value(1));
        }
    }
    ctx.set_shape(0, out);
    Ok(())
}

fn arg_reduce_1(ctx: Ctx<'_, '_, '_>) -> Res {
    arg_reduce_with(ctx, false)
}

fn arg_reduce(ctx: Ctx<'_, '_, '_>) -> Res {
    arg_reduce_with(ctx, true)
}
