// Origin: 41a78737fd6a8387e0386773859c2d290a6ccd048926f4954d592f92d112d03d
// Origin: 2dc04a892f3a4013299904f52a8b61c16d341aa922a4949c960a79771d89cbb8
// Origin: 8f7961807a124d5f1cf1355b1db0560e341746ecda3bb60dae460b4af54502ff
// Origin: 6626f0fabe685e4463af5d29732f7cd20b7c1cbcd9620fd42c83b88204c7e63d
//! The inference functions of the family `nn`, from its schemas of the format, version by version.
//!
//! `MeanVarianceNormalization` has no inference function: the original infers it through the body of its function.

use crate::schema::standard::tensor::inference::unify_input_dim;
use crate::shape::symbolic::{self, fail, fail_type, multiply_dims};
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match (name, since) {
        ("AveragePool", ..19) | ("MaxPool", ..10) => pool_without_dilation,
        ("AveragePool" | "MaxPool" | "LpPool", _) => pool,
        ("GlobalAveragePool" | "GlobalMaxPool" | "GlobalLpPool", _) => global_pool,
        ("Conv", _) => conv,
        ("ConvInteger", _) => conv_integer,
        ("QLinearConv", _) => qlinear_conv,
        ("ConvTranspose", _) => conv_transpose,
        ("BatchNormalization", 14 | 15) => batch_normalization,
        ("BatchNormalization" | "InstanceNormalization" | "LpNormalization" | "Shrink", _) => {
            first_input
        }
        ("Dropout", 6 | 7) => first_input,
        ("Dropout", 10) => dropout_10,
        ("Dropout", _) => dropout,
        ("Flatten", 1 | 9) => flatten_1,
        ("Flatten", _) => flatten,
        ("LayerNormalization", _) => layer_normalization,
        ("RMSNormalization", _) => rms_normalization,
        ("RotaryEmbedding", _) => rotary_embedding,
        ("Attention", _) => attention,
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

/// The strides of a convolution or a pooling: one per spatial axis, each positive, 1 by default.
fn conv_pool_strides(
    ctx: &InferenceContext<'_, '_>,
    n: usize,
) -> Result<Vec<i64>, InferenceFailure> {
    match ctx.attr_ints("strides") {
        Some(s) if s.len() != n => Err(fail("Attribute strides has incorrect size")),
        Some(s) if s.iter().any(|&v| v <= 0) => {
            Err(fail("Attribute strides must only contain positive values"))
        }
        Some(s) => Ok(s),
        None => Ok(vec![1; n]),
    }
}

/// The shape of a convolution or a pooling of input `x` with the kernel of attribute `kernel_shape` or the
/// spatial dimensions of input `w`.
pub(crate) fn conv_pool_shape(
    ctx: Ctx<'_, '_, '_>,
    use_dilation: bool,
    require_kernel: bool,
    x: usize,
    w: usize,
) -> Res {
    let Some(input) = ctx.optional_input_shape(x).map(<[Dim]>::to_vec) else { return Ok(()) };
    if !require_kernel && !ctx.has_input_shape(w) {
        return Ok(());
    }
    if input.len() < 3 {
        return Err(fail("Input tensor must have at least 3 dimensions"));
    }
    let n = input.len() - 2;
    let dilations = match ctx.attr_ints("dilations").filter(|_| use_dilation) {
        Some(d) if d.len() != n => return Err(fail("Attribute dilations has incorrect size")),
        Some(d) if d.iter().any(|&v| v <= 0) => {
            return Err(fail("Attribute dilations must only contain positive values"));
        }
        Some(d) => d,
        None => vec![1; n],
    };
    let strides = conv_pool_strides(ctx, n)?;
    let kernel = match ctx.attr_ints("kernel_shape") {
        Some(k) if k.len() != n => return Err(fail("Attribute kernel_shape has incorrect size")),
        Some(k) => k,
        None if require_kernel => return Err(fail("Attribute kernel_shape must be specified")),
        None => {
            let mut k = Vec::new();
            for d in ctx.input_shape(w)?.iter().skip(2) {
                let Some(v) = symbolic::value(d) else { return Ok(()) };
                k.push(v);
            }
            if k.len() != n {
                return Err(fail(format!(
                    "Number of spatial dimensions in the weight tensor ({}) does not match the number of spatial \
                     dimensions in the input tensor ({n}).",
                    k.len()
                )));
            }
            k
        }
    };
    if kernel.iter().any(|&k| k <= 0) {
        return Err(fail("Attribute kernel_shape must only contain positive values"));
    }
    let effective: Vec<i64> = kernel.iter().zip(&dilations).map(|(k, d)| (k - 1) * d + 1).collect();
    let pads = match ctx.attr_ints("pads") {
        Some(p) if p.len() != n * 2 => return Err(fail("Attribute pads has incorrect size")),
        Some(p) if p.iter().any(|&v| v < 0) => {
            return Err(fail("Attribute pads must not contain negative values"));
        }
        Some(p) => p,
        None => auto_pads(ctx, &input, &effective, &strides, true),
    };
    let mut out = vec![input[0].clone()];
    if require_kernel {
        out.push(input[1].clone());
    } else {
        let second = ctx.input_shape(w)?;
        let first =
            second.first().ok_or_else(|| fail("Second input tensor has wrong dimension"))?;
        out.push(first.clone());
    }
    let ceil_mode = ctx.attr_int("ceil_mode", 0);
    for i in 0..kernel.len() {
        let Some(size) = symbolic::value(&input[2 + i]) else {
            out.push(Dim::Unknown);
            continue;
        };
        let effective_input = size + pads[i] + pads[i + kernel.len()];
        let extra = if ceil_mode != 0 { strides[i] - 1 } else { 0 };
        let mut o = (effective_input - effective[i] + extra) / strides[i] + 1;
        if ceil_mode == 1 && (o - 1) * strides[i] >= size + pads[i] {
            o -= 1;
        }
        out.push(symbolic::dim(o));
    }
    if ctx.num_outputs() > 1 {
        ctx.set_shape(1, out.clone());
    }
    ctx.set_shape(0, out);
    Ok(())
}

/// The pads `auto_pad` gives; `residual` uses the remainder of each size by its stride, as convolutions and poolings
/// do, and not as the transposed convolution does.
fn auto_pads(
    ctx: &InferenceContext<'_, '_>,
    input: &[Dim],
    effective: &[i64],
    strides: &[i64],
    residual: bool,
) -> Vec<i64> {
    let n = effective.len();
    let mut pads = vec![0; n * 2];
    let mode = ctx.attr_string("auto_pad");
    let Some(mode) = mode.filter(|m| m != "VALID") else { return pads };
    for i in 0..n {
        let mut rest = 0;
        if residual && strides[i] > 1 {
            // A size is never negative: `symbolic::value` reads only the sizes a `usize` holds.
            let Some(v) = symbolic::value(&input[2 + i]) else { continue };
            rest = v % strides[i];
        }
        let total = if rest == 0 { effective[i] - strides[i] } else { effective[i] - rest }.max(0);
        let small = total >> 1;
        let big = total - small;
        match mode.as_str() {
            "SAME_UPPER" => (pads[i], pads[i + n]) = (small, big),
            "SAME_LOWER" => (pads[i], pads[i + n]) = (big, small),
            _ => {}
        }
    }
    pads
}

fn pool_with(ctx: Ctx<'_, '_, '_>, use_dilation: bool) -> Res {
    ctx.propagate_elem(0, 0)?;
    if ctx.num_outputs() > 1 {
        ctx.set_elem(1, DataType::I64)?;
    }
    conv_pool_shape(ctx, use_dilation, true, 0, 1)
}

fn pool(ctx: Ctx<'_, '_, '_>) -> Res {
    pool_with(ctx, true)
}

fn pool_without_dilation(ctx: Ctx<'_, '_, '_>) -> Res {
    pool_with(ctx, false)
}

fn global_pool(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let input = ctx.input_shape(0)?.to_vec();
    if input.len() < 2 {
        return Ok(());
    }
    let mut out = vec![input[0].clone(), input[1].clone()];
    out.extend(std::iter::repeat_n(Dim::Value(1), input.len() - 2));
    ctx.set_shape(0, out);
    Ok(())
}

fn conv(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    conv_pool_shape(ctx, true, false, 0, 1)
}

fn conv_integer(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.input_type(0).is_none() || ctx.input_type(1).is_none() {
        return Err(fail_type(
            "inputs are expected to have tensor type and output type should not be null.",
        ));
    }
    ctx.set_elem(0, DataType::I32)?;
    conv_pool_shape(ctx, true, false, 0, 1)
}

fn qlinear_conv(ctx: Ctx<'_, '_, '_>) -> Res {
    let elem = |ctx: &InferenceContext<'_, '_>, i: usize| ctx.input_type(i).map(|t| t.elem);
    let (Some(x), Some(w)) = (elem(ctx, 0), elem(ctx, 3)) else {
        return Err(fail_type(format!(
            "inputs are expected to have tensor type in {}.",
            ctx.display_name()
        )));
    };
    if elem(ctx, 2).is_none_or(|z| z != x) {
        return Err(fail_type(format!(
            "input and zero_point pair is expected to have be same type in {}.",
            ctx.display_name()
        )));
    }
    if elem(ctx, 5).is_none_or(|z| z != w) {
        return Err(fail_type(format!(
            "weight and zero_point pair is expected to have same type in {}.",
            ctx.display_name()
        )));
    }
    ctx.propagate_elem(7, 0)?;
    conv_pool_shape(ctx, true, false, 0, 3)
}

fn checked_list(
    ctx: &InferenceContext<'_, '_>,
    name: &str,
    n: usize,
    positive: bool,
) -> Result<Option<Vec<i64>>, InferenceFailure> {
    let Some(v) = ctx.attr_ints(name) else { return Ok(None) };
    if v.len() != n {
        return Err(fail(format!("Attribute {name} has incorrect size")));
    }
    if positive && v.iter().any(|&x| x <= 0) {
        return Err(fail(format!("Attribute {name} must only contain positive values")));
    }
    if !positive && v.iter().any(|&x| x < 0) {
        return Err(fail(format!("Attribute {name} must not contain negative values")));
    }
    Ok(Some(v))
}

fn conv_transpose(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(2) {
        return Ok(());
    }
    let group = ctx.attr_int("group", 1);
    let input = ctx.input_shape(0)?.to_vec();
    if input.len() < 3 {
        return Err(fail(format!(
            "Input tensor must have at least 3 dimensions (N x C x D1...Dn). Got: {}",
            input.len()
        )));
    }
    let weight = ctx.input_shape(1)?.to_vec();
    if weight.len() < 3 {
        return Err(fail(format!(
            "Weight tensor must have at least 3 dimensions (C x M/group x k1...kn). Got: {}",
            weight.len()
        )));
    }
    let n = input.len() - 2;
    let dilations = checked_list(ctx, "dilations", n, true)?.unwrap_or_else(|| vec![1; n]);
    let strides = checked_list(ctx, "strides", n, true)?.unwrap_or_else(|| vec![1; n]);
    let kernel = match ctx.attr_ints("kernel_shape") {
        Some(k) if k.len() != n => return Err(fail("Attribute kernel_shape has incorrect size")),
        Some(k) => k,
        None => {
            let mut k = Vec::new();
            for d in weight.iter().skip(2) {
                let Some(v) = symbolic::value(d) else { return Ok(()) };
                k.push(v);
            }
            if k.len() != n {
                return Err(fail(
                    "Weight tensor spatial rank does not match input tensor spatial rank",
                ));
            }
            k
        }
    };
    if kernel.iter().any(|&k| k <= 0) {
        return Err(fail("Attribute kernel_shape must only contain positive values"));
    }
    let effective: Vec<i64> = kernel.iter().zip(&dilations).map(|(k, d)| (k - 1) * d + 1).collect();
    let pads = match checked_list(ctx, "pads", n * 2, false)? {
        Some(p) => {
            if ctx.attr_string("auto_pad").is_some_and(|m| m != "NOTSET") {
                return Err(fail(
                    "The pads attribute cannot be used simultaneously with auto_pad attribute",
                ));
            }
            p
        }
        None => auto_pads(ctx, &input, &effective, &strides, false),
    };
    let output_shape = checked_list(ctx, "output_shape", n, false)?;
    let output_padding =
        checked_list(ctx, "output_padding", n, false)?.unwrap_or_else(|| vec![0; n]);
    let mut out = vec![input[0].clone(), symbolic::mul_int(&weight[1], group)];
    if let Some(shape) = output_shape {
        for (i, &s) in shape.iter().enumerate() {
            if symbolic::value(&input[i + 2]).is_some_and(|v| s < v) {
                ctx.set_shape(0, out);
                return Ok(());
            }
            out.push(symbolic::dim(s));
        }
    } else {
        for i in 0..n {
            out.push(match symbolic::value(&input[i + 2]) {
                Some(v) => symbolic::dim(
                    strides[i] * (v - 1) + output_padding[i] + effective[i] - pads[i] - pads[i + n],
                ),
                None => Dim::Unknown,
            });
        }
    }
    ctx.set_shape(0, out);
    Ok(())
}

fn batch_normalization(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()?;
    for i in 1..5 {
        ctx.check_input_rank(i, 1)?;
    }
    let mut channels = Dim::Unknown;
    if let Some(shape) = ctx.optional_input_shape(0) {
        if shape.len() > 1 {
            unify_input_dim(ctx, 0, 1, &mut channels)?;
        } else {
            symbolic::unify_value(&mut channels, 1)?;
        }
    }
    for i in 1..5 {
        unify_input_dim(ctx, i, 0, &mut channels)?;
    }
    if ctx.attr_int("training_mode", 0) != 0 {
        if ctx.num_outputs() != 3 {
            return Err(fail(
                "This number of op outputs should be 3 when Training_mode = True, but it is not.",
            ));
        }
    } else if ctx.num_outputs() != 1 {
        return Err(fail(
            "This number of op outputs should be 1 when Training_mode = False, but it is not.",
        ));
    }
    if ctx.num_outputs() > 1 {
        ctx.propagate_elem(3, 1)?;
        ctx.set_shape(1, vec![channels.clone()]);
    }
    if ctx.num_outputs() > 2 {
        ctx.propagate_elem(4, 2)?;
        ctx.set_shape(2, vec![channels]);
    }
    Ok(())
}

fn dropout_10(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()?;
    if ctx.num_outputs() == 2 {
        ctx.set_elem(1, DataType::Bool)?;
        if ctx.has_n_input_shapes(1) {
            ctx.propagate_shape(0, 1);
        }
    }
    Ok(())
}

fn dropout(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if ctx.has_input_shape(0) {
        ctx.propagate_shape(0, 0);
    }
    if ctx.num_inputs() > 1 && ctx.has_input_shape(1) && !ctx.input_shape(1)?.is_empty() {
        return Err(fail("Ratio of Dropout must be a scalar."));
    }
    if ctx.num_inputs() > 2 && ctx.has_input_shape(2) && !ctx.input_shape(2)?.is_empty() {
        return Err(fail("training_mode of Dropout must be a scalar."));
    }
    if ctx.num_outputs() == 2 {
        ctx.set_elem(1, DataType::Bool)?;
        if ctx.has_n_input_shapes(1) {
            ctx.propagate_shape(0, 1);
        }
    }
    Ok(())
}

fn flatten_with(ctx: Ctx<'_, '_, '_>, negative: bool) -> Res {
    ctx.propagate_elem(0, 0)?;
    let Some(shape) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) else { return Ok(()) };
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let mut axis = ctx.attr_int("axis", 1);
    if negative && axis < 0 {
        axis += rank;
    }
    if axis > rank || axis < 0 {
        return Err(fail(format!("Invalid value({axis}) for attribute 'axis'")));
    }
    let axis = usize::try_from(axis).unwrap_or(0);
    ctx.set_shape(
        0,
        vec![multiply_dims(&shape, 0, axis), multiply_dims(&shape, axis, shape.len())],
    );
    Ok(())
}

