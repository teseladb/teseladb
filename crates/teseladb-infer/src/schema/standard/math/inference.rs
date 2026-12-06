// Origin: 3961403d1677947644259f534e9a4df21a88e5d60f55ae7aed7a047ba9eb1902
// Origin: a6398f44097df8e45a25ed18cae1c98cd4202a52fdf781118a96715bdc10c491
// Origin: 42f1e7ed2125577dd84289d1c5867accb59ce3f82b0fd3d28ee96dcb3f7ef508
//! The inference functions of the family `math`, from its schemas of the format, version by version.

use std::collections::{BTreeMap, BTreeSet};

use crate::shape::data_propagation as dp;
use crate::shape::symbolic::{self, broadcast, fail, fail_type, unify_dim};
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match (name, since) {
        ("Add" | "Sub" | "Mul" | "Div", 1 | 6) => first_input,
        ("Add" | "Sub" | "Mul" | "Div" | "Mod" | "Pow", _) => binary_broadcast,
        ("Max" | "Min" | "Sum" | "Mean", 6) => first_input,
        ("Max" | "Min" | "Sum" | "Mean", _) => multi_broadcast,
        ("Softmax" | "LogSoftmax" | "Hardmax", 1) => first_input,
        ("Softmax" | "LogSoftmax" | "Hardmax", 11) => softmax_11,
        ("Softmax" | "LogSoftmax" | "Hardmax", _) => softmax_13,
        ("Gemm", 6) => gemm_6,
        ("Gemm", 7 | 9 | 11) => gemm_7,
        ("Gemm", _) => gemm_13,
        ("MatMul", _) => matmul,
        ("MatMulInteger", _) => matmul_integer,
        ("QLinearMatMul", _) => qlinear_matmul,
        ("TopK", 1) => top_k_1,
        ("TopK", _) => top_k_10,
        ("Expand", 8) => expand_8,
        ("Expand", _) => expand_13,
        ("Det", _) => det,
        ("Einsum", _) => einsum,
        (
            "Abs" | "Acos" | "Acosh" | "Asin" | "Asinh" | "Atan" | "Atanh" | "Ceil" | "Celu"
            | "Clip" | "Cos" | "Cosh" | "CumProd" | "CumSum" | "Elu" | "Erf" | "Exp" | "Floor"
            | "Gelu" | "HardSigmoid" | "LeakyRelu" | "Log" | "Neg" | "PRelu" | "Reciprocal"
            | "Relu" | "Round" | "Selu" | "Sigmoid" | "Sign" | "Sin" | "Sinh" | "Softplus"
            | "Softsign" | "Sqrt" | "Tan" | "Tanh" | "ThresholdedRelu",
            _,
        ) => first_input,
        _ => return None,
    };
    Some(f)
}

/// The data propagation function of a version of an operator of the family: the format's for `Add`, `Sub` and
/// `Mul` from 14, and the original's own one, of every version, for the four of them.
pub(super) fn data_propagation(name: &str, _since: i64) -> Option<DataPropagationFn> {
    let f: DataPropagationFn = match name {
        "Add" => dp::add,
        "Sub" => dp::sub,
        "Mul" => dp::mul,
        "Div" => dp::div,
        _ => return None,
    };
    Some(f)
}

fn first_input(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()
}

/// The element type of the first input and the broadcast of the first two shapes.
pub(crate) fn binary_broadcast(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    broadcast_shapes(ctx, 0, &[0, 1])
}

/// Writes to output `o` the broadcast of the shapes of the given inputs, when all are known.
pub(crate) fn broadcast_shapes(ctx: Ctx<'_, '_, '_>, o: usize, inputs: &[usize]) -> Res {
    let shapes: Option<Vec<Vec<Dim>>> =
        inputs.iter().map(|&i| ctx.optional_input_shape(i).map(<[Dim]>::to_vec)).collect();
    if let Some(shapes) = shapes {
        let refs: Vec<&[Dim]> = shapes.iter().map(Vec::as_slice).collect();
        let out = broadcast(&refs)?;
        ctx.set_shape(o, out);
    }
    Ok(())
}

fn multi_broadcast(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let inputs: Vec<usize> = (0..ctx.num_inputs()).collect();
    broadcast_shapes(ctx, 0, &inputs)
}

/// `Softmax`, `LogSoftmax` and `Hardmax` from 11; the version 11 names the operator in lower case in its message.
fn softmax(ctx: Ctx<'_, '_, '_>, default_axis: i64) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(1) {
        return Ok(());
    }
    let r = i64::try_from(ctx.input_shape(0)?.len()).unwrap_or(i64::MAX);
    if r == 0 {
        let op = &ctx.node().op_type;
        let name = if default_axis == 1 { op.to_lowercase() } else { op.clone() };
        return Err(fail(format!("Input rank must be >= 1 for {name}.")));
    }
    let axis = ctx.attr_int("axis", default_axis);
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

