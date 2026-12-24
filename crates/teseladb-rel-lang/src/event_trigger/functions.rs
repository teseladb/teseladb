//! Translated from the functions of commands/event_trigger.c of the reference (see NOTICE).

use teseladb_rel_catalog::describe::{identity, object_type};
use teseladb_rel_catalog::lsyscache::get_namespace_name_or_temp;
use teseladb_rel_catalog::object::{ObjectAddress, object_namespace, property};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, PgFn, Row, Session, SqlError, SqlResult, states};

use super::state::{Gone, What, current};

type Value = SqlResult<Option<Datum>>;

/// The functions that the functions of the triggers call.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_event_trigger_dropped_objects", pg_event_trigger_dropped_objects),
    ("pg_event_trigger_table_rewrite_oid", pg_event_trigger_table_rewrite_oid),
    ("pg_event_trigger_table_rewrite_reason", pg_event_trigger_table_rewrite_reason),
    ("pg_event_trigger_ddl_commands", pg_event_trigger_ddl_commands),
];

fn only_in(function: &str, place: &str) -> SqlError {
    let message = format!("{function}() can only be called in {place} function");
    SqlError::new(states::E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED, message)
}

fn all(call: &mut FnCall<'_>, rows: Vec<Row>) -> Value {
    call.state.set.rows = Some(rows);
    call.state.set.done = true;
    Ok(None)
}

fn text(value: Option<String>) -> Option<Datum> {
    value.map(Datum::text)
}

fn texts(values: &[String]) -> Value {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("the type text is not in the catalogs"))?;
    let values = values.iter().map(|v| Some(Datum::text(v))).collect();
    Array::vector(pg_type::TEXTOID, values).to_datum(layout).map(Some)
}

fn dropped_row(gone: &Gone) -> SqlResult<Row> {
    let of = &gone.identity;
    let (names, args) =
        if of.names.is_empty() { (None, None) } else { (texts(&of.names)?, texts(&of.args)?) };
    Ok(Row(vec![
        Some(gone.address.catalog.into()),
        Some(gone.address.object.into()),
        Some(gone.address.sub.into()),
        Some(gone.original.into()),
        Some(gone.normal.into()),
        Some(gone.temporary.into()),
        text(Some(gone.kind.clone())),
        text(gone.schema.clone()),
        text(gone.name.clone()),
        text(Some(of.text.clone())),
        names,
        args,
    ]))
}

fn pg_event_trigger_dropped_objects(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let Some(query) = current(s).filter(|q| q.in_drop) else {
        return Err(only_in("pg_event_trigger_dropped_objects", "a sql_drop event trigger"));
    };
    // The last one kept is the first.
    let rows = query.gone.iter().rev().map(dropped_row).collect::<SqlResult<_>>()?;
    all(call, rows)
}

fn pg_event_trigger_table_rewrite_oid(s: &mut Session, _: &mut FnCall<'_>) -> Value {
    let rewriting = current(s).and_then(|q| q.rewriting);
    let place = "a table_rewrite event trigger";
    let (table, _) =
        rewriting.ok_or_else(|| only_in("pg_event_trigger_table_rewrite_oid", place))?;
    Ok(Some(table.into()))
}

fn pg_event_trigger_table_rewrite_reason(s: &mut Session, _: &mut FnCall<'_>) -> Value {
    let rewriting = current(s).and_then(|q| q.rewriting).filter(|r| r.1 != 0);
    let place = "a table_rewrite event trigger";
    let (_, reason) =
        rewriting.ok_or_else(|| only_in("pg_event_trigger_table_rewrite_reason", place))?;
    Ok(Some(reason.into()))
}

/// The columns of a command that tell of its object, or `None` when the command itself dropped it later.
fn object_columns(s: &mut Session, object: ObjectAddress) -> SqlResult<Option<[Option<Datum>; 3]>> {
    let Some(of) = identity(s, object, true)? else { return Ok(None) };
    let kind = object_type(s, object, true)?;
    let mut schema = None;
    if property(object.catalog).is_some_and(|p| p.namespace_column().is_some()) {
        let oid = object_namespace(s, object.catalog, object.object)?;
        schema = get_namespace_name_or_temp(s, oid)?;
    }
    Ok(Some([text(Some(kind)), text(schema), text(Some(of.text))]))
}

fn pg_event_trigger_ddl_commands(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let Some(query) = current(s) else {
        return Err(only_in("pg_event_trigger_ddl_commands", "an event trigger"));
    };
    let commands = query.commands.clone();
    let mut rows = Vec::new();
    for (place, command) in (0i64..).zip(commands) {
        let (address, [kind, schema, identity]) = match command.what {
            What::Object(object) => {
                let Some(columns) = object_columns(s, object)? else { continue };
                let address =
                    [object.catalog.into(), object.object.into(), object.sub.into()].map(Some);
                (address, columns)
            }
            What::Privileges(kind) => ([None, None, None], [Some(kind.into()), None, None]),
        };
        let [catalog, object, sub] = address;
        rows.push(Row(vec![
            catalog,
            object,
            sub,
            Some(command.tag.into()),
            kind,
            schema,
            identity,
            Some(command.in_extension.into()),
            // The last column is of a type without a text: its place in the list says which command it is.
            Some(place.into()),
        ]));
    }
    all(call, rows)
}