fn flatten_1(ctx: Ctx<'_, '_, '_>) -> Res {
    flatten_with(ctx, false)
}

fn flatten(ctx: Ctx<'_, '_, '_>) -> Res {
    flatten_with(ctx, true)
}

/// The axis of a normalization over the last axes, checked as the format does.
fn normalization_axis(ctx: &InferenceContext<'_, '_>, rank: i64) -> Result<i64, InferenceFailure> {
    let mut axis = -1;
    if let Some(a) = ctx.attribute("axis").and_then(|a| a.as_int()) {
        axis = a;
    }
    if axis < 0 {
        axis += rank;
    }
    if axis < 0 {
        return Err(fail(format!(
            "Unexpected axis value ({axis}) rank of first input is {rank} in {}.",
            ctx.display_name()
        )));
    }
    Ok(axis)
}

fn layer_normalization(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()?;
    let stash = ctx.attr_int("stash_type", i64::from(DataType::F32.format_code()));
    for o in 1..ctx.num_outputs().min(3) {
        ctx.set_elem_code(o, stash)?;
    }
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let shape = ctx.input_shape(0)?.to_vec();
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let axis = usize::try_from(normalization_axis(ctx, rank)?).unwrap_or(0);
    let mut reduced = shape;
    for d in reduced.iter_mut().skip(axis) {
        *d = Dim::Value(1);
    }
    for o in 1..ctx.num_outputs().min(3) {
        ctx.set_shape(o, reduced.clone());
    }
    Ok(())
}