fn softmax_11(ctx: Ctx<'_, '_, '_>) -> Res {
    softmax(ctx, 1)
}

fn softmax_13(ctx: Ctx<'_, '_, '_>) -> Res {
    softmax(ctx, -1)
}

fn trans(ctx: &InferenceContext<'_, '_>, name: &str) -> bool {
    ctx.attribute(name).and_then(|a| a.as_int()).is_some_and(|v| v != 0)
}

fn gemm_6(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let (ta, tb) = (trans(ctx, "transA"), trans(ctx, "transB"));
    if ctx.has_n_input_shapes(2) {
        ctx.check_input_rank(0, 2)?;
        ctx.check_input_rank(1, 2)?;
        let a = ctx.input_shape(0)?[usize::from(ta)].clone();
        let b = ctx.input_shape(1)?[usize::from(!tb)].clone();
        ctx.set_shape(0, vec![a, b]);
    } else if ctx.has_input_shape(2) && ctx.attr_int("broadcast", 0) == 0 {
        ctx.propagate_shape(2, 0);
    }
    Ok(())
}

fn gemm_7(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(2) {
        return Ok(());
    }
    let (ta, tb) = (trans(ctx, "transA"), trans(ctx, "transB"));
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

/// Unifies every dimension of an input with the given dimensions; the input must have their number.
pub(crate) fn unify_input_shape(
    ctx: &InferenceContext<'_, '_>,
    i: usize,
    dims: &mut [&mut Dim],
) -> Res {
    let Some(shape) = ctx.optional_input_shape(i) else { return Ok(()) };
    if shape.len() != dims.len() {
        return Err(fail(format!(
            "Input {i} expected to have rank {} but has rank {} in {}.",
            dims.len(),
            shape.len(),
            ctx.display_name()
        )));
    }
    for (d, target) in shape.iter().zip(dims.iter_mut()) {
        unify_dim(d, target)?;
    }
    Ok(())
}

fn gemm_13(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let (ta, tb) = (trans(ctx, "transA"), trans(ctx, "transB"));
    let (mut m, mut n, mut k) = (Dim::Unknown, Dim::Unknown, Dim::Unknown);
    if ta {
        unify_input_shape(ctx, 0, &mut [&mut k, &mut m])?;
    } else {
        unify_input_shape(ctx, 0, &mut [&mut m, &mut k])?;
    }
    if tb {
        unify_input_shape(ctx, 1, &mut [&mut n, &mut k])?;
    } else {
        unify_input_shape(ctx, 1, &mut [&mut k, &mut n])?;
    }
    ctx.set_shape(0, vec![m, n]);
    Ok(())
}

/// The shape of the product of two inputs as `numpy.matmul` gives it, written to output 0.
pub(crate) fn matmul_shape(ctx: Ctx<'_, '_, '_>, a: usize, b: usize) -> Res {
    let (Some(s0), Some(s1)) = (ctx.optional_input_shape(a), ctx.optional_input_shape(b)) else {
        return Ok(());
    };
    let (s0, s1) = (s0.to_vec(), s1.to_vec());
    if s0.is_empty() || s1.is_empty() {
        return Err(fail("Input tensors of wrong rank (0)."));
    }
    let left = if s0.len() == 1 { vec![Dim::Value(1), s0[0].clone()] } else { s0.clone() };
    let right = if s1.len() == 1 { vec![s1[0].clone(), Dim::Value(1)] } else { s1.clone() };
    if let (Some(l), Some(r)) =
        (symbolic::value(&left[left.len() - 1]), symbolic::value(&right[right.len() - 2]))
        && l != r
    {
        return Err(fail("Incompatible dimensions for matrix multiplication"));
    }
    let mut out = broadcast(&[&left[..left.len() - 2], &right[..right.len() - 2]])?;
    if s0.len() != 1 {
        out.push(left[left.len() - 2].clone());
    }
    if s1.len() != 1 {
        out.push(right[right.len() - 1].clone());
    }
    ctx.set_shape(0, out);
    Ok(())
}

fn matmul(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    matmul_shape(ctx, 0, 1)
}

fn matmul_integer(ctx: Ctx<'_, '_, '_>) -> Res {
    if ctx.input_type(0).is_none() || ctx.input_type(1).is_none() {
        return Err(fail_type(
            "inputs are expected to have tensor type and output type should not be null.",
        ));
    }
    ctx.set_elem(0, DataType::I32)?;
    matmul_shape(ctx, 0, 1)
}

fn qlinear_matmul(ctx: Ctx<'_, '_, '_>) -> Res {
    let elem = |ctx: &InferenceContext<'_, '_>, i: usize| ctx.input_type(i).map(|t| t.elem);
    let (Some(a), Some(b)) = (elem(ctx, 0), elem(ctx, 3)) else {
        return Err(fail_type("inputs are expected to have tensor type."));
    };
    if elem(ctx, 2).is_none_or(|z| z != a) {
        return Err(fail_type("input and zero_point pair is expected to have be same type."));
    }
    if elem(ctx, 5).is_none_or(|z| z != b) {
        return Err(fail_type("input and zero_point pair is expected to have same type."));
    }
    ctx.propagate_elem(7, 0)?;
    matmul_shape(ctx, 0, 3)
}

/// The start of `TopK`: element types, then the shape and the axis, `None` without a shape.
fn top_k_start(ctx: Ctx<'_, '_, '_>) -> Result<Option<(Vec<Dim>, usize)>, InferenceFailure> {
    ctx.propagate_elem(0, 0)?;
    ctx.set_elem(1, DataType::I64)?;
    let Some(shape) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) else { return Ok(None) };
    let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
    let mut axis = ctx.attr_int("axis", -1);
    if axis < 0 {
        axis += rank;
    }
    if axis < 0 || axis >= rank {
        return Err(fail("Invalid value for attribute axis"));
    }
    Ok(Some((shape, usize::try_from(axis).unwrap_or(0))))
}

