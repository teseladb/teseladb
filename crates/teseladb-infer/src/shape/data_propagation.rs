// Origin: 30100f1cdfec092030571342864d9376990c054748c2ca5094ad2698e2aa246d
// Origin: ccc44bb76431dac5ced534446c1e89421354a36b447ba67264ca6be6aba4c6d5
// Origin: 7c691bfbecf0b9fe71a03f1a9256f99eb1bcc5493e813b9ac39d17d9c9b9ee2e
// Origin: 79d475e3e1b71c3198c96584cd4d0d4e6ac65b98039fa3cff0044501e49def3a
// Origin: a486e4714ff630bd20fe3270f5b0246fbdc8219f2b232a572ca8693f5142544c
// Origin: 5849055bff1ccfecd56deb845385e8a2baca7327af7e2cd1f4f707016be5ff10
// Origin: 886a9560cd99794c7db51fc2b9b75cd5208f17d486f8a74fe680df40e0b8beae
// Origin: 032793cda9e58f3202e86f5aebdb659cca0835a6861c1546ad9aff3a6767f9ab
//! Propagation of the data of shapes (026 FR-120), from the format's data propagators and the original's own ones for
//! Gather, Squeeze, Unsqueeze, Size and the four arithmetic operators.
//!
//! The data of a value is known when it is a list of at most one dimension of integers whose elements are sizes of a
//! shape: what `Shape` writes, and what the operators that compute shapes make of it. Each element is a number,
//! negative ones included (a `-1` of a target shape), a name or unknown, so a shape computed from a named size keeps
//! the name. A consumer of a shape (`Reshape`, `Expand`, `ConstantOfShape`...) reads the data as its input, and as a
//! constant when every element is a number. The propagation declines, and leaves no data, wherever a rank above one
//! would come out.

use std::borrow::Cow;

use super::symbolic::fail;
use super::{ConstData, InferenceFailure, TypeInfo};
use crate::model::{Attribute, Node};
use crate::tensor::{DataType, Dim};

/// An element of the data of a shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShapeValue {
    /// A number.
    Value(i64),
    /// A named size.
    Param(String),
    /// Not known.
    Unknown,
}

impl ShapeValue {
    /// The number, when it is one.
    #[must_use]
    pub fn value(&self) -> Option<i64> {
        match self {
            ShapeValue::Value(v) => Some(*v),
            ShapeValue::Param(_) | ShapeValue::Unknown => None,
        }
    }

    /// The element of a dimension of a shape.
    #[must_use]
    pub fn of(d: &Dim) -> ShapeValue {
        match d {
            Dim::Value(v) => i64::try_from(*v).map_or(ShapeValue::Unknown, ShapeValue::Value),
            Dim::Param(p) => ShapeValue::Param(p.clone()),
            Dim::Unknown => ShapeValue::Unknown,
        }
    }

    /// The dimension of a shape the element gives; a negative number is unknown.
    #[must_use]
    pub fn to_dim(&self) -> Dim {
        match self {
            ShapeValue::Value(v) => usize::try_from(*v).map_or(Dim::Unknown, Dim::Value),
            ShapeValue::Param(p) => Dim::Param(p.clone()),
            ShapeValue::Unknown => Dim::Unknown,
        }
    }
}

/// The data of a shape: its elements, and whether it is a scalar or a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapeData {
    /// Elements.
    pub dims: Vec<ShapeValue>,
    /// Whether the value has no dimensions (one element) rather than one.
    pub scalar: bool,
}

impl ShapeData {
    /// A list.
    #[must_use]
    pub fn list(dims: Vec<ShapeValue>) -> ShapeData {
        ShapeData { dims, scalar: false }
    }

    /// A scalar.
    #[must_use]
    pub fn scalar(d: ShapeValue) -> ShapeData {
        ShapeData { dims: vec![d], scalar: true }
    }

    /// The data as a constant of `int64`, when every element is a number.
    #[must_use]
    pub fn to_const(&self) -> Option<ConstData<'static>> {
        let values: Option<Vec<i64>> = self.dims.iter().map(ShapeValue::value).collect();
        let bytes: Vec<u8> = values?.iter().flat_map(|v| v.to_le_bytes()).collect();
        let dims = if self.scalar { vec![] } else { vec![self.dims.len()] };
        Some(ConstData { dtype: DataType::I64, dims, bytes: Cow::Owned(bytes) })
    }

    /// The data of a constant of integers of at most one dimension.
    #[must_use]
    pub fn from_const(c: &ConstData<'_>) -> Option<ShapeData> {
        let ints = c.ints()?;
        match c.dims.len() {
            0 => Some(ShapeData::scalar(ShapeValue::Value(*ints.first()?))),
            1 => Some(ShapeData::list(ints.into_iter().map(ShapeValue::Value).collect())),
            _ => None,
        }
    }
}

