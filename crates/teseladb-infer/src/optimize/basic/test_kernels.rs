//! Kernels of the operators the tests of constant folding run, written for those tests: the operator kernels live in
//! teseladb-infer-ops, which depends on this crate. Each one computes over `f64` and writes the element type its output
//! is planned with. The optimization pipeline (T296) runs the folded graphs with the real kernels.

use crate::exec::kernel::{KernelContext, KernelError, KernelInfo, OpKernel};
use crate::exec::registry::{KernelDef, KernelRegistry};
use crate::model::{AttrValue, TensorValue};
use crate::tensor::{DataType, Element, Tensor, TensorShape};

/// The last version the kernels take.
const LAST_VERSION: i64 = 30;

type Compute = fn(&Stand, &mut KernelContext<'_>) -> Result<(), KernelError>;

/// A kernel of the tests: its computation and what it read from its node when it was built.
struct Stand {
    compute: Compute,
    /// The `axes` attribute of an Unsqueeze or a Squeeze of an older version.
    axes: Option<Vec<i64>>,
    /// The `axis` attribute of a Flatten.
    axis: Option<i64>,
    /// The `perm` attribute of a Transpose.
    perm: Option<Vec<i64>>,
    /// The element of the `value` attribute of a ConstantOfShape.
    fill: f64,
}

impl OpKernel for Stand {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        (self.compute)(self, ctx)
    }
}

fn invalid(what: &str) -> KernelError {
    KernelError::Invalid(what.to_string())
}

macro_rules! by_type {
    ($dtype:expr, $f:ident, $($arg:expr),*) => {
        match $dtype {
            DataType::Bool => $f::<bool>($($arg),*),
            DataType::I8 => $f::<i8>($($arg),*),
            DataType::U8 => $f::<u8>($($arg),*),
            DataType::I16 => $f::<i16>($($arg),*),
            DataType::U16 => $f::<u16>($($arg),*),
            DataType::I32 => $f::<i32>($($arg),*),
            DataType::U32 => $f::<u32>($($arg),*),
            DataType::I64 => $f::<i64>($($arg),*),
            DataType::U64 => $f::<u64>($($arg),*),
            DataType::F32 => $f::<f32>($($arg),*),
            DataType::F64 => $f::<f64>($($arg),*),
        }
    };
}

/// An element as `f64` and back; the tests hold values every type represents exactly.
trait Num: Element {
    fn to_f64(self) -> f64;
    fn from_f64(v: f64) -> Self;
}

