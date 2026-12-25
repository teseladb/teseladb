//! The bytes that a value takes in the reference, whose layouts are not the ones of here: the values inside a row, a range or
//! an array have their own headers. Translated from `pg_column_size` of utils/adt/varlena.c and from what measures each
//! layout: access/common/heaptuple.c, utils/adt/arrayfuncs.c, utils/adt/rangetypes.c and utils/adt/multirangetypes.c (see
//! NOTICE).

use teseladb_rel_core::array::Array;
use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::ids::{pg_range, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{CacheId, Datum, FnTable, Oid, Session, SqlError, SqlResult, record};

use crate::support::{get, ok};

/// The bytes of the length of a value.
const LENGTH: usize = 4;
/// The bytes of the length of a short one.
const SHORT_LENGTH: usize = 1;
/// The most bytes of a short one, with its length.
const SHORT: usize = 127;
/// The bytes of the header of an array, with its length.
const ARRAY: usize = 16;
/// The bytes of the header of a range or a multirange, with its length.
const RANGE: usize = 8;
/// The bytes of the header of a row, with its length.
const ROW: usize = 23;
/// What the values of a row and of an array with nulls are aligned to.
const MAX_ALIGN: usize = 8;

/// The flags of a range that has no values, and of one without its lower or its upper bound.
const EMPTY: u8 = 0x01;
const NO_LOWER: u8 = 0x08;
const NO_UPPER: u8 = 0x10;

/// The bytes of a value of variable length that is stored in a column.
fn stored(size: usize) -> usize {
    let short = size - LENGTH + SHORT_LENGTH;
    if short <= SHORT { short } else { size }
}

/// Where a value that starts at `at`, or after what it is aligned to, ends.
fn after(
    s: &mut Session,
    at: usize,
    of: Oid,
    layout: ElementLayout,
    value: &Datum,
) -> SqlResult<usize> {
    let size = size_of(s, of, value)?;
    if layout.length == -1
        && stored(size) < size
        && s.type_info(of)?.row.char(pg_type::TYPSTORAGE)? != pg_type::TYPSTORAGE_PLAIN
    {
        return Ok(at + stored(size));
    }
    Ok(at.next_multiple_of(usize::from(layout.align)) + size)
}

fn size_of_array(s: &mut Session, element: Oid, value: &Datum) -> SqlResult<usize> {
    let layout = s.type_info(element)?.layout;
    let array = Array::from_datum(value, layout)?;
    let mut size = ARRAY + LENGTH * 2 * array.lengths.len();
    if array.values.iter().any(Option::is_none) {
        size = (size + array.values.len().div_ceil(8)).next_multiple_of(MAX_ALIGN);
    }
    for value in array.values.iter().flatten() {
        size = (size + size_of(s, element, value)?).next_multiple_of(usize::from(layout.align));
    }
    Ok(size)
}

fn size_of_row(s: &mut Session, value: &Datum) -> SqlResult<usize> {
    let (desc, row) = record::deform(s, value)?;
    let nulls = if row.0.iter().any(Option::is_none) { row.0.len().div_ceil(8) } else { 0 };
    let mut at = 0;
    for (value, column) in row.0.iter().zip(&desc.attributes) {
        if let Some(value) = value {
            let layout = s.type_info(column.type_oid)?.layout;
            at = after(s, at, column.type_oid, layout, value)?;
        }
    }
    Ok((ROW + nulls).next_multiple_of(MAX_ALIGN) + at)
}

/// The type of the bounds of a range or a multirange type.
fn bounds_of(s: &mut Session, cache: CacheId, of: Oid) -> SqlResult<(Oid, ElementLayout)> {
    let subtype = s.need(cache, &[of.into()])?.oid(pg_range::RNGSUBTYPE)?;
    Ok((subtype, s.type_info(subtype)?.layout))
}

/// The bytes of the bounds that a range has by its flags, which start at a multiple of 8.
fn size_of_bounds(
    s: &mut Session,
    (subtype, layout): (Oid, ElementLayout),
    flags: u8,
    r: &mut ByteReader<'_>,
) -> SqlResult<usize> {
    let mut at = 0;
    for missing in [EMPTY | NO_LOWER, EMPTY | NO_UPPER] {
        if flags & missing == 0 {
            let value = layout.read(r)?;
            at = after(s, at, subtype, layout, &value)?;
        }
    }
    Ok(at)
}

fn size_of_range(s: &mut Session, of: Oid, value: &Datum) -> SqlResult<usize> {
    let bounds = bounds_of(s, CacheId::Rangetype, of)?;
    let bytes = value.as_bytes()?;
    let (flags, _) = bytes.split_last().ok_or_else(|| SqlError::internal("a range is empty"))?;
    let mut r = ByteReader::new(bytes);
    r.take(LENGTH)?;
    Ok(RANGE + size_of_bounds(s, bounds, *flags, &mut r)? + 1)
}

fn size_of_multirange(s: &mut Session, of: Oid, value: &Datum) -> SqlResult<usize> {
    let bounds = bounds_of(s, CacheId::Rangemultirange, of)?;
    let align = usize::from(bounds.1.align);
    let mut r = ByteReader::new(value.as_bytes()?);
    r.take(LENGTH)?;
    let count = r.u32()? as usize;
    let flags = r.take(count)?;
    // How many there are, the place of each one but the first and the flags of each one.
    let places = LENGTH * count.saturating_sub(1);
    let mut size = (RANGE + LENGTH + places + count).next_multiple_of(align);
    for flags in flags {
        size = (size + size_of_bounds(s, bounds, *flags, &mut r)?).next_multiple_of(align);
    }
    Ok(size)
}

/// The bytes of a value that is not stored in a column, with the ones of its length.
fn size_of(s: &mut Session, of: Oid, value: &Datum) -> SqlResult<usize> {
    let info = s.type_info(of)?;
    match (info.layout.length, info.kind) {
        (-1, pg_type::TYPTYPE_DOMAIN) => size_of(s, info.base, value),
        (-1, pg_type::TYPTYPE_COMPOSITE) => size_of_row(s, value),
        (-1, _) if of == pg_type::RECORDOID => size_of_row(s, value),
        (-1, pg_type::TYPTYPE_RANGE) => size_of_range(s, of, value),
        (-1, pg_type::TYPTYPE_MULTIRANGE) => size_of_multirange(s, of, value),
        (-1, _) if info.element.is_valid() => size_of_array(s, info.element, value),
        (-1, _) => Ok(LENGTH + value.as_bytes()?.len()),
        (-2, _) => Ok(value.as_bytes()?.len() + 1),
        (length, _) => Ok(usize::from(length.unsigned_abs())),
    }
}

/// Adds the function.
pub fn register(table: &mut FnTable) {
    table.add(&[("pg_column_size", |s, c| {
        let of = c.info.arg_types.first().copied().unwrap_or_default();
        let size = size_of(s, of, get(c.args, 0)?)?;
        let in_column = s.type_info(of)?.layout.length == -1 && !c.state.computed;
        ok(if in_column { stored(size) } else { size } as i32)
    })]);
}
