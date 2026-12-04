//! From the floating-point table of a published static model to the int8 table of the model file (026 FR-005,
//! FR-025, `contracts/static-model.md`).
//!
//! The conversion keeps the first `dimensions` columns, multiplies each value by the scale, rounds half to even and
//! saturates to [-127, 127]. The product of a float32 value and the float32 scale is computed in f64, where it is
//! exact (24 + 24 significant bits fit in 53), so the rounding sees the true product: rounding it to float32 first
//! would turn float32(1/6) × 3 into 0.5 and then 0. Without a given scale the scale is 127 over the largest magnitude
//! of the cut table, so nothing saturates. Every step is a scalar operation in a fixed order (rows, then columns), and
//! each one (the f64 product, the conversion to f32, `round_ties_even`) has its result fixed by IEEE 754, so the
//! table is the same on every machine and equal byte for byte to the one of the reference tool of 026 T036.
//!
//! The token weights become whole bytes (1 for each token of a model that does not weigh them) and the vocabulary keeps
//! the order of the original, the row of each token.

use std::fmt;

use crate::weights::safetensors::{SafeDType, SafeTensor, SafeTensors};

/// Largest magnitude of an int8 value of the table; -128 is never written, so the range is symmetric.
pub const INT8_LIMIT: i8 = 127;
/// The names under which the authors of static models keep the table, in the order they are looked for.
pub const TABLE_NAMES: [&str; 2] = ["embeddings", "embedding.weight"];
/// Weight of each token of a model that does not weigh them.
pub const UNWEIGHTED: u8 = 1;
/// Bits of 2^-24, the value of the smallest float16 subnormal.
const F16_SUBNORMAL_UNIT_BITS: u32 = 0x3380_0000;
/// Difference between the float32 and float16 exponent biases (127 - 15).
const F16_TO_F32_BIAS: u32 = 112;

/// Why a table, its weights or its vocabulary cannot be converted.
#[derive(Clone, Debug, PartialEq)]
pub enum ConvertError {
    /// The values are not rows × columns.
    TableShape {
        /// Values given.
        values: usize,
        /// Rows declared.
        rows: usize,
        /// Columns declared.
        columns: usize,
    },
    /// None of [`TABLE_NAMES`] is in the file, nor the name asked.
    TableNotFound,
    /// The table is not float16, float32 or float64.
    TableType(SafeDType),
    /// The table is not a matrix.
    TableRank(usize),
    /// The dimensions asked are not between 1 and the columns of the table.
    DimensionsOutOfRange {
        /// Dimensions asked.
        dimensions: usize,
        /// Columns of the table.
        columns: usize,
    },
    /// A kept value is a NaN or an infinity.
    NotFinite {
        /// Its row.
        row: usize,
        /// Its column.
        column: usize,
    },
    /// Every kept value is zero and no scale was given.
    ZeroTable,
    /// The scale, as float32, is not finite and positive.
    BadScale(f32),
    /// The weights are not one per row.
    WeightCount {
        /// Weights given.
        weights: usize,
        /// Rows of the table.
        rows: usize,
    },
    /// A weight is not a whole number from 0 to 255.
    WeightNotByte {
        /// Its row.
        row: usize,
    },
    /// The vocabulary is not one token per row.
    VocabularyCount {
        /// Tokens given.
        tokens: usize,
        /// Rows of the table.
        rows: usize,
    },
    /// A token appears twice.
    RepeatedToken {
        /// The row of its second appearance.
        row: usize,
    },
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConvertError::TableShape { values, rows, columns } => {
                write!(f, "{values} values for a table of {rows} x {columns}")
            }
            ConvertError::TableNotFound => {
                write!(f, "no table under {TABLE_NAMES:?} or the name asked")
            }
            ConvertError::TableType(t) => {
                write!(f, "a table of {}, not of floating point", t.name())
            }
            ConvertError::TableRank(rank) => write!(f, "a table of rank {rank}, not a matrix"),
            ConvertError::DimensionsOutOfRange { dimensions, columns } => {
                write!(f, "dimensions {dimensions} outside the table's 1..{columns}")
            }
            ConvertError::NotFinite { row, column } => {
                write!(f, "the value of row {row}, column {column} is not finite")
            }
            ConvertError::ZeroTable => write!(f, "a table of zeros has no scale; give one"),
            ConvertError::BadScale(s) => {
                write!(f, "the scale must be a positive finite float32, not {s}")
            }
            ConvertError::WeightCount { weights, rows } => {
                write!(f, "{weights} token weights for {rows} rows")
            }
            ConvertError::WeightNotByte { row } => {
                write!(f, "the weight of row {row} is not a whole number from 0 to 255")
            }
            ConvertError::VocabularyCount { tokens, rows } => {
                write!(f, "{tokens} tokens for {rows} rows")
            }
            ConvertError::RepeatedToken { row } => {
                write!(f, "the token of row {row} appears before")
            }
        }
    }
}

