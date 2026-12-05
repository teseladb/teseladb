//! Broadcasting of shapes (026 FR-117), the multidirectional broadcasting of the format: the shapes are aligned on
//! their last dimension, a missing dimension counts as 1, and on each axis the sizes are equal or one of them is 1,
//! which repeats along that axis. A 0 against a 1 gives 0.
//!
//! [`broadcast_shapes`] and [`broadcast_all`] give the shape of the result, [`broadcast_strides`] the step of each
//! axis of the result in the elements of an input (0 where the input repeats), and [`broadcast_symbolic`] the shape of
//! the result before the data, keeping the named dimensions.

use std::fmt;

use super::shape::{Dim, MAX_RANK, ShapeError, SymbolicShape, TensorShape};

/// Shapes that do not broadcast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BroadcastError {
    /// Two sizes of an axis that are different and neither is 1.
    Incompatible {
        /// The axis, counted from the last dimension (0 is the last one).
        axis_from_end: usize,
        /// The size on the left.
        left: String,
        /// The size on the right.
        right: String,
    },
    /// The shape of the result is refused.
    Shape(ShapeError),
}

impl fmt::Display for BroadcastError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BroadcastError::Incompatible { axis_from_end, left, right } => write!(
                f,
                "shapes do not broadcast: sizes {left} and {right} at axis {axis_from_end} from the end"
            ),
            BroadcastError::Shape(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BroadcastError {}

impl From<ShapeError> for BroadcastError {
    fn from(e: ShapeError) -> BroadcastError {
        BroadcastError::Shape(e)
    }
}

/// Size of axis `i` counted from the end, 1 where the shape has no such axis.
fn from_end(dims: &[usize], i: usize) -> usize {
    if i < dims.len() { dims[dims.len() - 1 - i] } else { 1 }
}

/// The shape of the result of broadcasting `a` and `b`.
///
/// # Errors
///
/// [`BroadcastError::Incompatible`] for an axis with two sizes that do not broadcast.
pub fn broadcast_shapes(a: &TensorShape, b: &TensorShape) -> Result<TensorShape, BroadcastError> {
    let rank = a.rank().max(b.rank());
    let mut out = [0usize; MAX_RANK];
    for i in 0..rank {
        let (x, y) = (from_end(a.dims(), i), from_end(b.dims(), i));
        out[rank - 1 - i] = match (x, y) {
            _ if x == y => x,
            (1, _) => y,
            (_, 1) => x,
            _ => {
                return Err(BroadcastError::Incompatible {
                    axis_from_end: i,
                    left: x.to_string(),
                    right: y.to_string(),
                });
            }
        };
    }
    Ok(TensorShape::new(&out[..rank])?)
}

/// The shape of the result of broadcasting every shape of `shapes`; a scalar for none.
///
/// # Errors
///
/// As [`broadcast_shapes`].
pub fn broadcast_all(shapes: &[TensorShape]) -> Result<TensorShape, BroadcastError> {
    shapes.iter().try_fold(TensorShape::scalar(), |acc, s| broadcast_shapes(&acc, s))
}

/// For each axis of `output`, the step in elements of `input` that the axis moves: the row-major stride of the input
/// on its own axes, and 0 on an axis where the input repeats (size 1 or missing).
///
/// # Errors
///
/// [`BroadcastError::Incompatible`] when `input` does not broadcast to `output`.
pub fn broadcast_strides(
    input: &TensorShape,
    output: &TensorShape,
) -> Result<Vec<usize>, BroadcastError> {
    let (dims, out) = (input.dims(), output.dims());
    let mut strides = vec![0usize; out.len()];
    let mut stride = 1usize;
    for i in 0..out.len() {
        let (x, y) = (from_end(dims, i), out[out.len() - 1 - i]);
        if i >= dims.len() || x == 1 {
            continue;
        }
        if x != y {
            return Err(BroadcastError::Incompatible {
                axis_from_end: i,
                left: x.to_string(),
                right: y.to_string(),
            });
        }
        strides[out.len() - 1 - i] = stride;
        stride = stride.checked_mul(x).ok_or(ShapeError::Overflow)?;
    }
    if dims.len() > out.len() {
        let i = out.len();
        return Err(BroadcastError::Incompatible {
            axis_from_end: i,
            left: from_end(dims, i).to_string(),
            right: "1".to_string(),
        });
    }
    Ok(strides)
}

/// Dimension `i` counted from the end, 1 where the shape has no such axis.
fn dim_from_end(dims: &[Dim], i: usize) -> Dim {
    if i < dims.len() { dims[dims.len() - 1 - i].clone() } else { Dim::Value(1) }
}

/// The shape of the result of broadcasting `a` and `b` before the data. A name against the same name keeps it, a 1
/// gives the other dimension, a fixed size over 1 wins over a name or an unknown size (the data must agree with it),
/// and two different names or a name against an unknown size give an unknown size.
///
/// # Errors
///
/// [`BroadcastError::Incompatible`] for two fixed sizes that do not broadcast.
pub fn broadcast_symbolic(
    a: &SymbolicShape,
    b: &SymbolicShape,
) -> Result<SymbolicShape, BroadcastError> {
    let rank = a.rank().max(b.rank());
    let mut out = vec![Dim::Unknown; rank];
    for i in 0..rank {
        let (x, y) = (dim_from_end(a.dims(), i), dim_from_end(b.dims(), i));
        out[rank - 1 - i] = match (&x, &y) {
            _ if x == y => x,
            (Dim::Value(1), _) => y,
            (_, Dim::Value(1)) => x,
            (Dim::Value(p), Dim::Value(q)) => {
                return Err(BroadcastError::Incompatible {
                    axis_from_end: i,
                    left: p.to_string(),
                    right: q.to_string(),
                });
            }
            (Dim::Value(_), _) => x,
            (_, Dim::Value(_)) => y,
            _ => Dim::Unknown,
        };
    }
    Ok(SymbolicShape::new(out)?)
}
