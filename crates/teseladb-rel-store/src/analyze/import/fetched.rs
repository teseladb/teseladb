//! Translated from `import_fetched_statistics` and what calls it of the foreign wrapper of the reference
//! (see NOTICE): the statistics another place keeps of a table, put here instead of those of a sample.

use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::foreign_sample::{KeptColumn, KeptStatistics};
use teseladb_rel_core::functions::{F_ARRAY_IN, F_FLOAT4IN, F_INT4IN};
use teseladb_rel_core::ids::pg_type::{FLOAT4ARRAYOID, FLOAT4OID, INT4OID};
use teseladb_rel_core::{Datum, Oid, Relation, Session, Severity, SqlResult, states};

use super::{SqlError, attribute, relation, warn};

/// The value of a text of the other place, with the type an argument has.
fn value(s: &mut Session, type_oid: Oid, text: &str) -> SqlResult<Option<Datum>> {
    let (function, element) = match type_oid {
        FLOAT4OID => (F_FLOAT4IN, FLOAT4OID),
        INT4OID => (F_INT4IN, INT4OID),
        FLOAT4ARRAYOID => (F_ARRAY_IN, FLOAT4OID),
        _ => return Ok(Some(Datum::text(text))),
    };
    let args = [Some(Datum::text(text)), Some(element.into()), Some((-1_i32).into())];
    s.call(function, Oid::INVALID, &args)
}

fn column(s: &mut Session, table: Oid, column: &KeptColumn) -> SqlResult<bool> {
    attribute::delete(s, table, column.number, false)?;
    let mut values = Vec::with_capacity(column.values.len());
    for (text, type_oid) in column.values.iter().zip(attribute::types_of_values()) {
        let value = text.as_deref().map(|text| value(s, type_oid, text)).transpose()?;
        values.push(value.flatten());
    }
    attribute::import(s, table, column.number, values)
}

/// Puts the statistics of a table here, and says whether it could. `tells` asks for a message.
pub fn import(
    s: &mut Session,
    table: &Relation,
    kept: &KeptStatistics,
    tells: bool,
) -> SqlResult<bool> {
    let schema = get_namespace_name(s, table.namespace)?.unwrap_or_default();
    let name = format!("foreign table \"{schema}.{}\"", table.name);
    let failed = format!("could not import statistics for {name} ---");
    // Those of the columns fail more easily, and nothing of the table changes then.
    for of in &kept.columns {
        if !column(s, table.oid, of)? {
            let text = format!(
                "{failed} attribute statistics import failed for column \"{}\" of this foreign table",
                of.name
            );
            warn(s, states::WARNING, text);
            return Ok(false);
        }
    }
    if !relation::import(s, table.oid, kept.pages, kept.rows as f32)? {
        let text = format!("{failed} relation statistics import failed for this foreign table");
        warn(s, states::WARNING, text);
        return Ok(false);
    }
    if tells {
        let text = format!("finished importing statistics for {name}");
        s.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text));
    }
    Ok(true)
}