fn top_k_1(ctx: Ctx<'_, '_, '_>) -> Res {
    let Some((mut shape, axis)) = top_k_start(ctx)? else { return Ok(()) };
    let k = ctx.attr_int("k", -1);
    if k <= 0 {
        return Err(fail("Invalid value for attribute k"));
    }
    shape[axis] = symbolic::dim(k);
    ctx.set_shape(0, shape.clone());
    ctx.set_shape(1, shape);
    Ok(())
}

fn top_k_10(ctx: Ctx<'_, '_, '_>) -> Res {
    let Some((mut shape, axis)) = top_k_start(ctx)? else { return Ok(()) };
    if let (Some(k), Some(len)) = (ctx.input_data(1), symbolic::value(&shape[axis])) {
        if k.dims != [1] {
            return Err(fail("K input must be a one-dimensional tensor of size 1."));
        }
        if k.dtype != DataType::I64 {
            return Err(fail("K input must be of type int64."));
        }
        let k = k.ints().and_then(|v| v.first().copied()).unwrap_or(0);
        if len < k {
            return Err(fail("Axis has less than the requested k elements."));
        }
        shape[axis] = symbolic::dim(k);
        ctx.set_shape(0, shape.clone());
        ctx.set_shape(1, shape);
    } else {
        ctx.set_shape(0, vec![Dim::Unknown; shape.len()]);
        ctx.set_shape(1, vec![Dim::Unknown; shape.len()]);
    }
    Ok(())
}

fn expand_8(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(2) {
        return Ok(());
    }
    let shape_shape = ctx.input_shape(1)?.to_vec();
    if shape_shape.len() != 1 {
        return Err(fail("'shape' input must be 1D tensor"));
    }
    let input = ctx.input_shape(0)?.to_vec();
    let second: Vec<Dim> = if let Some(data) = ctx.input_ints(1)? {
        data.into_iter().map(symbolic::dim).collect()
    } else if let Some(n) = symbolic::value(&shape_shape[0]) {
        vec![Dim::Unknown; usize::try_from(n).unwrap_or(0)]
    } else {
        return Ok(());
    };
    ctx.set_shape(0, broadcast(&[&input, &second])?);
    Ok(())
}

fn expand_13(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    if !ctx.has_n_input_shapes(2) {
        return Ok(());
    }
    let input = ctx.input_shape(0)?.to_vec();
    if let Some(second) = ctx.shape_input(1)? {
        let second: Vec<Dim> = second.iter().map(|v| v.to_dim()).collect();
        ctx.set_shape(0, broadcast(&[&input, &second])?);
    }
    Ok(())
}

fn det(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let Some(shape) = ctx.optional_input_shape(0).map(<[Dim]>::to_vec) else { return Ok(()) };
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
    ctx.set_shape(0, shape[..rank - 2].to_vec());
    Ok(())
}