impl std::error::Error for ConvertError {}

/// The floating-point table of the original, row by row, as float32.
#[derive(Clone, Debug, PartialEq)]
pub struct FloatTable {
    values: Vec<f32>,
    rows: usize,
    columns: usize,
}

impl FloatTable {
    /// A table of `rows` × `columns` values, row by row.
    ///
    /// # Errors
    ///
    /// [`ConvertError::TableShape`] if there are not rows × columns values.
    pub fn new(values: Vec<f32>, rows: usize, columns: usize) -> Result<FloatTable, ConvertError> {
        if rows.checked_mul(columns) != Some(values.len()) {
            return Err(ConvertError::TableShape { values: values.len(), rows, columns });
        }
        Ok(FloatTable { values, rows, columns })
    }

    /// The table of a safetensors tensor. Float16 widens exactly and float64 rounds to the nearest float32, ties to
    /// even, as the reference tool's array cast does.
    ///
    /// # Errors
    ///
    /// [`ConvertError::TableRank`] if it is not a matrix and [`ConvertError::TableType`] if it is not float16, float32
    /// or float64.
    pub fn from_safetensor(tensor: &SafeTensor<'_>) -> Result<FloatTable, ConvertError> {
        let dims = tensor.shape().dims();
        let &[rows, columns] = dims else {
            return Err(ConvertError::TableRank(dims.len()));
        };
        let bytes = tensor.bytes();
        let values: Vec<f32> = match tensor.dtype() {
            SafeDType::F16 => bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| f16_to_f32(u16::from_le_bytes(*b)))
                .collect(),
            SafeDType::F32 => {
                bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
            }
            // The conversion of f64 to f32 rounds to the nearest, ties to even (IEEE 754).
            SafeDType::F64 => {
                bytes.as_chunks::<8>().0.iter().map(|b| f64::from_le_bytes(*b) as f32).collect()
            }
            other => return Err(ConvertError::TableType(other)),
        };
        let rows = usize::try_from(rows).map_err(|_| ConvertError::TableRank(2))?;
        let columns = usize::try_from(columns).map_err(|_| ConvertError::TableRank(2))?;
        FloatTable::new(values, rows, columns)
    }

    /// The values, row by row.
    #[must_use]
    pub fn values(&self) -> &[f32] {
        &self.values
    }

    /// Rows: one per token of the vocabulary.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Columns: the dimensions of the original.
    #[must_use]
    pub fn columns(&self) -> usize {
        self.columns
    }

    /// The first `dimensions` values of row `row`.
    fn kept(&self, row: usize, dimensions: usize) -> &[f32] {
        let start = row * self.columns;
        &self.values[start..start + dimensions]
    }
}

/// The int8 table of the model file: one row of `dimensions` values per token and the float32 scale.
#[derive(Clone, Debug, PartialEq)]
pub struct StaticTable {
    rows: Vec<i8>,
    vocabulary_rows: usize,
    dimensions: usize,
    scale: f32,
    saturated: u64,
}

impl StaticTable {
    /// The int8 values, row by row: the `embeddings` tensor, `[vocabulary, dimensions]`.
    #[must_use]
    pub fn rows(&self) -> &[i8] {
        &self.rows
    }

    /// Rows: one per token.
    #[must_use]
    pub fn vocabulary_rows(&self) -> usize {
        self.vocabulary_rows
    }

    /// Dimensions of each row.
    #[must_use]
    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    /// The scale the values were multiplied by, which the descriptor of the model keeps.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Values whose rounded product passed ±127 and were saturated.
    #[must_use]
    pub fn saturated(&self) -> u64 {
        self.saturated
    }
}

/// The table under the name asked, or under the first of [`TABLE_NAMES`] the file has.
///
/// # Errors
///
/// [`ConvertError::TableNotFound`] if there is none.
pub fn find_table<'f, 'a>(
    file: &'f SafeTensors<'a>,
    name: Option<&str>,
) -> Result<&'f SafeTensor<'a>, ConvertError> {
    match name {
        Some(name) => file.tensor(name),
        None => TABLE_NAMES.iter().find_map(|n| file.tensor(n)),
    }
    .ok_or(ConvertError::TableNotFound)
}

