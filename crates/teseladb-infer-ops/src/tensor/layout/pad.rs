// Origin: 64b7c3367a2d080fd1d88e6c5a4a66320eb1835d6b58a1b1825add4916b63052
// Origin: 31a2be3ccb45826ee1866a4edd42169bfad46b80fee394282385110c7f66b264
// Origin: 320e82688a3a9a9560819086f8a93c2ec476e95bf939c893592fdb47ec3543e1
//! Pad (026 T244, FR-117), from the original's kernel on the CPU (`pad` and `padbase` of `core/providers/cpu/tensor`).
//! Up to opset 10 the pads and the float value are attributes; from opset 11 the pads are an int64 input (a vector, or
//! a matrix of one row), the value an optional input of the data's type (0 without it) and, from opset 18, an optional
//! input of int32 or int64 axes says which axes the pads are for. `mode` is constant (the default), reflect, edge or
//! wrap. A negative pad removes elements from that side before the others are added. The output dimension of each
//! axis is the input's plus both pads; along it, the input's elements left after the negative pads (the extent) are
//! copied and each added element is the value (constant), the nearest element (edge), the element mirrored around
//! the border without repeating it (reflect, at most `extent - 1` on each side) or the element taken modulo the extent
//! (wrap). An empty input pads with the value in constant mode, and is refused in edge and reflect mode when an empty
//! axis would be padded, and in wrap mode. An extent of 0 on some axis fills the output with the value in constant
//! mode and is refused in the others. The original walks the output once, writing each block of pads between the
//! copied runs; here a table per axis gives the input index of each output index, checked against the axis's
//! dimension when it is built, and the output is filled row by row from the tables.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, T, def, shape_of};

const STATIC_TYPES: &[DataType] = &[DataType::F32, DataType::F64];
const PAD11_TYPES: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I32,
    DataType::I64,
    DataType::U32,
    DataType::U64,
    DataType::I8,
    DataType::U8,
];
const PAD13_TYPES: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I32,
    DataType::I64,
    DataType::U32,
    DataType::U64,
    DataType::I8,
    DataType::U8,
    DataType::Bool,
];
const PAD13_RANGES: &[Range] = &[
    (13, Some(17)),
    (18, Some(18)),
    (19, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
    (25, None),
];

/// The padding mode, numbered as the original numbers it in its messages.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Constant = 0,
    Reflect = 1,
    Edge = 2,
    Wrap = 3,
}

/// The kernel of Pad: its mode and, up to opset 10, its pads and value.
struct Pad {
    mode: Mode,
    attributes: Option<(Vec<i64>, f32)>,
}

fn mode_of(info: &KernelInfo<'_>) -> Result<Mode, KernelError> {
    match info.attr_string_or("mode", b"constant")? {
        b"constant" => Ok(Mode::Constant),
        b"reflect" => Ok(Mode::Reflect),
        b"edge" => Ok(Mode::Edge),
        b"wrap" => Ok(Mode::Wrap),
        _ => Err(KernelError::Invalid("Invalid 'mode' attribute value".into())),
    }
}

fn create_static(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let pads = info
        .attr_ints("pads")
        .map_err(|_| KernelError::Invalid("Invalid 'pads' attribute value".into()))?
        .to_vec();
    let value = info.attr_float_or("value", 0.0)?;
    Ok(Box::new(Pad { mode: mode_of(info)?, attributes: Some((pads, value)) }))
}

/// The kernel with its pads and value as inputs: that of opset 11 on and of the original's own domain (`pad.cc`
/// registers it there for float).
pub(crate) fn create_dynamic(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Pad { mode: mode_of(info)?, attributes: None }))
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// Dimensions as the original prints a shape: `{2,0}`.
fn shape_text(dims: &[usize]) -> String {
    let dims: Vec<String> = dims.iter().map(ToString::to_string).collect();
    format!("{{{}}}", dims.join(","))
}

/// The original's `ComputePads`: the pads of input 1, laid on the axes of input 3 when it is given.
fn dynamic_pads(ctx: &KernelContext<'_>, rank: usize) -> Result<Vec<i64>, KernelError> {
    let pads = ctx.required_input(1)?;
    let pads_dims = pads.shape().dims();
    if !(pads_dims.len() == 1 || (pads_dims.len() == 2 && pads_dims[0] == 1)) {
        return Err(invalid(
            "Pads tensor should be a 1D tensor of shape [2 * num_axes] or a 2D tensor of shape [1, 2 * num_axes]",
        ));
    }
    let pads = pads.as_slice::<i64>()?;
    let Some(axes) = ctx.input(3) else {
        if pads.len() != 2 * rank {
            return Err(invalid(
                "Pads tensor size should be equal to twice the input dimension count ",
            ));
        }
        return Ok(pads.to_vec());
    };
    if axes.shape().rank() != 1 {
        return Err(invalid("Axes tensor should be a 1D tensor "));
    }
    let axes: Vec<i64> = match axes.dtype() {
        DataType::I32 => axes.as_slice::<i32>()?.iter().map(|&a| i64::from(a)).collect(),
        _ => axes.as_slice::<i64>()?.to_vec(),
    };
    if pads.len() != 2 * axes.len() {
        return Err(invalid(
            "Pads tensor size should be equal to twice the number of explicitly provided axes.",
        ));
    }
    let mut all = vec![0; 2 * rank];
    let r = rank as i64;
    for (i, &axis) in axes.iter().enumerate() {
        if axis < -r || axis >= r {
            return Err(invalid(format!("axis {axis} is not in valid range [-{r},{}]", r - 1)));
        }
        let axis = if axis < 0 { axis + r } else { axis } as usize;
        all[axis] = pads[i];
        all[rank + axis] = pads[axes.len() + i];
    }
    Ok(all)
}