fn einsum(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_elem(0, 0)?;
    let equation: String =
        ctx.attr_string("equation").unwrap_or_default().chars().filter(|c| *c != ' ').collect();
    if equation.is_empty() {
        return Ok(());
    }
    let n = ctx.num_inputs();
    if n < 1 || !ctx.has_n_input_shapes(n) {
        return Ok(());
    }
    let shapes: Vec<Vec<Dim>> =
        (0..n).filter_map(|i| ctx.optional_input_shape(i).map(<[Dim]>::to_vec)).collect();
    let out = einsum_shape(&shapes, &equation)?;
    ctx.set_shape(0, out);
    Ok(())
}

/// The shape of the result of an equation of `Einsum` over the shapes of its operands.
fn einsum_shape(shapes: &[Vec<Dim>], equation: &str) -> Result<Vec<Dim>, InferenceFailure> {
    let is_letter = |c: char| c.is_ascii_alphabetic();
    let (left, right) = match equation.find("->") {
        Some(i) => (&equation[..i], Some(&equation[i + 2..])),
        None => (equation, None),
    };
    let mismatch = || fail("Number of input tensors does not match the operands in the equation.");
    let mut labels: BTreeMap<char, usize> = BTreeMap::new();
    let mut repeated: BTreeSet<char> = BTreeSet::new();
    let mut dims: Vec<Dim> = Vec::new();
    let mut ellipsis_dims: Vec<Dim> = Vec::new();
    let mut ellipsis_seen = false;
    let mut num_ellipsis = 0;
    let mut num_ellipsis_indices = 0;
    let mut operands = 0;
    for term in left.split(',') {
        let shape = shapes.get(operands).ok_or_else(mismatch)?;
        let rank = shape.len();
        let ellipsis = term.find("...");
        let term_size = term.chars().filter(|c| is_letter(*c)).count();
        if ellipsis.is_some() {
            if rank < term_size {
                return Err(fail(format!(
                    "Ellipsis represents incompatible dimensions for input {operands}. Rank {rank} is less than \
                     term size {term_size}."
                )));
            }
        } else if rank != term_size {
            return Err(fail(format!(
                "Rank of input {operands} ({rank}) does not match the equation indices ({term_size})."
            )));
        }
        let bytes = term.as_bytes();
        let mut extra = 0;
        let mut illegal = 0;
        let mut index = 0;
        while index < bytes.len() {
            let c = char::from(bytes[index]);
            if Some(index) == ellipsis {
                extra = rank - term_size;
                for i in 0..extra {
                    let d = &shape[index + i - illegal];
                    if !ellipsis_seen {
                        ellipsis_dims.push(d.clone());
                    } else if let (Some(new), Some(cur)) =
                        (symbolic::value(d), ellipsis_dims.get(i))
                        && symbolic::value(cur).is_some_and(|c| new > c && c == 1)
                    {
                        ellipsis_dims[i] = symbolic::dim(new);
                    }
                }
                ellipsis_seen = true;
                index += 3;
                illegal += 3;
                continue;
            }
            if !is_letter(c) {
                illegal += 1;
                index += 1;
                continue;
            }
            if let std::collections::btree_map::Entry::Vacant(e) = labels.entry(c) {
                e.insert(dims.len());
                dims.push(shape[index + extra - illegal].clone());
            } else {
                repeated.insert(c);
            }
            index += 1;
        }
        if ellipsis.is_some() {
            if num_ellipsis == 0 {
                num_ellipsis_indices = rank - term_size;
            } else if num_ellipsis_indices != rank - term_size {
                return Err(fail("Ellipsis represents incompatible dimensions."));
            }
            num_ellipsis += 1;
        }
        operands += 1;
    }
    if shapes.len() != operands {
        return Err(mismatch());
    }
    let mut out = Vec::new();
    match right {
        Some(right) => {
            let ellipsis = right.find("...");
            let bytes = right.as_bytes();
            let mut index = 0;
            while index < bytes.len() {
                if Some(index) == ellipsis {
                    out.extend(ellipsis_dims.iter().take(num_ellipsis_indices).cloned());
                    index += 3;
                    continue;
                }
                let c = char::from(bytes[index]);
                if is_letter(c) {
                    let at = labels.get(&c).copied().unwrap_or(0);
                    out.push(
                        dims.get(at)
                            .cloned()
                            .ok_or_else(|| fail("Einsum output label not in the inputs"))?,
                    );
                }
                index += 1;
            }
        }
        None => {
            out.extend(ellipsis_dims.iter().take(num_ellipsis_indices).cloned());
            for (label, &at) in &labels {
                if !repeated.contains(label) {
                    out.push(dims[at].clone());
                }
            }
        }
    }
    Ok(out)
}
