//! Translated from the part of `ATExecAddColumn` of commands/tablecmds.c of the reference that writes the column (see
//! NOTICE): a column that comes after its relation.

use teseladb_rel_catalog::forms::PgAttribute;
use teseladb_rel_catalog::increment;
use teseladb_rel_core::ids::pg_attribute;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::create::{COLUMN_VERSION, column_needs};
use super::{ColumnUse, check_column_type, has_row_type};
use crate::rows::{add, class, save};

/// The most columns a table can have: `MaxHeapAttributeNumber`.
const MAX_COLUMNS: i16 = 1600;

/// Writes one more column of a relation and gives its number. Its default is not looked at.
pub(crate) fn append_column(s: &mut Session, relation: Oid, new: PgAttribute) -> SqlResult<i16> {
    let mut of = class(s, relation)?;
    let number = of.relnatts + 1;
    if number > MAX_COLUMNS {
        let text = format!("tables can have at most {MAX_COLUMNS} columns");
        return Err(SqlError::new(states::TOO_MANY_COLUMNS, text));
    }
    let virtual_column = new.attgenerated == pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
    let how = ColumnUse { row: of.reltype, virtual_column, ..ColumnUse::default() };
    check_column_type(s, Some(&new.attname), new.atttypid, new.attcollation, how)?;
    let version = s.catalog().version(s);
    let options = has_row_type(of.relkind).then(|| vec![format!("{COLUMN_VERSION}={version}")]);
    let form = PgAttribute { attrelid: relation, attnum: number, attoptions: options, ..new };
    add(s, &form)?;
    column_needs(s, &form)?;
    of.relnatts = number;
    save(s, &of)?;
    increment(s)?;
    Ok(number)
}
