//! What a key `WITHOUT OVERLAPS` asks of its last column. Translated from `ExecWithoutOverlapsNotEmpty` of
//! executor/execIndexing.c of the reference (see NOTICE).

use crate::ids::{pg_index, pg_type};
use crate::relation::IndexInfo;
use crate::{Datum, Relation, Session, SqlError, SqlResult, states};

/// The flag of a range without values, in its last byte.
const RANGE_EMPTY: u8 = 0x01;
/// Where a multirange has how many ranges it has.
const MULTIRANGE_COUNT: std::ops::Range<usize> = 4..8;

/// Whether an index is that of a key `WITHOUT OVERLAPS`.
///
/// # Errors
///
/// The row of the index is not whole.
pub fn is_without_overlaps(index: &IndexInfo) -> SqlResult<bool> {
    Ok(index.unique && index.row.bool(pg_index::INDISEXCLUSION)?)
}

/// Fails if the last column of a key `WITHOUT OVERLAPS` of a table has an empty range or multirange. `value` is what the
/// index has of it; a null is not empty.
///
/// # Errors
///
/// The value is empty, or the column is of another type.
pub fn check_not_empty(
    s: &mut Session,
    table: &Relation,
    index: &IndexInfo,
    value: Option<&Datum>,
) -> SqlResult<()> {
    let Some(value) = value else { return Ok(()) };
    let last = index.key_columns.checked_sub(1).and_then(|at| index.columns.get(at));
    let column = last
        .and_then(|number| table.desc.attribute(*number))
        .ok_or_else(|| SqlError::internal("a key without overlaps has no column"))?;
    let mut info = s.type_info(column.type_oid)?;
    while info.kind == pg_type::TYPTYPE_DOMAIN {
        info = s.type_info(info.base)?;
    }
    let bytes = value.as_bytes()?;
    let empty = match info.kind {
        pg_type::TYPTYPE_RANGE => bytes.last().is_some_and(|flags| flags & RANGE_EMPTY != 0),
        pg_type::TYPTYPE_MULTIRANGE => {
            bytes.get(MULTIRANGE_COUNT).is_some_and(|count| count.iter().all(|b| *b == 0))
        }
        _ => {
            return Err(SqlError::internal(format!(
                "WITHOUT OVERLAPS column \"{}\" is not a range or multirange",
                column.name
            )));
        }
    };
    if !empty {
        return Ok(());
    }
    let message = format!(
        "empty WITHOUT OVERLAPS value found in column \"{}\" in relation \"{}\"",
        column.name, table.name
    );
    Err(SqlError::new(states::CHECK_VIOLATION, message))
}
