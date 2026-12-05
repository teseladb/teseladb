// Origin: c27a1dbdd99a28b6a84cb0deb8232a5d4dd39c64868fef79701fe8dea680d0cf
// Origin: 00ff06504ac1b2bd22979d222c5072d02dc7fed31cbb58101d8433cfb313f988
// Origin: a6c8a0cb71b794ef08cfcf3463b204f87e46879fad802b5acac6552ca3e94e72
//! Shapes (026 FR-117), from the original's tensor shape.
//!
//! [`TensorShape`] is the shape of a tensor that exists: up to [`MAX_RANK`] dimensions kept inline, so a shape is a
//! plain value that is copied without reserving memory, where the original keeps a small inline block and moves to the
//! heap past five dimensions. [`SymbolicShape`] is the shape of a value of a graph before its data: each dimension is
//! fixed, named (the same name is the same size in the whole graph) or unknown. The size of a shape is computed with
//! checked arithmetic, and a size that does not fit is an error, as in the original.

use std::fmt;

/// Most dimensions of a tensor (`contracts/graph-runtime.md`, «Límites»).
pub const MAX_RANK: usize = 8;

/// A shape the executor refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeError {
    /// More dimensions than [`MAX_RANK`].
    RankTooLarge {
        /// Number of dimensions asked for.
        rank: usize,
    },
    /// A negative dimension.
    NegativeDim {
        /// The dimension.
        dim: i64,
    },
    /// The number of elements does not fit in a `usize`.
    Overflow,
}

impl fmt::Display for ShapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShapeError::RankTooLarge { rank } => {
                write!(f, "{rank} dimensions, over the limit of {MAX_RANK}")
            }
            ShapeError::NegativeDim { dim } => write!(f, "negative dimension {dim}"),
            ShapeError::Overflow => f.write_str("the number of elements of the shape overflows"),
        }
    }
}

impl std::error::Error for ShapeError {}

/// Shape of a tensor: up to [`MAX_RANK`] dimensions, kept inline.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TensorShape {
    dims: [usize; MAX_RANK],
    rank: u8,
}

impl TensorShape {
    /// The shape of a scalar: no dimensions and one element.
    #[must_use]
    pub const fn scalar() -> TensorShape {
        TensorShape { dims: [0; MAX_RANK], rank: 0 }
    }

    /// A shape from its dimensions.
    ///
    /// # Errors
    ///
    /// [`ShapeError::RankTooLarge`] with more than [`MAX_RANK`] dimensions.
    pub fn new(dims: &[usize]) -> Result<TensorShape, ShapeError> {
        if dims.len() > MAX_RANK {
            return Err(ShapeError::RankTooLarge { rank: dims.len() });
        }
        let mut all = [0usize; MAX_RANK];
        all[..dims.len()].copy_from_slice(dims);
        // MAX_RANK fits in a u8.
        Ok(TensorShape { dims: all, rank: dims.len() as u8 })
    }

    /// A shape from dimensions as the format writes them (`int64`).
    ///
    /// # Errors
    ///
    /// [`ShapeError::NegativeDim`] for a negative dimension, [`ShapeError::Overflow`] for one that does not fit in a
    /// `usize`, and [`ShapeError::RankTooLarge`].
    pub fn from_i64(dims: &[i64]) -> Result<TensorShape, ShapeError> {
        if dims.len() > MAX_RANK {
            return Err(ShapeError::RankTooLarge { rank: dims.len() });
        }
        let mut all = [0usize; MAX_RANK];
        for (slot, &d) in all.iter_mut().zip(dims) {
            if d < 0 {
                return Err(ShapeError::NegativeDim { dim: d });
            }
            *slot = usize::try_from(d).map_err(|_| ShapeError::Overflow)?;
        }
        TensorShape::new(&all[..dims.len()])
    }

    /// The dimensions.
    #[must_use]
    pub fn dims(&self) -> &[usize] {
        &self.dims[..usize::from(self.rank)]
    }

    /// Number of dimensions.
    #[must_use]
    pub fn rank(&self) -> usize {
        usize::from(self.rank)
    }

    /// Number of elements: the product of the dimensions, 1 for a scalar.
    ///
    /// # Errors
    ///
    /// [`ShapeError::Overflow`] if it does not fit in a `usize`. A shape with a zero has no elements, and its other
    /// dimensions still have to fit, as in the original.
    pub fn size(&self) -> Result<usize, ShapeError> {
        product(self.dims())
    }