/// The default scale: 127 over the largest magnitude of the first `dimensions` columns, divided in f64 and rounded to
/// float32.
fn default_scale(table: &FloatTable, dimensions: usize) -> Result<f32, ConvertError> {
    let mut largest = 0.0f32;
    for row in 0..table.rows {
        for &v in table.kept(row, dimensions) {
            largest = largest.max(v.abs());
        }
    }
    if largest == 0.0 {
        return Err(ConvertError::ZeroTable);
    }
    Ok((f64::from(INT8_LIMIT) / f64::from(largest)) as f32)
}

/// Converts the first `dimensions` columns of the table to int8 with the given scale, or with the default one.
///
/// The given scale is rounded to float32 first, as the descriptor keeps it.
///
/// # Errors
///
/// [`ConvertError::DimensionsOutOfRange`], [`ConvertError::NotFinite`], [`ConvertError::ZeroTable`] and
/// [`ConvertError::BadScale`].
pub fn quantize(
    table: &FloatTable,
    dimensions: usize,
    scale: Option<f64>,
) -> Result<StaticTable, ConvertError> {
    if dimensions == 0 || dimensions > table.columns {
        return Err(ConvertError::DimensionsOutOfRange { dimensions, columns: table.columns });
    }
    for row in 0..table.rows {
        if let Some(column) = table.kept(row, dimensions).iter().position(|v| !v.is_finite()) {
            return Err(ConvertError::NotFinite { row, column });
        }
    }
    let scale = match scale {
        Some(s) => s as f32,
        None => default_scale(table, dimensions)?,
    };
    if !(scale.is_finite() && scale > 0.0) {
        return Err(ConvertError::BadScale(scale));
    }
    let wide_scale = f64::from(scale);
    let limit = f64::from(INT8_LIMIT);
    let mut rows = Vec::with_capacity(table.rows * dimensions);
    let mut saturated = 0u64;
    for row in 0..table.rows {
        for &v in table.kept(row, dimensions) {
            // Exact in f64: two 24-bit significands make at most 48 bits.
            let rounded = (f64::from(v) * wide_scale).round_ties_even();
            if rounded.abs() > limit {
                saturated += 1;
            }
            // In range after the clamp and whole, so the conversion is exact.
            rows.push(rounded.clamp(-limit, limit) as i8);
        }
    }
    Ok(StaticTable { rows, vocabulary_rows: table.rows, dimensions, scale, saturated })
}

/// The weight of each row as a whole byte: [`UNWEIGHTED`] for every row without a source, and each source value, which
/// has to be a whole number from 0 to 255, with one.
///
/// # Errors
///
/// [`ConvertError::WeightCount`] and [`ConvertError::WeightNotByte`].
pub fn token_weights(source: Option<&[f32]>, rows: usize) -> Result<Vec<u8>, ConvertError> {
    let Some(source) = source else {
        return Ok(vec![UNWEIGHTED; rows]);
    };
    if source.len() != rows {
        return Err(ConvertError::WeightCount { weights: source.len(), rows });
    }
    source
        .iter()
        .enumerate()
        .map(|(row, &w)| {
            let whole =
                w.is_finite() && w.fract() == 0.0 && (0.0..=f32::from(u8::MAX)).contains(&w);
            // Whole and in 0..=255, so the conversion is exact.
            if whole { Ok(w as u8) } else { Err(ConvertError::WeightNotByte { row }) }
        })
        .collect()
}

/// The tokens of the vocabulary in the order of the original, one per row of the table: the token of row `i` has id
/// `i`. A token that appears twice could not be told apart and is rejected.
///
/// # Errors
///
/// [`ConvertError::VocabularyCount`] and [`ConvertError::RepeatedToken`].
pub fn vocabulary_in_order(tokens: &[String], rows: usize) -> Result<Vec<String>, ConvertError> {
    if tokens.len() != rows {
        return Err(ConvertError::VocabularyCount { tokens: tokens.len(), rows });
    }
    let mut seen = std::collections::BTreeSet::new();
    for (row, token) in tokens.iter().enumerate() {
        if !seen.insert(token.as_str()) {
            return Err(ConvertError::RepeatedToken { row });
        }
    }
    Ok(tokens.to_vec())
}

/// A float16 value widened to float32, which is exact.
fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exponent = u32::from((h >> 10) & 0x1f);
    let mantissa = u32::from(h & 0x03ff);
    match exponent {
        0 if mantissa == 0 => f32::from_bits(sign),
        0 => {
            // Subnormal: mantissa × 2^-24, exact in float32.
            let magnitude = mantissa as f32 * f32::from_bits(F16_SUBNORMAL_UNIT_BITS);
            if sign == 0 { magnitude } else { -magnitude }
        }
        0x1f => f32::from_bits(sign | 0x7f80_0000 | (mantissa << 13)),
        _ => f32::from_bits(sign | ((exponent + F16_TO_F32_BIAS) << 23) | (mantissa << 13)),
    }
}