/// The value of input 2, or the zero of `E` without it.
fn dynamic_value<E: Element>(ctx: &KernelContext<'_>) -> Result<E, KernelError> {
    match ctx.input(2) {
        None => Ok(E::default()),
        Some(value) if value.dtype() == E::DATA_TYPE && value.len() == 1 => {
            Ok(value.as_slice::<E>()?[0])
        }
        Some(_) => Err(invalid(
            "Value tensor should be a 1D tensor of size 1 with the same type as that of the input tensor",
        )),
    }
}

/// For each axis, the input index of each output index (`None` where the value goes), built from the pads (the
/// first `rank` the starts, the others the ends), each index checked against its axis.
fn index_tables(
    dims: &[usize],
    pads: &[i64],
    mode: Mode,
    out: &[usize],
) -> Result<Vec<Vec<Option<usize>>>, KernelError> {
    let rank = dims.len();
    (0..rank)
        .map(|axis| {
            let (pre, post) = (pads[axis], pads[rank + axis]);
            // The elements a negative pad removes are skipped from the start.
            let start = (-pre).max(0);
            let extent = (dims[axis] as i64 + pre.min(0) + post.min(0)).max(0);
            let added_before = pre.max(0);
            (0..out[axis] as i64)
                .map(|j| {
                    let k = j - added_before;
                    let k = match mode {
                        Mode::Constant if (0..extent).contains(&k) => Some(k),
                        Mode::Constant => None,
                        Mode::Edge => Some(k.clamp(0, extent - 1)),
                        Mode::Reflect if k < 0 => Some(-k),
                        Mode::Reflect if k >= extent => Some(2 * (extent - 1) - k),
                        Mode::Reflect => Some(k),
                        Mode::Wrap => Some(k.rem_euclid(extent)),
                    };
                    match k {
                        None => Ok(None),
                        Some(k) if (0..extent).contains(&k) => Ok(Some((start + k) as usize)),
                        Some(k) => Err(invalid(format!(
                            "Pad: index {} of axis {axis} is outside its dimension {}",
                            start + k,
                            dims[axis]
                        ))),
                    }
                })
                .collect()
        })
        .collect()
}

/// Fills `y` of `out` from `x` of `dims` through the tables: a row of the innermost axis at a time.
fn fill<E: Element>(
    x: &[E],
    dims: &[usize],
    tables: &[Vec<Option<usize>>],
    out: &[usize],
    value: E,
    y: &mut [E],
) {
    let rank = dims.len();
    let mut strides = vec![1usize; rank];
    for k in (0..rank - 1).rev() {
        strides[k] = strides[k + 1] * dims[k + 1];
    }
    let inner = &tables[rank - 1];
    let mut index = vec![0usize; rank - 1];
    for row in y.chunks_exact_mut(out[rank - 1]) {
        let base: Option<usize> =
            (0..rank - 1).try_fold(0, |acc, k| tables[k][index[k]].map(|i| acc + i * strides[k]));
        for (v, &i) in row.iter_mut().zip(inner) {
            *v = match (base, i) {
                (Some(base), Some(i)) => x[base + i],
                _ => value,
            };
        }
        for k in (0..rank - 1).rev() {
            index[k] += 1;
            if index[k] < out[k] {
                break;
            }
            index[k] = 0;
        }
    }
}

