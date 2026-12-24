//! Translated from statistics/mcv.c of the reference (see NOTICE): the values that come most in some columns together.

use crate::bytes::ByteReader;
use crate::relation::ElementLayout;
use crate::{Datum, Oid, Session, SqlError, SqlResult};

use super::MOST_COLUMNS;

/// What marks the bytes of these statistics.
pub const MAGIC: u32 = 0xE1A6_51C2;
/// The only kind there is.
pub const BASIC: u32 = 1;
/// The most items: those of the largest target.
pub const MOST_ITEMS: usize = 10_000;
/// The bytes of the length of a value, which those of the reference count.
pub const LENGTH: usize = 4;
/// The bytes before the types: the length of the value itself is one more number.
const HEADER: usize = 14;
/// The bytes of what is known of a dimension.
const DIMENSION: usize = 20;

/// The values of some columns that come together.
#[derive(Clone, Debug, PartialEq)]
pub struct McvItem {
    /// The values.
    pub values: Vec<Option<Datum>>,
    /// The part of the rows they are in.
    pub frequency: f64,
    /// The part they would be in if a column had nothing to do with another.
    pub base_frequency: f64,
}

/// The value of `pg_mcv_list`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct McvList {
    /// The type of each dimension.
    pub types: Vec<Oid>,
    /// The items, those that come most first.
    pub items: Vec<McvItem>,
}

fn item_size(dimensions: usize) -> usize {
    dimensions * 3 + 16
}

impl McvList {
    /// `statext_mcv_deserialize`.
    pub fn from_datum(s: &mut Session, value: &Datum) -> SqlResult<McvList> {
        let bytes = value.as_bytes()?;
        let size = bytes.len() + LENGTH;
        let expected = |what: &str, expected: usize| {
            SqlError::internal(format!("invalid MCV size {size} (expected {what}{expected})"))
        };
        if bytes.len() < HEADER {
            return Err(expected("at least ", HEADER + LENGTH));
        }
        let mut r = ByteReader::new(bytes);
        let (magic, kind, count) = (r.u32()?, r.u32()?, r.u32()? as usize);
        let dimensions = r.i16()?;
        let wrong = if magic != MAGIC {
            format!("invalid MCV magic {magic} (expected {MAGIC})")
        } else if kind != BASIC {
            format!("invalid MCV type {kind} (expected {BASIC})")
        } else if dimensions == 0 {
            "invalid zero-length dimension array in MCVList".into()
        } else if !(0..=MOST_COLUMNS as i16).contains(&dimensions) {
            format!("invalid length ({dimensions}) dimension array in MCVList")
        } else if count == 0 {
            "invalid zero-length item array in MCVList".into()
        } else if count > MOST_ITEMS {
            format!("invalid length ({count}) item array in MCVList")
        } else {
            String::new()
        };
        if !wrong.is_empty() {
            return Err(SqlError::internal(wrong));
        }
        let dimensions = dimensions as usize;
        let mut whole = HEADER + dimensions * (LENGTH + DIMENSION) + count * item_size(dimensions);
        if bytes.len() < whole {
            return Err(expected("", whole + LENGTH));
        }
        let mut types = Vec::with_capacity(dimensions);
        for _ in 0..dimensions {
            types.push(Oid(r.u32()?));
        }
        let mut known = Vec::with_capacity(dimensions);
        for _ in 0..dimensions {
            let (values, length) = (r.u32()? as usize, r.u32()? as usize);
            r.take(DIMENSION - 8)?;
            whole = whole.saturating_add(length);
            known.push((values, length));
        }
        if bytes.len() != whole {
            return Err(expected("", whole + LENGTH));
        }
        let mut values = Vec::with_capacity(dimensions);
        for (type_oid, (count, length)) in types.iter().zip(known) {
            let layout = s.type_info(*type_oid)?.layout;
            values.push(values_of(layout, count, r.take(length)?)?);
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let nulls = r.take(dimensions)?;
            let (frequency, base_frequency) = (r.f64()?, r.f64()?);
            let mut of_item = Vec::with_capacity(dimensions);
            for (null, values) in nulls.iter().zip(&values) {
                let place = usize::from(r.u16()?);
                let value = values.get(place).cloned();
                if *null == 0 && value.is_none() {
                    return Err(SqlError::internal("an item of an MCV list has no value"));
                }
                of_item.push(value.filter(|_| *null == 0));
            }
            items.push(McvItem { values: of_item, frequency, base_frequency });
        }
        Ok(McvList { types, items })
    }
}

fn values_of(layout: ElementLayout, count: usize, bytes: &[u8]) -> SqlResult<Vec<Datum>> {
    let mut out = Vec::new();
    if layout.length > 0 {
        let mut r = ByteReader::new(bytes);
        let layout = ElementLayout { align: 1, ..layout };
        for _ in 0..count {
            out.push(layout.read(&mut r)?);
        }
        return Ok(out);
    }
    let mut r = ByteReader::new(bytes);
    for _ in 0..count {
        let length = r.u32()? as usize;
        let value = r.take(length)?;
        let tail = usize::from(layout.length == -2);
        out.push(Datum::bytes(&value[..length.saturating_sub(tail)]));
    }
    Ok(out)
}
