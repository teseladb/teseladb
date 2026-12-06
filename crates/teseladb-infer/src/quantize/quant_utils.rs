//! Scales and zero points.

use crate::tensor::DataType;

/// The range of a type.
pub(crate) fn get_qmin_qmax(_qtype: DataType, _reduce_range: bool, _symmetric: bool) -> (i32, i32) {
    (0, 0)
}

/// The zero point and the scale of a range.
pub(crate) fn compute_scale_zp(
    _rmin: f32,
    _rmax: f32,
    _qmin: i32,
    _qmax: i32,
    _symmetric: bool,
) -> (i32, f32) {
    (0, 0.0)
}
