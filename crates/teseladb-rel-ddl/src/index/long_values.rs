//! Translated from `heapam_relation_needs_toast_table` of access/heap/heapam_handler.c of the reference (see NOTICE).
//!
//! The reference keeps the long values of a table in another one, which has an index. Here they are with their row, so there
//! is no such index, but a client is told what it would be if there were: a table with one always has an index to make again.

use teseladb_rel_catalog::forms::{PgAttribute, PgClass};
use teseladb_rel_catalog::is_system_class;
use teseladb_rel_catalog::lsyscache::type_maximum_size;
use teseladb_rel_core::ids::pg_attribute::{ATTRELID, ATTRIBUTE_GENERATED_VIRTUAL};
use teseladb_rel_core::ids::pg_type::{
    TYPALIGN_DOUBLE, TYPALIGN_INT, TYPALIGN_SHORT, TYPSTORAGE_PLAIN,
};
use teseladb_rel_core::{Session, SqlResult};

use crate::rows::forms;

const MAX_ALIGN: i32 = 8;
/// The bytes before the marks of the nulls of a row.
const ROW_HEADER: i32 = 23;
/// The longest row that keeps all its values: four of them fill a page.
const LONGEST_ROW: i32 = 2032;

fn align(at: i32, to: i32) -> i32 {
    at.saturating_add(to - 1) / to * to
}

/// Whether the reference keeps long values of a table apart. It looks at the columns there are now: a table that lost those
/// it was made with keeps its other table there.
pub(super) fn has_long_values(s: &mut Session, table: &PgClass) -> SqlResult<bool> {
    if is_system_class(table) {
        return Ok(table.reltoastrelid.is_valid());
    }
    let mut columns: Vec<PgAttribute> = forms(s, &[(ATTRELID, table.oid.into())])?;
    columns.retain(|c| c.attnum > 0);
    columns.sort_unstable_by_key(|c| c.attnum);
    let nulls = (columns.len() as i32 + 7) / 8;
    let (mut length, mut unknown, mut movable) = (0_i32, false, false);
    for column in &columns {
        if column.attisdropped || column.attgenerated == ATTRIBUTE_GENERATED_VIRTUAL {
            continue;
        }
        let to = match column.attalign {
            TYPALIGN_DOUBLE => MAX_ALIGN,
            TYPALIGN_INT => 4,
            TYPALIGN_SHORT => 2,
            _ => 1,
        };
        length = align(length, to);
        if column.attlen > 0 {
            length = length.saturating_add(column.attlen.into());
            continue;
        }
        match type_maximum_size(column.atttypid, column.atttypmod) {
            most if most < 0 => unknown = true,
            most => length = length.saturating_add(most),
        }
        movable |= column.attstorage != TYPSTORAGE_PLAIN;
    }
    let row = align(ROW_HEADER + nulls, MAX_ALIGN).saturating_add(align(length, MAX_ALIGN));
    Ok(movable && (unknown || row > LONGEST_ROW))
}