/// The node a propagation function reads and the data it writes.
#[derive(Debug)]
pub struct DataPropagationContext<'a> {
    pub(crate) node: &'a Node,
    pub(crate) inputs: Vec<Option<TypeInfo>>,
    pub(crate) data: Vec<Option<ShapeData>>,
    pub(crate) written: Option<ShapeData>,
}

impl<'a> DataPropagationContext<'a> {
    /// A context for a node with the types of its inputs and the data known of them.
    #[must_use]
    pub fn new(
        node: &'a Node,
        inputs: Vec<Option<TypeInfo>>,
        data: Vec<Option<ShapeData>>,
    ) -> DataPropagationContext<'a> {
        DataPropagationContext { node, inputs, data, written: None }
    }

    /// The data written to each output: every propagation writes only the first one, so the list has one element
    /// (zipped with the node's outputs, it gives nothing to a node without outputs).
    #[must_use]
    pub fn into_outputs(self) -> Vec<Option<ShapeData>> {
        vec![self.written]
    }

    fn input_data(&self, i: usize) -> Option<&ShapeData> {
        self.data.get(i).and_then(Option::as_ref)
    }

    fn input_shape(&self, i: usize) -> Option<&[Dim]> {
        self.inputs.get(i).and_then(Option::as_ref).and_then(|t| t.shape.as_deref())
    }

    fn attribute(&self, name: &str) -> Option<&'a Attribute> {
        self.node.attribute(name)
    }

    fn attr_int(&self, name: &str, default: i64) -> i64 {
        self.attribute(name).and_then(Attribute::as_int).unwrap_or(default)
    }

    fn write(&mut self, data: ShapeData) {
        self.written = Some(data);
    }

    /// Whether the `axis` attribute names the first axis; `default_zero` when the node leaves it out.
    fn axis_is_zero(&self, default_zero: bool) -> Result<bool, InferenceFailure> {
        let Some(axis) = self.attribute("axis").and_then(Attribute::as_int) else {
            return if default_zero {
                Ok(true)
            } else {
                Err(fail("Required attribute axis is missing"))
            };
        };
        if axis >= 0 {
            return Ok(axis == 0);
        }
        let Some(shape) = self.input_shape(0) else { return Ok(false) };
        let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
        if axis < -rank {
            return Err(fail("axis must be in [-rank, rank-1]."));
        }
        Ok(axis + rank == 0)
    }
}

/// The start and end of `Shape` from opset 15, clamped to the rank.
fn shape_range(ctx: &DataPropagationContext<'_>, rank: usize) -> (usize, usize) {
    let r = i64::try_from(rank).unwrap_or(i64::MAX);
    let clamp = |v: i64| {
        let v = if v < 0 { v + r } else { v };
        usize::try_from(v.clamp(0, r)).unwrap_or(0)
    };
    (clamp(ctx.attr_int("start", 0)), clamp(ctx.attr_int("end", r)))
}

/// `Shape`: the dimensions of its input, from `start` to `end` where the version has them.
///
/// # Errors
///
/// Never; an input without a shape writes nothing.
pub fn shape(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    let Some(dims) = ctx.input_shape(0).map(<[Dim]>::to_vec) else { return Ok(()) };
    let (start, end) = shape_range(ctx, dims.len());
    let out =
        dims.get(start..end.max(start)).unwrap_or_default().iter().map(ShapeValue::of).collect();
    ctx.write(ShapeData::list(out));
    Ok(())
}

/// `Size`: the number of elements of its data, as a list of one element.
///
/// # Errors
///
/// Never.
pub fn size(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    if let Some(d) = ctx.input_data(0) {
        let n = i64::try_from(d.dims.len()).unwrap_or(i64::MAX);
        ctx.write(ShapeData::list(vec![ShapeValue::Value(n)]));
    }
    Ok(())
}

/// `Cast` and `Identity`: the data passes.
///
/// # Errors
///
/// Never.
pub fn pass_through(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    if let Some(d) = ctx.input_data(0).cloned() {
        ctx.write(d);
    }
    Ok(())
}

/// `Concat` on the first axis: the data of every input, one after another.
///
/// # Errors
///
/// A missing `axis`, or one outside the rank.
pub fn concat(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    if !ctx.axis_is_zero(false)? {
        return Ok(());
    }
    let mut out = Vec::new();
    for i in 0..ctx.node.inputs.len() {
        match ctx.input_data(i) {
            Some(d) => out.extend(d.dims.iter().cloned()),
            None => return Ok(()),
        }
    }
    if !out.is_empty() {
        ctx.write(ShapeData::list(out));
    }
    Ok(())
}

