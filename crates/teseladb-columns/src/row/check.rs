//! The check of rows that come from outside this process (another node's exchange frames, a literal of a fragment's
//! specification) before [`RowConverter::convert_rows`] reads them. The decoders of the row format take their rows
//! as well formed and index them without a bound check of their own: a row too short or with a block length past its
//! bytes would stop the process. [`RowConverter::check_row`] walks the bytes each field takes, with every index
//! checked, and says whether the row is exactly the fields of the converter.
//!
//! Lists, maps, run-end encoded arrays and unions are not walked: their bytes and those after them in the row are
//! taken as they are (`Walk::Unchecked`); the fields before them are checked.

use super::variable::{BLOCK_CONTINUATION, BLOCK_SIZE, MINI_BLOCK_COUNT, MINI_BLOCK_SIZE};
use super::{Codec, RowConverter, SortField};
use crate::schema::{ArrowError, DataType, SortOptions};

/// What the walk of a row's bytes found.
enum Walk {
    /// The fields take exactly these bytes.
    Took(usize),
    /// A field the walk does not know took the rest.
    Unchecked,
}

impl RowConverter {
    /// Checks that `row` holds exactly one row of this converter's fields, every one of them well formed, before
    /// [`RowConverter::convert_rows`] reads it through a [`super::RowParser`].
    ///
    /// # Errors
    ///
    /// A row shorter or longer than its fields, or a field whose bytes are not one of its values.
    pub fn check_row(&self, row: &[u8]) -> Result<(), ArrowError> {
        match self.walk(row) {
            Some(Walk::Took(len)) if len == row.len() => Ok(()),
            Some(Walk::Unchecked) => Ok(()),
            _ => Err(ArrowError::InvalidArgumentError(format!(
                "a row of {} bytes is not one of the row format's rows for its fields",
                row.len()
            ))),
        }
    }

    /// The bytes the fields take from the start of `row`; `None` when they are not well formed.
    fn walk(&self, row: &[u8]) -> Option<Walk> {
        let mut at = 0;
        for (field, codec) in self.fields.iter().zip(&self.codecs) {
            match field_len(field, codec, row.get(at..)?)? {
                Walk::Took(len) => at = at.checked_add(len)?,
                Walk::Unchecked => return Some(Walk::Unchecked),
            }
        }
        Some(Walk::Took(at))
    }
}

/// The bytes one field takes from the start of `row`.
fn field_len(field: &SortField, codec: &Codec, row: &[u8]) -> Option<Walk> {
    match codec {
        Codec::Stateless => stateless_len(&field.data_type, field.options, row).map(Walk::Took),
        // The values' converter, one field.
        Codec::Dictionary(values, _) => values.walk(row),
        // A byte of validity, then the children's rows (also for a null struct: the null row of its children).
        Codec::Struct(children, _) => {
            row.first()?;
            match children.walk(&row[1..])? {
                Walk::Took(len) => Some(Walk::Took(len.checked_add(1)?)),
                Walk::Unchecked => Some(Walk::Unchecked),
            }
        }
        Codec::List(_) | Codec::Map(_) | Codec::RunEndEncoded(_) | Codec::Union(..) => {
            Some(Walk::Unchecked)
        }
    }
}

/// The bytes a field of a type without codec state takes, as its decoder reads them.
fn stateless_len(data_type: &DataType, options: SortOptions, row: &[u8]) -> Option<usize> {
    let len = match data_type {
        // Two sentinels.
        DataType::Null => 2,
        // Validity and the value.
        DataType::Boolean => 2,
        DataType::FixedSizeBinary(size) => 1 + usize::try_from(*size).ok()?,
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::Utf8
        | DataType::LargeUtf8
        | DataType::Utf8View => variable_len(row, options)?,
        other => 1 + other.primitive_width()?,
    };
    (row.len() >= len).then_some(len)
}

/// The bytes a value of the variable encoding takes: a sentinel, then mini blocks and blocks, each followed by the
/// continuation token or the length it holds, which is never past its block.
fn variable_len(row: &[u8], options: SortOptions) -> Option<usize> {
    let (non_empty, continuation) = if options.descending {
        (!super::variable::NON_EMPTY_SENTINEL, !BLOCK_CONTINUATION)
    } else {
        (super::variable::NON_EMPTY_SENTINEL, BLOCK_CONTINUATION)
    };
    if *row.first()? != non_empty {
        // Empty or null.
        return Some(1);
    }
    let block_len =
        |sentinel: u8| usize::from(if options.descending { !sentinel } else { sentinel });
    let mut at = 1;
    for _ in 0..MINI_BLOCK_COUNT {
        let sentinel = *row.get(at + MINI_BLOCK_SIZE)?;
        if sentinel != continuation {
            return (block_len(sentinel) <= MINI_BLOCK_SIZE).then_some(at + MINI_BLOCK_SIZE + 1);
        }
        at += MINI_BLOCK_SIZE + 1;
    }
    loop {
        let sentinel = *row.get(at + BLOCK_SIZE)?;
        if sentinel != continuation {
            return (block_len(sentinel) <= BLOCK_SIZE).then_some(at + BLOCK_SIZE + 1);
        }
        at += BLOCK_SIZE + 1;
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::array::{ArrayRef, BooleanArray, Int64Array, StringArray};
    use crate::row::{RowConverter, SortField};

    fn converter() -> RowConverter {
        RowConverter::new(vec![
            SortField::new(DataType::Int64),
            SortField::new(DataType::Utf8),
            SortField::new_with_options(
                DataType::Boolean,
                SortOptions { descending: true, nulls_first: false },
            ),
        ])
        .expect("a converter")
    }

    fn rows(converter: &RowConverter) -> Vec<Vec<u8>> {
        let long = "x".repeat(200);
        let columns: Vec<ArrayRef> = vec![
            Rc::new(Int64Array::from(vec![Some(1), None, Some(-7)])),
            Rc::new(StringArray::from(vec![Some(""), Some(long.as_str()), None])),
            Rc::new(BooleanArray::from(vec![Some(true), None, Some(false)])),
        ];
        let rows = converter.convert_columns(&columns).expect("rows");
        rows.iter().map(|row| row.data().to_vec()).collect()
    }

    #[test]
    fn every_row_the_converter_writes_passes_its_check() {
        let converter = converter();
        for row in rows(&converter) {
            converter.check_row(&row).expect("a row it wrote");
        }
    }

    #[test]
    fn a_row_cut_short_lengthened_or_with_a_block_past_its_bytes_is_refused() {
        let converter = converter();
        for row in rows(&converter) {
            for cut in 0..row.len() {
                assert!(converter.check_row(&row[..cut]).is_err(), "cut at {cut} of {}", row.len());
            }
            let mut longer = row.clone();
            longer.push(0);
            assert!(converter.check_row(&longer).is_err());
        }
        // A text whose last mini block says it holds more than a mini block.
        let mut row = rows(&converter)[0].clone();
        row[9] = 2;
        row.truncate(10);
        row.extend_from_slice(&[0; MINI_BLOCK_SIZE]);
        row.push(u8::try_from(MINI_BLOCK_SIZE + 1).expect("small"));
        row.extend_from_slice(&[1, 1]);
        assert!(converter.check_row(&row).is_err());
        assert!(converter.check_row(&[]).is_err());
    }
}
