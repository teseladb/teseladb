//! The triggers that keep a `tsvector` column with the lexemes of other columns. Translated from utils/adt/tsvector_op.c of the
//! reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::functions::F_REGCONFIGIN;
use teseladb_rel_core::ids::pg_type::{REGCONFIGOID, TEXTOID, TSVECTOROID};
use teseladb_rel_core::trigger::{TriggerData, TriggerOp, TriggerWhen};
use teseladb_rel_core::{
    Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, SqlState, states,
};

use crate::fts::config::{Parsed, parse_text};
use crate::fts::to_ts::make_vector;
use crate::support::typcache::binary_coercible;

/// The columns every table has besides its own.
const SYSTEM: [&str; 6] = ["ctid", "xmin", "cmin", "xmax", "cmax", "tableoid"];

/// The place of a column in the table. `missing` and `wrong` say what the error is.
fn column(
    s: &mut Session,
    data: &TriggerData,
    name: &str,
    wanted: Oid,
    missing: &str,
    wrong: &str,
) -> SqlResult<usize> {
    let columns = &data.relation.desc.attributes;
    let found = columns.iter().position(|a| !a.dropped && *a.name == *name);
    if found.is_none() && !SYSTEM.contains(&name) {
        let message = format!("{missing} \"{name}\" does not exist");
        return Err(SqlError::new(states::UNDEFINED_COLUMN, message));
    }
    if let Some(n) = found
        && binary_coercible(s, columns[n].type_oid, wanted)?
    {
        return Ok(n);
    }
    let message = format!("column \"{name}\" is not of {wrong} type");
    Err(SqlError::new(states::DATATYPE_MISMATCH, message))
}

/// Whether a name has a schema.
fn is_qualified(name: &str) -> bool {
    let mut quoted = false;
    name.bytes().any(|b| {
        quoted ^= b == b'"';
        !quoted && b == b'.'
    })
}

/// The configuration that a trigger names.
fn named_config(s: &mut Session, name: &str) -> SqlResult<Oid> {
    if !is_qualified(name) {
        let message = format!("text search configuration name \"{name}\" must be schema-qualified");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    let oid = s.call(F_REGCONFIGIN, Oid::INVALID, &[Some(name.into())])?;
    oid.map_or(Ok(Oid::INVALID), |oid| oid.as_oid())
}

fn update(s: &mut Session, call: &FnCall<'_>, config_column: bool) -> SqlResult<Option<Datum>> {
    let wrong = |what: &str| SqlError::internal(format!("tsvector_update_trigger: {what}"));
    let context: Option<Rc<TriggerData>> =
        call.state.context.clone().and_then(|c| c.downcast().ok());
    let data = context.ok_or_else(|| wrong("not fired by trigger manager"))?;
    if !data.for_each_row {
        return Err(wrong("must be fired for row"));
    }
    if data.when != TriggerWhen::Before {
        return Err(wrong("must be fired BEFORE event"));
    }
    let (row, mut needed) = match data.op {
        TriggerOp::Insert => (&data.row, true),
        TriggerOp::Update => (&data.new_row, false),
        _ => return Err(wrong("must be fired for INSERT or UPDATE")),
    };
    let mut row = row.clone().ok_or_else(|| wrong("not fired by trigger manager"))?;
    let [target, config, texts @ ..] = &data.trigger.arguments[..] else {
        return Err(wrong("arguments must be tsvector_field, ts_config, text_field1, ...)"));
    };
    if texts.is_empty() {
        return Err(wrong("arguments must be tsvector_field, ts_config, text_field1, ...)"));
    }
    let target = column(s, &data, target, TSVECTOROID, "tsvector column", "tsvector")?;
    let config = if config_column {
        let n = column(s, &data, config, REGCONFIGOID, "configuration column", "regconfig")?;
        let value = row.0.get(n).cloned().flatten();
        let null = || null_config(config);
        value.ok_or_else(null)?.as_oid()?
    } else {
        named_config(s, config)?
    };
    let mut parsed = Parsed::default();
    for name in texts {
        let n = column(s, &data, name, TEXTOID, "column", "a character")?;
        let value = row.0.get(n).cloned().flatten();
        // The trigger is not told which columns the statement sets: the vector is made again if one of its texts is another.
        let old = data.row.as_ref().and_then(|old| old.0.get(n).cloned().flatten());
        needed |= value != old;
        if let Some(value) = value {
            parse_text(s, config, &mut parsed, value.as_str()?)?;
        }
    }
    if needed {
        let vector = make_vector(parsed)?;
        if row.0.len() <= target {
            row.0.resize(target + 1, None);
        }
        row.0[target] = Some(vector);
    }
    data.result.replace(Some(row));
    Ok(None)
}

fn null_config(name: &str) -> SqlError {
    let state: SqlState = states::NULL_VALUE_NOT_ALLOWED;
    SqlError::new(state, format!("configuration column \"{name}\" must not be null"))
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("tsvector_update_trigger_byid", |s, call| update(s, call, false)),
        ("tsvector_update_trigger_bycolumn", |s, call| update(s, call, true)),
    ]);
}