/// `Gather` of a list by constant indices on the first axis.
///
/// # Errors
///
/// An index outside the list.
pub fn gather(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    if !ctx.axis_is_zero(true)? {
        return Ok(());
    }
    let (Some(data), Some(indices)) = (ctx.input_data(0).cloned(), ctx.input_data(1).cloned())
    else {
        return Ok(());
    };
    let len = i64::try_from(data.dims.len()).unwrap_or(i64::MAX);
    let mut out = Vec::with_capacity(indices.dims.len());
    for d in &indices.dims {
        let Some(i) = d.value() else { return Ok(()) };
        if i >= len || i < -len {
            return Err(fail("indices must be in [-rank, rank-1]."));
        }
        let i = usize::try_from(if i < 0 { i + len } else { i }).unwrap_or(0);
        out.push(data.dims[i].clone());
    }
    if !out.is_empty() {
        ctx.write(ShapeData { dims: out, scalar: indices.scalar });
    }
    Ok(())
}

/// `Slice` of a list by constant starts, ends, axes and steps.
///
/// # Errors
///
/// A step of zero.
pub fn slice(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    let n = ctx.node.inputs.len();
    let axes = if n >= 4 {
        match ctx.input_data(3) {
            Some(a) => Some(a.clone()),
            None => return Ok(()),
        }
    } else {
        None
    };
    let steps = if n >= 5 {
        match ctx.input_data(4) {
            Some(s) => Some(s.clone()),
            None => return Ok(()),
        }
    } else {
        None
    };
    let (Some(data), Some(starts), Some(ends)) =
        (ctx.input_data(0).cloned(), ctx.input_data(1).cloned(), ctx.input_data(2).cloned())
    else {
        return Ok(());
    };
    if starts.dims.len() != ends.dims.len() {
        return Err(fail(format!(
            "Input rank for starts and ends should be the same: ({}) vs ({}).",
            starts.dims.len(),
            ends.dims.len()
        )));
    }
    let first_axis =
        axes.as_ref().is_none_or(|a| a.dims.len() == 1 && a.dims[0].value().unwrap_or(0) == 0);
    if !first_axis || starts.dims.len() != 1 {
        return Ok(());
    }
    let mut step = 1;
    if let Some(s) = steps {
        let (true, Some(v)) = (s.dims.len() == 1, s.dims[0].value()) else { return Ok(()) };
        step = v;
    }
    let len = i64::try_from(data.dims.len()).unwrap_or(i64::MAX);
    let (start, end) = slice_bounds(
        len,
        starts.dims[0].value().unwrap_or(0),
        ends.dims[0].value().unwrap_or(0),
        step,
    )?;
    let mut out = Vec::new();
    let mut i = start;
    while (step > 0 && i < end) || (step < 0 && i > end) {
        out.push(data.dims[usize::try_from(i).unwrap_or(0)].clone());
        i += step;
    }
    if !out.is_empty() {
        ctx.write(ShapeData::list(out));
    }
    Ok(())
}

/// The start and end of a slice of a dimension, clamped to it as the format does.
///
/// # Errors
///
/// A step of zero.
pub fn slice_bounds(
    len: i64,
    start: i64,
    end: i64,
    step: i64,
) -> Result<(i64, i64), InferenceFailure> {
    if step == 0 {
        return Err(fail("'step' cannot be 0 for Slice"));
    }
    if len == 0 {
        return Ok((0, 0));
    }
    let start = if start < 0 { start.saturating_add(len) } else { start };
    let end = if end < 0 { end.saturating_add(len) } else { end };
    if step < 0 {
        Ok((start.clamp(0, len - 1), end.clamp(-1, len - 1)))
    } else {
        Ok((start.clamp(0, len), end.clamp(0, len)))
    }
}

/// The axes of `Squeeze` and `Unsqueeze`: the attribute before opset 13, the second input from 13 on.
fn axes(ctx: &DataPropagationContext<'_>) -> Option<Vec<i64>> {
    if let Some(a) = ctx.attribute("axes").and_then(Attribute::as_ints) {
        return Some(a.to_vec());
    }
    let d = ctx.input_data(1)?;
    d.dims.iter().map(ShapeValue::value).collect()
}

/// The sizes of a list of several elements, all known, and its axes normalized to its length, as the original's own
/// propagation of `Squeeze` and `Unsqueeze` reads them; `None` when it declines.
fn known_list_and_axes(
    ctx: &DataPropagationContext<'_>,
    data: &ShapeData,
) -> Option<(Vec<i64>, Vec<usize>)> {
    if data.scalar || data.dims.len() < 2 {
        return None;
    }
    let values: Vec<i64> = data.dims.iter().map(ShapeValue::value).collect::<Option<_>>()?;
    let rank = i64::try_from(values.len()).ok()?;
    let axes = axes(ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|a| {
            let a = if a < 0 { a + rank } else { a };
            if (0..rank).contains(&a) { usize::try_from(a).ok() } else { None }
        })
        .collect::<Option<Vec<usize>>>()?;
    Some((values, axes))
}

