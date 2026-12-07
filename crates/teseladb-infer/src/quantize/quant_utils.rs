// Origin: 0a0afa92f77e7210e1d42758c34762b2185b7cb1e1053143159ea3e63e5bc369
//! The ranges, scales and zero points of 8-bit quantization (026 FR-127), from the original's `quant_utils`.
//!
//! The arithmetic follows the original's NumPy step by step, because the 8-bit weights, scales and zero points must
//! be the same bytes: the range is widened to hold zero in `f32`, its width is taken in `f32` and divided by the
//! quantized range in `f64`, the zero point is rounded half to even in `f64`, the scale goes back to `f32`, and each
//! value is divided by the scale in `f32`, rounded half to even, moved by the zero point and clipped to the full range
//! of its type, also under the reduced range.

use crate::tensor::DataType;

/// The quantized value of a weight, a scale and a zero point, and the names a quantized value goes by.
pub(crate) const TENSOR_NAME_QUANT_SUFFIX: &str = "_quantized";

/// The full, symmetric and reduced ranges of the 8-bit types, as the original's tables.
const INT8_RANGE: (i32, i32) = (-128, 127);
const UINT8_RANGE: (i32, i32) = (0, 255);
const INT8_SYMMETRIC_RANGE: (i32, i32) = (-127, 127);
const INT8_REDUCED_RANGE: (i32, i32) = (-64, 64);
const UINT8_REDUCED_RANGE: (i32, i32) = (0, 127);

/// The range of `qtype`: the reduced one, the symmetric one for a signed type, or the full one. Only the 8-bit types
/// reach here: the weights of dynamic quantization are 8-bit and its activations unsigned 8-bit.
pub(crate) fn get_qmin_qmax(qtype: DataType, reduce_range: bool, symmetric: bool) -> (i32, i32) {
    let signed = qtype == DataType::I8;
    match (reduce_range, symmetric && signed, signed) {
        (true, _, true) => INT8_REDUCED_RANGE,
        (true, _, false) => UINT8_REDUCED_RANGE,
        (false, true, _) => INT8_SYMMETRIC_RANGE,
        (false, false, true) => INT8_RANGE,
        (false, false, false) => UINT8_RANGE,
    }
}

/// The width of the range of `qtype`.
pub(crate) fn get_qrange(qtype: DataType) -> i32 {
    let (qmin, qmax) = get_qmin_qmax(qtype, false, false);
    qmax - qmin
}

/// NumPy's `minimum` and `maximum`: a NaN on either side gives NaN.
pub(crate) fn np_minimum(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() { f32::NAN } else { a.min(b) }
}

pub(crate) fn np_maximum(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() { f32::NAN } else { a.max(b) }
}

/// The zero point and the scale for the relation `r = s(q - z)` over `[rmin, rmax]`, as the original's
/// `compute_scale_zp`: the range holds zero, a symmetric range is `[-absmax, absmax]`, and a scale under the smallest
/// normal `f32` becomes 1 with a zero point of 0.
pub(crate) fn compute_scale_zp(
    rmin: f32,
    rmax: f32,
    qmin: i32,
    qmax: i32,
    symmetric: bool,
) -> (i32, f32) {
    let mut rmin = np_minimum(rmin, 0.0);
    let mut rmax = np_maximum(rmax, 0.0);
    if symmetric {
        let absmax = np_maximum(rmin.abs(), rmax.abs());
        rmin = -absmax;
        rmax = absmax;
    }
    // The width of the range in single precision, as the 1.29.0 tool whose results the references pin; when it
    // overflows, in double precision, as the fix of 1.31.1 (which takes it in double precision always, a change of one
    // unit in the last place of some scales against those references).
    let narrow = rmax - rmin;
    let dr = if narrow.is_finite() { f64::from(narrow) } else { f64::from(rmax) - f64::from(rmin) };
    let dq = f64::from(qmax) - f64::from(qmin);
    let scale = dr / dq;
    if scale < f64::from(f32::MIN_POSITIVE) {
        return (0, 1.0);
    }
    let zero_point = if symmetric {
        (f64::from(qmin + qmax) / 2.0).round_ties_even()
    } else {
        (f64::from(qmin) - f64::from(rmin) / scale).round_ties_even()
    };
    // The zero point lies in [qmin, qmax]; the cast is NumPy's to the 8-bit type of the range.
    (zero_point as i32, scale as f32)
}

/// NumPy's `min` and `max` of the values: NaN when one of them is NaN.
fn min_max(data: &[f32]) -> (f32, f32) {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for &v in data {
        lo = np_minimum(lo, v);
        hi = np_maximum(hi, v);
    }
    (lo, hi)
}

/// The zero point and the scale of `data`, as the original's `compute_data_quant_params` for an 8-bit type.
pub(crate) fn compute_data_quant_params(
    data: &[f32],
    qtype: DataType,
    symmetric: bool,
    reduce_range: bool,
) -> (i32, f32) {
    if data.is_empty() {
        return (0, 1.0);
    }
    let (rmin, rmax) = min_max(data);
    let (qmin, qmax) = get_qmin_qmax(qtype, reduce_range, symmetric);
    compute_scale_zp(rmin, rmax, qmin, qmax, symmetric)
}

/// The values of `data` quantized with `scale` and `zero_point`, clipped to the full range of `qtype`, as the
/// original's `quantize_nparray`.
pub(crate) fn quantize_nparray(
    qtype: DataType,
    data: &[f32],
    scale: f32,
    zero_point: i32,
) -> Vec<i32> {
    let (qmin, qmax) = get_qmin_qmax(qtype, false, false);
    // The zero point is an 8-bit value: exact in f32.
    let zp = zero_point as f32;
    data.iter()
        .map(|&v| {
            let q = (v / scale).round_ties_even() + zp;
            // In range after the clip; NaN stays NaN in NumPy and its cast is not defined: 0 here.
            q.clamp(qmin as f32, qmax as f32) as i32
        })
        .collect()
}

/// The zero point, the scale and the quantized values of `data`, as the original's `quantize_data`.
pub(crate) fn quantize_data(
    data: &[f32],
    qtype: DataType,
    symmetric: bool,
    reduce_range: bool,
) -> (i32, f32, Vec<i32>) {
    let (zero_point, scale) = compute_data_quant_params(data, qtype, symmetric, reduce_range);
    let quantized = quantize_nparray(qtype, data, scale, zero_point);
    (zero_point, scale, quantized)
}

/// The bytes of 8-bit values: each is in the range of its type, so its low byte is its two's complement.
pub(crate) fn to_bytes(values: &[i32]) -> Vec<u8> {
    values.iter().map(|&v| v.to_le_bytes()[0]).collect()
}

/// The `f32` values of little-endian bytes.
pub(crate) fn f32s(bytes: &[u8]) -> Vec<f32> {
    let (chunks, _) = bytes.as_chunks::<4>();
    chunks.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// The little-endian bytes of `f32` values.
pub(crate) fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A normalized axis of a tensor of rank `rank`, as the original's `normalize_axis`.
pub(crate) fn normalize_axis(axis: i64, rank: usize) -> Option<usize> {
    let rank = i64::try_from(rank).ok()?;
    let norm = if axis < 0 { axis + rank } else { axis };
    (0..rank).contains(&norm).then(|| usize::try_from(norm).ok()).flatten()
}