macro_rules! num {
    ($($t:ty),*) => {$(
        impl Num for $t {
            #[allow(clippy::cast_precision_loss, clippy::cast_lossless)]
            fn to_f64(self) -> f64 {
                self as f64
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
            fn from_f64(v: f64) -> Self {
                v as $t
            }
        }
    )*};
}

num!(i8, u8, i16, u16, i32, u32, i64, u64, f32, f64);

impl Num for bool {
    fn to_f64(self) -> f64 {
        f64::from(u8::from(self))
    }
    fn from_f64(v: f64) -> Self {
        v != 0.0
    }
}

fn read_as<T: Num>(t: &Tensor<'_>) -> Result<Vec<f64>, KernelError> {
    Ok(t.as_slice::<T>()?.iter().map(|&v| v.to_f64()).collect())
}

fn read(t: &Tensor<'_>) -> Result<Vec<f64>, KernelError> {
    by_type!(t.dtype(), read_as, t)
}

fn write_as<T: Num>(t: &mut Tensor<'static>, values: &[f64]) -> Result<(), KernelError> {
    for (o, &v) in t.as_mut_slice::<T>()?.iter_mut().zip(values) {
        *o = T::from_f64(v);
    }
    Ok(())
}

/// Writes output `index` with `dims` and `values`.
fn write(
    ctx: &mut KernelContext<'_>,
    index: usize,
    dims: &[usize],
    values: &[f64],
) -> Result<(), KernelError> {
    let shape = TensorShape::new(dims).map_err(|e| invalid(&e.to_string()))?;
    let Some(out) = ctx.output(index, shape)? else { return Ok(()) };
    let dtype = out.dtype();
    by_type!(dtype, write_as, out, values)
}

fn input(ctx: &KernelContext<'_>, index: usize) -> Result<(Vec<usize>, Vec<f64>), KernelError> {
    let t = ctx.required_input(index)?;
    Ok((t.shape().dims().to_vec(), read(t)?))
}

fn identity(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (dims, values) = input(ctx, 0)?;
    write(ctx, 0, &dims, &values)
}

/// The axes of input 1, or of the `axes` attribute, made positive for `rank`.
fn axes(stand: &Stand, ctx: &KernelContext<'_>, rank: usize) -> Result<Vec<usize>, KernelError> {
    let given: Vec<i64> = match ctx.input(1) {
        #[allow(clippy::cast_possible_truncation)]
        Some(t) => read(t)?.iter().map(|&v| v as i64).collect(),
        None => stand.axes.clone().unwrap_or_default(),
    };
    let rank = i64::try_from(rank).map_err(|_| invalid("rank"))?;
    given
        .iter()
        .map(|&a| usize::try_from(if a < 0 { a + rank } else { a }).map_err(|_| invalid("axis")))
        .collect()
}

/// Reshape, Unsqueeze, Squeeze and Flatten: the elements as they are, with the dimensions the operator gives.
fn reshaped(stand: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (dims, values) = input(ctx, 0)?;
    let dims = match ctx.op_type() {
        "Unsqueeze" => {
            let rank = dims.len() + axes(stand, ctx, dims.len() + 1)?.len();
            let axes = axes(stand, ctx, rank)?;
            let mut rest = dims.iter();
            (0..rank)
                .map(|i| if axes.contains(&i) { 1 } else { *rest.next().unwrap_or(&1) })
                .collect()
        }
        "Squeeze" => {
            let axes = axes(stand, ctx, dims.len())?;
            let keep = |(i, d): &(usize, &usize)| {
                if axes.is_empty() { **d != 1 } else { !axes.contains(i) }
            };
            dims.iter().enumerate().filter(keep).map(|(_, &d)| d).collect()
        }
        "Flatten" => {
            let axis = usize::try_from(stand.axis.unwrap_or(1)).map_err(|_| invalid("axis"))?;
            vec![dims[..axis].iter().product(), dims[axis..].iter().product()]
        }
        _ => {
            let (_, shape) = input(ctx, 1)?;
            let mut out: Vec<usize> = Vec::with_capacity(shape.len());
            let mut unknown = None;
            for (i, &s) in shape.iter().enumerate() {
                if s == 0.0 {
                    out.push(dims[i]);
                } else if s < 0.0 {
                    unknown = Some(i);
                    out.push(1);
                } else {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    out.push(s as usize);
                }
            }
            if let Some(i) = unknown {
                out[i] = values.len() / out.iter().product::<usize>().max(1);
            }
            out
        }
    };
    write(ctx, 0, &dims, &values)
}

fn strides(dims: &[usize]) -> Vec<usize> {
    let mut s = vec![1; dims.len()];
    for i in (0..dims.len().saturating_sub(1)).rev() {
        s[i] = s[i + 1] * dims[i + 1];
    }
    s
}

/// The dimensions `a` and `b` broadcast to.
fn broadcast(a: &[usize], b: &[usize]) -> Result<Vec<usize>, KernelError> {
    let rank = a.len().max(b.len());
    let at = |d: &[usize], i: usize| if i + d.len() < rank { 1 } else { d[i + d.len() - rank] };
    (0..rank)
        .map(|i| match (at(a, i), at(b, i)) {
            (x, y) if x == y || y == 1 => Ok(x),
            (1, y) => Ok(y),
            _ => Err(invalid("shapes do not broadcast")),
        })
        .collect()
}

/// The elements of `values` of `dims` read at each index of `out`, broadcast.
fn spread(dims: &[usize], values: &[f64], out: &[usize]) -> Vec<f64> {
    let total: usize = out.iter().product();
    let in_strides = strides(dims);
    let out_strides = strides(out);
    let offset = out.len() - dims.len();
    (0..total)
        .map(|flat| {
            let mut index = 0;
            for (k, &d) in dims.iter().enumerate() {
                let coord = (flat / out_strides[k + offset]) % out[k + offset];
                index += if d == 1 { 0 } else { coord * in_strides[k] };
            }
            values[index]
        })
        .collect()
}

fn binary(ctx: &mut KernelContext<'_>, f: fn(f64, f64) -> f64) -> Result<(), KernelError> {
    let (da, a) = input(ctx, 0)?;
    let (db, b) = input(ctx, 1)?;
    let out = broadcast(&da, &db)?;
    let values: Vec<f64> = spread(&da, &a, &out)
        .into_iter()
        .zip(spread(&db, &b, &out))
        .map(|(x, y)| f(x, y))
        .collect();
    write(ctx, 0, &out, &values)
}

fn add(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    binary(ctx, |x, y| x + y)
}

fn sub(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    binary(ctx, |x, y| x - y)
}

fn mul(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    binary(ctx, |x, y| x * y)
}

fn div(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    binary(ctx, |x, y| x / y)
}

/// The dimensions of a shape given as a tensor of int64, refused when one is negative or their product overflows.
fn dims_of(values: &[f64]) -> Result<Vec<usize>, KernelError> {
    #[allow(clippy::cast_possible_truncation)]
    let dims: Vec<i64> = values.iter().map(|&v| v as i64).collect();
    let shape = TensorShape::from_i64(&dims).map_err(|e| invalid(&e.to_string()))?;
    shape.size().map_err(|e| invalid(&e.to_string()))?;
    Ok(shape.dims().to_vec())
}

fn expand(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (dims, values) = input(ctx, 0)?;
    let (_, shape) = input(ctx, 1)?;
    let out = broadcast(&dims, &dims_of(&shape)?)?;
    let shape = TensorShape::new(&out).map_err(|e| invalid(&e.to_string()))?;
    shape.size().map_err(|e| invalid(&e.to_string()))?;
    let spread = spread(&dims, &values, &out);
    write(ctx, 0, &out, &spread)
}

fn constant_of_shape(stand: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (_, shape) = input(ctx, 0)?;
    let dims = dims_of(&shape)?;
    let count: usize = dims.iter().product();
    write(ctx, 0, &dims, &vec![stand.fill; count])
}

fn transpose(stand: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (dims, values) = input(ctx, 0)?;
    let rank = dims.len();
    let perm: Vec<usize> = match &stand.perm {
        Some(p) => p
            .iter()
            .map(|&a| usize::try_from(a).map_err(|_| invalid("perm")))
            .collect::<Result<_, _>>()?,
        None => (0..rank).rev().collect(),
    };
    let mut sorted = perm.clone();
    sorted.sort_unstable();
    if sorted != (0..rank).collect::<Vec<_>>() {
        return Err(invalid("perm"));
    }
    let out: Vec<usize> = perm.iter().map(|&a| dims[a]).collect();
    let in_strides = strides(&dims);
    let out_strides = strides(&out);
    let total: usize = out.iter().product();
    let moved: Vec<f64> = (0..total)
        .map(|flat| {
            let index: usize =
                (0..rank).map(|k| ((flat / out_strides[k]) % out[k]) * in_strides[perm[k]]).sum();
            values[index]
        })
        .collect();
    write(ctx, 0, &out, &moved)
}

/// Unique over the flattened input, sorted: the values, the index of each first occurrence, the index of each
/// element among the values and the count of each value.
fn unique(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (_, values) = input(ctx, 0)?;
    let mut sorted = values.clone();
    sorted.sort_by(f64::total_cmp);
    sorted.dedup();
    let position = |v: f64| sorted.iter().position(|&s| s == v).unwrap_or(0);
    let first: Vec<f64> =
        sorted.iter().map(|&s| values.iter().position(|&v| v == s).unwrap_or(0) as f64).collect();
    let inverse: Vec<f64> = values.iter().map(|&v| position(v) as f64).collect();
    let counts: Vec<f64> =
        sorted.iter().map(|&s| values.iter().filter(|&&v| v == s).count() as f64).collect();
    let n = sorted.len();
    write(ctx, 0, &[n], &sorted)?;
    write(ctx, 1, &[n], &first)?;
    write(ctx, 2, &[values.len()], &inverse)?;
    write(ctx, 3, &[n], &counts)
}

/// The axis of the `axis` attribute, made positive for `rank`.
fn axis_of(stand: &Stand, rank: usize) -> Result<usize, KernelError> {
    let axis = stand.axis.unwrap_or(0);
    let rank = i64::try_from(rank).map_err(|_| invalid("rank"))?;
    usize::try_from(if axis < 0 { axis + rank } else { axis }).map_err(|_| invalid("axis"))
}

/// Gather along the axis, the indices of any rank.
fn gather(stand: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (dims, data) = input(ctx, 0)?;
    let (index_dims, indices) = input(ctx, 1)?;
    let axis = axis_of(stand, dims.len())?;
    let outer: usize = dims[..axis].iter().product();
    let inner: usize = dims[axis + 1..].iter().product();
    let mut values = Vec::new();
    for o in 0..outer {
        for &i in &indices {
            #[allow(clippy::cast_possible_truncation)]
            let i = if i < 0.0 { i as i64 + dims[axis] as i64 } else { i as i64 };
            let i = usize::try_from(i).map_err(|_| invalid("index"))?;
            let start = (o * dims[axis] + i) * inner;
            values.extend_from_slice(&data[start..start + inner]);
        }
    }
    let out: Vec<usize> =
        dims[..axis].iter().chain(&index_dims).chain(&dims[axis + 1..]).copied().collect();
    write(ctx, 0, &out, &values)
}

/// Concat along the axis.
fn concat(stand: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let parts: Vec<(Vec<usize>, Vec<f64>)> =
        (0..ctx.input_count()).map(|i| input(ctx, i)).collect::<Result<_, _>>()?;
    let first = parts.first().map(|p| p.0.clone()).ok_or_else(|| invalid("no input"))?;
    let axis = axis_of(stand, first.len())?;
    let outer: usize = first[..axis].iter().product();
    let mut out = first.clone();
    out[axis] = parts.iter().map(|p| p.0[axis]).sum();
    let mut values = Vec::new();
    for o in 0..outer {
        for (dims, data) in &parts {
            let block: usize = dims[axis..].iter().product();
            values.extend_from_slice(&data[o * block..(o + 1) * block]);
        }
    }
    write(ctx, 0, &out, &values)
}

/// Clip between the optional minimum of input 1 and maximum of input 2.
fn clip(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (dims, x) = input(ctx, 0)?;
    let bound = |i: usize, none: f64| -> Result<f64, KernelError> {
        Ok(ctx.input(i).map(read).transpose()?.map_or(none, |v| v[0]))
    };
    let (low, high) = (bound(1, f64::NEG_INFINITY)?, bound(2, f64::INFINITY)?);
    let values: Vec<f64> = x.iter().map(|&v| v.max(low).min(high)).collect();
    write(ctx, 0, &dims, &values)
}

fn dequantize(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (dims, x) = input(ctx, 0)?;
    let (_, scale) = input(ctx, 1)?;
    let zero = ctx.input(2).map(read).transpose()?.unwrap_or_else(|| vec![0.0]);
    let values: Vec<f64> = x.iter().map(|&v| (v - zero[0]) * scale[0]).collect();
    write(ctx, 0, &dims, &values)
}

fn quantize(_: &Stand, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
    let (dims, x) = input(ctx, 0)?;
    let (_, scale) = input(ctx, 1)?;
    let zero = ctx.input(2).map(read).transpose()?.unwrap_or_else(|| vec![0.0]);
    let values: Vec<f64> =
        x.iter().map(|&v| ((v / scale[0]).round_ties_even() + zero[0]).clamp(0.0, 255.0)).collect();
    write(ctx, 0, &dims, &values)
}

fn first_element<T: Num>(data: &[u8]) -> f64 {
    T::read_le(data).to_f64()
}

/// The element of a `value` attribute, 0 when the node has none.
fn fill_of(info: &KernelInfo<'_>) -> f64 {
    match info.attribute("value") {
        Some(AttrValue::Tensor(TensorValue::Inline { dtype, data, .. }))
            if data.len() >= dtype.size() =>
        {
            by_type!(*dtype, first_element, data)
        }
        _ => 0.0,
    }
}

/// Refuses an integer divisor that is a constant holding a 0, as the original's Div refuses it when it is built.
fn check_constant_divisor(info: &KernelInfo<'_>) -> Result<(), KernelError> {
    let Some(divisor) = info.try_get_constant_input(1) else { return Ok(()) };
    let integer = !matches!(divisor.dtype(), DataType::F32 | DataType::F64 | DataType::Bool);
    if integer && read(divisor)?.contains(&0.0) {
        return Err(invalid("Integer division by zero"));
    }
    Ok(())
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    if info.def().op_name() == "Div" {
        check_constant_divisor(info)?;
    }
    let compute: Compute = match info.def().op_name() {
        "Identity" => identity,
        "Reshape" | "Unsqueeze" | "Squeeze" | "Flatten" => reshaped,
        "Add" => add,
        "Sub" => sub,
        "Mul" => mul,
        "Div" => div,
        "Expand" => expand,
        "ConstantOfShape" => constant_of_shape,
        "Transpose" => transpose,
        "Unique" => unique,
        "Clip" => clip,
        "Gather" => gather,
        "Concat" => concat,
        "DequantizeLinear" => dequantize,
        "QuantizeLinear" => quantize,
        other => return Err(invalid(other)),
    };
    Ok(Box::new(Stand {
        compute,
        axes: info.attr_ints("axes").ok().map(<[i64]>::to_vec),
        axis: info.attr_int("axis").ok(),
        perm: info.attr_ints("perm").ok().map(<[i64]>::to_vec),
        fill: fill_of(info),
    }))
}

/// The operators the kernels of the tests compute.
pub(crate) const OPERATORS: [&str; 18] = [
    "Gather",
    "Concat",
    "Identity",
    "Reshape",
    "Unsqueeze",
    "Squeeze",
    "Flatten",
    "Add",
    "Sub",
    "Mul",
    "Div",
    "Expand",
    "ConstantOfShape",
    "Transpose",
    "Unique",
    "Clip",
    "DequantizeLinear",
    "QuantizeLinear",
];

/// A registry of the kernels of the tests, one per operator, for every version and element type.
pub(crate) fn registry() -> KernelRegistry {
    let mut registry = KernelRegistry::new();
    for op in OPERATORS {
        let def = KernelDef::builder(op).since_versions(1, LAST_VERSION).build();
        registry.register(def, create).expect("one kernel per operator");
    }
    registry
}