fn rms_normalization(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let rank = i64::try_from(ctx.input_shape(0)?.len()).unwrap_or(i64::MAX);
    normalization_axis(ctx, rank)?;
    Ok(())
}

fn rotary_embedding(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    ctx.propagate_shape(0, 0);
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let rank = ctx.input_shape(0)?.len();
    if !(3..=4).contains(&rank) {
        return Err(fail("Input tensor must have at least 3 and at most 4 dimensions"));
    }
    if rank == 3 && ctx.attribute("num_heads").is_none() {
        return Err(fail("Input shape is 3D, num_heads attribute must be provided"));
    }
    Ok(())
}

/// A dimension's size as the format's `dim_value()` reads it: zero when it is not a number.
fn dim_value(d: &Dim) -> i64 {
    symbolic::value(d).unwrap_or(0)
}

fn attention(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let mut kv_sequence_length: i64 = -1;
    let mut qk: Vec<Dim> = Vec::new();
    if let Some(q) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) {
        if q.len() != 3 && q.len() != 4 {
            return Err(fail("Inputs 0 (query) shall be 3 or 4 dimensions"));
        }
        if q.len() == 3
            && (ctx.attribute("q_num_heads").is_none() || ctx.attribute("kv_num_heads").is_none())
        {
            return Err(fail_type("3D inputs expected to have q_num_heads attribute."));
        }
        let mut out = vec![q[0].clone(), q[1].clone()];
        qk.push(q[0].clone());
        if let Some(k) = ctx.optional_input_shape(1)
            && k.len() != 3
            && k.len() != 4
        {
            return Err(fail("Inputs 1 (key) shall be 3 or 4 dimensions"));
        }
        if let Some(v) = ctx.optional_input_shape(2).map(<[Dim]>::to_vec) {
            if v.len() != 3 && v.len() != 4 {
                return Err(fail("Inputs 2 (value) shall be 3 or 4 dimensions"));
            }
            if v.len() == 4 && q.len() == 4 {
                kv_sequence_length = dim_value(&v[2]);
                out.extend([q[2].clone(), v[3].clone()]);
                ctx.set_shape(0, out);
                qk.extend([q[1].clone(), q[2].clone(), symbolic::dim(kv_sequence_length)]);
            } else if v.len() == 3 && q.len() == 3 {
                kv_sequence_length = dim_value(&v[1]);
                let q_heads = ctx.attr_int("q_num_heads", 0);
                let kv_heads = ctx.attr_int("kv_num_heads", 0);
                if ctx.attribute("kv_num_heads").is_none() {
                    return Err(fail_type("3D inputs expected to have kv_num_heads attribute."));
                }
                let v_head = if kv_heads == 0 { 0 } else { dim_value(&v[2]) / kv_heads };
                out.push(symbolic::dim(v_head * q_heads));
                ctx.set_shape(0, out);
                qk.extend([
                    symbolic::dim(q_heads),
                    q[1].clone(),
                    symbolic::dim(kv_sequence_length),
                ]);
            }
        }
    }
    if ctx.has_output(3) {
        ctx.propagate_elem(0, 3)?;
        ctx.set_shape(3, qk.clone());
    }
    if ctx.has_output(1) && ctx.has_output(2) && ctx.has_input(4) && ctx.has_input(5) {
        ctx.propagate_elem(4, 1)?;
        ctx.propagate_elem(5, 2)?;
        if let (Some(pk), Some(pv)) = (
            ctx.optional_input_shape(4).map(<[Dim]>::to_vec),
            ctx.optional_input_shape(5).map(<[Dim]>::to_vec),
        ) {
            if pk.len() != 4 {
                return Err(fail("The past_key input shall be 4 dimensions"));
            }
            if pv.len() != 4 {
                return Err(fail("The past_value input shall be 4 dimensions"));
            }
            if let (true, Some(past)) = (kv_sequence_length > 0, symbolic::value(&pk[2])) {
                let total = symbolic::dim(kv_sequence_length + past);
                if ctx.has_output(3) && qk.len() == 4 {
                    qk[3] = total.clone();
                    ctx.set_shape(3, qk);
                }
                let (mut k, mut v) = (pk, pv);
                k[2] = total.clone();
                v[2] = total;
                ctx.set_shape(1, k);
                ctx.set_shape(2, v);
            }
        }
    }
    Ok(())
}