/// The original's `PadImpl` for elements of type `E`.
fn pad<E: Element>(
    ctx: &mut KernelContext<'_>,
    pads: &[i64],
    mode: Mode,
    value: E,
) -> Result<(), KernelError> {
    let x = ctx.required_input(0)?;
    let dims = x.shape().dims().to_vec();
    let rank = dims.len();
    if rank == 0 {
        return Err(invalid("Input tensor has no dimensions"));
    }
    if pads.len() != 2 * rank {
        return Err(invalid("'pads' has wrong number of values"));
    }
    let mut out = Vec::with_capacity(rank);
    for (axis, &dim) in dims.iter().enumerate() {
        let size =
            (dim as i64).checked_add(pads[axis]).and_then(|s| s.checked_add(pads[rank + axis]));
        match size {
            Some(size) if size >= 0 => out.push(size as usize),
            _ => {
                return Err(invalid(format!(
                    "Pad: the output dimension of axis {axis} is negative for input shape {}",
                    shape_text(&dims)
                )));
            }
        }
    }
    if x.is_empty() {
        return pad_empty_input(ctx, &dims, &out, mode, value);
    }
    let extents: Vec<i64> = (0..rank)
        .map(|a| (dims[a] as i64 + pads[a].min(0) + pads[rank + a].min(0)).max(0))
        .collect();
    if extents.contains(&0) {
        if mode != Mode::Constant {
            return Err(invalid(format!(
                "Pad: invalid mode: {} with zero effective input extent",
                mode as i32
            )));
        }
        let y = ctx.required_output(0, shape_of(&out)?)?;
        y.as_mut_slice::<E>()?.fill(value);
        return Ok(());
    }
    if mode == Mode::Reflect {
        check_reflect(&dims, pads, &extents)?;
    }
    let tables = index_tables(&dims, pads, mode, &out)?;
    let y = ctx.required_output(0, shape_of(&out)?)?;
    // Not empty: an output dimension of 0 has an extent of 0 (`dim + pre + post = 0` and the extent is at most that),
    // which returned above.
    fill(x.as_slice::<E>()?, &dims, &tables, &out, value, y.as_mut_slice::<E>()?);
    Ok(())
}

/// The original's checks of reflect mode: an extent of 2 at least on each padded axis, and pads of at most
/// `extent - 1`.
fn check_reflect(dims: &[usize], pads: &[i64], extents: &[i64]) -> Result<(), KernelError> {
    let rank = dims.len();
    for (axis, &extent) in extents.iter().enumerate() {
        let (pre, post) = (pads[axis].max(0), pads[rank + axis].max(0));
        if (pre > 0 || post > 0) && extent < 2 {
            return Err(invalid(format!(
                "Pad reflect requires axis length >= 2 after slicing. Input shape:{}",
                shape_text(dims)
            )));
        }
        for (side, pad) in [("pre", pre), ("post", post)] {
            if pad > extent - 1 {
                return Err(invalid(format!(
                    "Pad reflect: {side}-pad ({pad}) exceeds maximum allowed ({}) for axis {axis}. Input shape:{}",
                    extent - 1,
                    shape_text(dims)
                )));
            }
        }
    }
    Ok(())
}

/// The original's `PadInputWithDimValueOfZero`: an empty input padded with the value in constant mode.
fn pad_empty_input<E: Element>(
    ctx: &mut KernelContext<'_>,
    dims: &[usize],
    out: &[usize],
    mode: Mode,
    value: E,
) -> Result<(), KernelError> {
    let name = match mode {
        Mode::Constant => None,
        Mode::Edge => Some("edge"),
        Mode::Reflect => Some("reflect"),
        Mode::Wrap => return Err(invalid(format!("Unexpected mode of {}", mode as i32))),
    };
    if let Some(name) = name
        && dims.iter().zip(out).any(|(&d, &o)| d == 0 && o > 0)
    {
        return Err(invalid(format!(
            "Cannot use '{name}' mode to pad dimension with a value of 0. Input shape:{}",
            shape_text(dims)
        )));
    }
    let y = ctx.required_output(0, shape_of(out)?)?;
    if mode == Mode::Constant {
        y.as_mut_slice::<E>()?.fill(value);
    }
    Ok(())
}

/// Pads with the attributes' value, a float, for the float and double of the kernels up to opset 10.
fn pad_static(
    ctx: &mut KernelContext<'_>,
    dtype: DataType,
    pads: &[i64],
    mode: Mode,
    value: f32,
) -> Result<(), KernelError> {
    match dtype {
        DataType::F32 => pad::<f32>(ctx, pads, mode, value),
        DataType::F64 => pad::<f64>(ctx, pads, mode, f64::from(value)),
        other => Err(invalid(format!("Unsupported input data type of {other}"))),
    }
}

/// Pads with the value of input 2, of the data's type.
fn pad_dynamic<E: Element>(
    ctx: &mut KernelContext<'_>,
    pads: &[i64],
    mode: Mode,
) -> Result<(), KernelError> {
    let value = dynamic_value::<E>(ctx)?;
    pad::<E>(ctx, pads, mode, value)
}

impl OpKernel for Pad {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x: &Tensor<'_> = ctx.required_input(0)?;
        let (dtype, rank) = (x.dtype(), x.shape().rank());
        if let Some((pads, value)) = &self.attributes {
            return pad_static(ctx, dtype, pads, self.mode, *value);
        }
        let pads = dynamic_pads(ctx, rank)?;
        with_element!(dtype, E => pad_dynamic::<E>(ctx, &pads, self.mode))
    }
}

/// Registers the kernels of Pad.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(def("Pad", (2, Some(10)), &[(T, STATIC_TYPES)]), create_static)?;
    registry.register(def("Pad", (11, Some(12)), &[(T, PAD11_TYPES)]), create_dynamic)?;
    for &range in PAD13_RANGES {
        registry.register(def("Pad", range, &[(T, PAD13_TYPES)]), create_dynamic)?;
    }
    Ok(())
}