/// `Squeeze`: a list of one element squeezed on its axis gives a scalar; a list of several known sizes loses the
/// elements at its axes, or its ones when it has none, as the original's own propagation does.
///
/// # Errors
///
/// Never.
pub fn squeeze(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    let Some(data) = ctx.input_data(0).cloned() else { return Ok(()) };
    if data.scalar {
        ctx.write(data);
        return Ok(());
    }
    if let Some((values, axes)) = known_list_and_axes(ctx, &data) {
        let kept = values
            .iter()
            .enumerate()
            .filter(|&(i, &v)| if axes.is_empty() { v != 1 } else { !axes.contains(&i) })
            .map(|(_, &v)| ShapeValue::Value(v))
            .collect();
        ctx.write(ShapeData::list(kept));
        return Ok(());
    }
    let squeezes = match axes(ctx) {
        Some(a) => a.len() == 1 && (a[0] == 0 || a[0] == -1),
        None => ctx.node.inputs.get(1).is_none_or(Option::is_none),
    };
    if squeezes && data.dims.len() == 1 {
        ctx.write(ShapeData::scalar(data.dims[0].clone()));
    } else if !squeezes {
        ctx.write(data);
    }
    Ok(())
}

/// `Unsqueeze`: a scalar unsqueezed on axis 0 gives a list of one element; a list of one element declines; a list of
/// several known sizes takes a 1 before each element at its axes, as the original's own propagation does.
///
/// # Errors
///
/// Never.
pub fn unsqueeze(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    let Some(data) = ctx.input_data(0).cloned() else { return Ok(()) };
    if data.scalar && axes(ctx).is_some_and(|a| a.len() == 1 && (a[0] == 0 || a[0] == -1)) {
        ctx.write(ShapeData::list(data.dims));
    } else if let Some((values, axes)) = known_list_and_axes(ctx, &data)
        && !axes.is_empty()
    {
        let mut out = Vec::with_capacity(values.len() + axes.len());
        for (i, v) in values.into_iter().enumerate() {
            if axes.contains(&i) {
                out.push(ShapeValue::Value(1));
            }
            out.push(ShapeValue::Value(v));
        }
        ctx.write(ShapeData::list(out));
    }
    Ok(())
}

/// The arithmetic of the four operators on two sizes.
#[derive(Clone, Copy, Debug)]
enum Arith {
    Add,
    Sub,
    Mul,
    Div,
}

fn arith(ctx: &mut DataPropagationContext<'_>, op: Arith) -> Result<(), InferenceFailure> {
    let (Some(a), Some(b)) = (ctx.input_data(0).cloned(), ctx.input_data(1).cloned()) else {
        return Ok(());
    };
    let (la, lb) = (a.dims.len(), b.dims.len());
    if la != lb && la != 1 && lb != 1 {
        return Err(fail(format!(
            "Invalid rank for {} broadcasting: ({la}) vs ({lb}).",
            ctx.node.op_type
        )));
    }
    let n = if la == 1 { lb } else { la };
    let pick = |d: &ShapeData, i: usize| d.dims[if d.dims.len() == 1 { 0 } else { i }].value();
    let out: Vec<ShapeValue> = (0..n)
        .map(|i| {
            let v = match (op, pick(&a, i), pick(&b, i)) {
                (Arith::Add, Some(p), Some(q)) => p.checked_add(q),
                (Arith::Sub, Some(p), Some(q)) => p.checked_sub(q),
                (Arith::Mul, Some(p), Some(q)) => p.checked_mul(q),
                (Arith::Div, Some(p), Some(q)) => p.checked_div(q),
                _ => None,
            };
            v.map_or(ShapeValue::Unknown, ShapeValue::Value)
        })
        .collect();
    ctx.write(ShapeData { dims: out, scalar: a.scalar && b.scalar });
    Ok(())
}

/// `Add` on sizes.
///
/// # Errors
///
/// Data of two lengths that do not broadcast.
pub fn add(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    arith(ctx, Arith::Add)
}

/// `Sub` on sizes.
///
/// # Errors
///
/// Data of two lengths that do not broadcast.
pub fn sub(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    arith(ctx, Arith::Sub)
}

/// `Mul` on sizes.
///
/// # Errors
///
/// Data of two lengths that do not broadcast.
pub fn mul(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    arith(ctx, Arith::Mul)
}

/// `Div` on sizes, the original's own propagation.
///
/// # Errors
///
/// Data of two lengths that do not broadcast.
pub fn div(ctx: &mut DataPropagationContext<'_>) -> Result<(), InferenceFailure> {
    arith(ctx, Arith::Div)
}