    /// Number of elements of the dimensions from `axis` on.
    ///
    /// # Errors
    ///
    /// [`ShapeError::Overflow`], as [`TensorShape::size`]. An axis past the rank counts no dimension.
    pub fn size_from_dimension(&self, axis: usize) -> Result<usize, ShapeError> {
        product(self.dims().get(axis..).unwrap_or(&[]))
    }

    /// Number of elements of the dimensions before `axis`.
    ///
    /// # Errors
    ///
    /// [`ShapeError::Overflow`], as [`TensorShape::size`].
    pub fn size_to_dimension(&self, axis: usize) -> Result<usize, ShapeError> {
        product(&self.dims()[..axis.min(self.rank())])
    }
}

/// The largest number of elements: the format counts them in an `int64`, as the original does.
const MAX_ELEMENTS: usize = i64::MAX as usize;

fn product(dims: &[usize]) -> Result<usize, ShapeError> {
    let nonzero = dims
        .iter()
        .filter(|&&d| d != 0)
        .try_fold(1usize, |acc, &d| acc.checked_mul(d).filter(|&p| p <= MAX_ELEMENTS));
    let product = nonzero.ok_or(ShapeError::Overflow)?;
    Ok(if dims.contains(&0) { 0 } else { product })
}

impl fmt::Display for TensorShape {
    /// The dimensions between braces and separated by commas, `{2,3,4}`, as the original writes them.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (i, d) in self.dims().iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            write!(f, "{d}")?;
        }
        f.write_str("}")
    }
}

impl fmt::Debug for TensorShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A dimension of a shape before the data.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Dim {
    /// A fixed size.
    Value(usize),
    /// A named size: the same name is the same size in the whole graph.
    Param(String),
    /// A size not known before the data.
    Unknown,
}

impl fmt::Display for Dim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Dim::Value(v) => write!(f, "{v}"),
            Dim::Param(p) => f.write_str(p),
            Dim::Unknown => f.write_str("?"),
        }
    }
}

/// Shape of a value of a graph: up to [`MAX_RANK`] dimensions, fixed, named or unknown.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct SymbolicShape {
    dims: Vec<Dim>,
}

impl SymbolicShape {
    /// A shape from its dimensions.
    ///
    /// # Errors
    ///
    /// [`ShapeError::RankTooLarge`] with more than [`MAX_RANK`] dimensions.
    pub fn new(dims: Vec<Dim>) -> Result<SymbolicShape, ShapeError> {
        if dims.len() > MAX_RANK {
            return Err(ShapeError::RankTooLarge { rank: dims.len() });
        }
        Ok(SymbolicShape { dims })
    }

    /// The shape of a tensor whose shape is known.
    #[must_use]
    pub fn from_fixed(shape: &TensorShape) -> SymbolicShape {
        SymbolicShape { dims: shape.dims().iter().map(|&d| Dim::Value(d)).collect() }
    }

    /// The dimensions.
    #[must_use]
    pub fn dims(&self) -> &[Dim] {
        &self.dims
    }

    /// Number of dimensions.
    #[must_use]
    pub fn rank(&self) -> usize {
        self.dims.len()
    }

    /// Whether every dimension is fixed.
    #[must_use]
    pub fn is_fixed(&self) -> bool {
        self.dims.iter().all(|d| matches!(d, Dim::Value(_)))
    }

    /// The tensor shape, when every dimension is fixed.
    #[must_use]
    pub fn fixed(&self) -> Option<TensorShape> {
        let mut dims = [0usize; MAX_RANK];
        for (slot, d) in dims.iter_mut().zip(&self.dims) {
            match d {
                Dim::Value(v) => *slot = *v,
                Dim::Param(_) | Dim::Unknown => return None,
            }
        }
        TensorShape::new(&dims[..self.dims.len()]).ok()
    }

    /// The shape with the named dimensions of `bindings` replaced by their sizes.
    #[must_use]
    pub fn bind(&self, bindings: &[(&str, usize)]) -> SymbolicShape {
        let dims = self
            .dims
            .iter()
            .map(|d| match d {
                Dim::Param(p) => bindings
                    .iter()
                    .find(|(name, _)| name == p)
                    .map_or_else(|| d.clone(), |&(_, v)| Dim::Value(v)),
                Dim::Value(_) | Dim::Unknown => d.clone(),
            })
            .collect();
        SymbolicShape { dims }
    }
}

impl fmt::Display for SymbolicShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (i, d) in self.dims.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            write!(f, "{d}")?;
        }
        f.write_str("}")
    }
}
