//! A `hstore` from a row, and a row from a `hstore`.

use teseladb_rel_core::record::{deform, form, row_type};
use teseladb_rel_core::result_type::{ResultClass, type_class};
use teseladb_rel_core::{Datum, FnCall, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_data::composite::domain;
use teseladb_rel_data::support::Io;
use teseladb_rel_data::support::call::IoKind;

use super::value::{Pair, Pairs, make};

/// The type of an argument, which says the columns when it is null.
fn type_of(c: &FnCall<'_>, n: usize) -> Oid {
    c.info.arg_types.get(n).copied().unwrap_or_default()
}

/// The names of the columns with their values as texts.
pub(super) fn from_record(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (desc, row) = match c.arg_opt(0) {
        Some(record) => deform(s, record)?,
        None => (row_type(s, type_of(c, 0), -1)?, Row::default()),
    };
    let mut values = Vec::with_capacity(desc.len());
    for (i, column) in desc.attributes.iter().enumerate() {
        let value = match row.0.get(i).and_then(Option::as_ref) {
            Some(value) if !column.dropped => {
                Some(Io::new(s, column.type_oid, IoKind::Output)?.write(s, value)?)
            }
            _ => None,
        };
        values.push(value);
    }
    let columns = desc.attributes.iter().zip(&values).filter(|(column, _)| !column.dropped);
    let pairs: Vec<Pair<'_>> =
        columns.map(|(column, value)| (column.name.as_bytes(), value.as_deref())).collect();
    make(pairs).map(Some)
}

/// The row with the values that there are for its columns in the place of its own.
pub(super) fn populate_record(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let wanted = type_of(c, 0);
    let (class, _) = type_class(s, wanted)?;
    if !matches!(class, ResultClass::Composite | ResultClass::CompositeDomain | ResultClass::Record)
    {
        let message = "first argument must be a rowtype";
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
    }
    let record = c.arg_opt(0);
    let Some(value) = c.arg_opt(1) else { return Ok(record.cloned()) };
    let pairs = Pairs::new(value)?;
    if pairs.len() == 0 && record.is_some() {
        return Ok(record.cloned());
    }
    let (desc, mut row) = match record {
        Some(record) => deform(s, record)?,
        None => (row_type(s, wanted, -1)?, Row::default()),
    };
    row.0.resize(desc.len(), None);
    for (column, field) in desc.attributes.iter().zip(&mut row.0) {
        let found = pairs.get(column.name.as_bytes());
        if column.dropped {
            *field = None;
        } else if found.is_some() || record.is_none() {
            // A null is read too: the type can be a domain that does not take it.
            let mut input = Io::new(s, column.type_oid, IoKind::Input)?;
            *field = input.read(s, found.flatten(), column.type_mod)?;
        }
    }
    let made = form(s, &desc, row)?;
    if wanted == desc.type_oid {
        return Ok(Some(made));
    }
    Ok(domain::check(s, wanted, Some(made))?)
}
