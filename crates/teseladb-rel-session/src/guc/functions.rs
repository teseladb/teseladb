//! Translated from utils/misc/guc_funcs.c of the reference (see NOTICE): the functions of SQL over the variables.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, TupleDesc, states,
};

use super::table::{self, Kind, Variable, flag};
use super::{show, state, statement, system, units, value};

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("show_config_by_name", current_setting),
    ("show_config_by_name_missing_ok", current_setting),
    ("set_config_by_name", set_config),
    ("show_all_settings", all_settings),
    ("show_all_file_settings", system_settings),
    ("pg_settings_get_flags", flags_of),
];

fn current_setting(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let name = call.arg_str(0)?;
    let missing_ok = call.arg_opt(1).map(Datum::as_bool).transpose()? == Some(true);
    if missing_ok && state::find(s, name).is_none() {
        return Ok(None);
    }
    Ok(Some(Datum::text(&show::by_name(s, name)?.1)))
}

fn set_config(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(name) = call.arg_opt(0) else {
        let message = "SET requires parameter name";
        return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
    };
    let name = name.as_str()?;
    let value = call.arg_opt(1).map(Datum::as_str).transpose()?;
    let local = call.arg_opt(2).map(Datum::as_bool).transpose()? == Some(true);
    statement::set_from_client(s, name, value, local)?;
    Ok(Some(Datum::text(&show::by_name(s, name)?.1)))
}

fn texts(s: &mut Session, values: impl Iterator<Item = &'static str>) -> SqlResult<Datum> {
    let values = values.map(|v| Some(Datum::text(v))).collect();
    let layout = s.type_info(pg_type::TEXTOID)?.layout;
    Array::vector(pg_type::TEXTOID, values).to_datum(layout)
}

fn flags_of(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    const SHOWN: [(u32, &str); 6] = [
        (flag::EXPLAIN, "EXPLAIN"),
        (flag::NO_RESET, "NO_RESET"),
        (flag::NO_RESET_ALL, "NO_RESET_ALL"),
        (flag::NO_SHOW_ALL, "NO_SHOW_ALL"),
        (flag::NOT_IN_SAMPLE, "NOT_IN_SAMPLE"),
        (flag::RUNTIME_COMPUTED, "RUNTIME_COMPUTED"),
    ];
    let Some(v) = state::find(s, call.arg_str(0)?) else { return Ok(None) };
    texts(s, SHOWN.iter().filter(|(f, _)| v.has(*f)).map(|(_, name)| *name)).map(Some)
}

/// The columns of the view, the types aside from text by their place.
fn settings_desc() -> Rc<TupleDesc> {
    const COLUMNS: [&str; 17] = [
        "name",
        "setting",
        "unit",
        "category",
        "short_desc",
        "extra_desc",
        "context",
        "vartype",
        "source",
        "min_val",
        "max_val",
        "enumvals",
        "boot_val",
        "reset_val",
        "sourcefile",
        "sourceline",
        "pending_restart",
    ];
    let type_of = |name: &str| match name {
        "enumvals" => pg_type::TEXTARRAYOID,
        "sourceline" => pg_type::INT4OID,
        "pending_restart" => pg_type::BOOLOID,
        _ => pg_type::TEXTOID,
    };
    let column = |name: &&str| Attribute::new(*name, type_of(name), -1, Oid::INVALID);
    Rc::new(TupleDesc::new(COLUMNS.iter().map(column).collect()))
}

/// A value as the view shows it: a real number with fewer digits than it has.
fn listed(v: &Variable, text: Option<Rc<str>>) -> Option<Datum> {
    let text = text?;
    Some(match (v.kind, text.parse::<f64>()) {
        (Kind::Real(..), Ok(number)) => Datum::text(units::general(number)),
        _ => Datum::text(&text),
    })
}

fn setting(s: &mut Session, v: &Variable) -> SqlResult<Row> {
    let text = |t: &str| Some(Datum::text(t));
    let shown = show::shown(s, v, false);
    let source = state::current(s, v).source;
    let (min, max, choices) = match v.kind {
        Kind::Int(_, min, max) => (text(&min.to_string()), text(&max.to_string()), None),
        Kind::Real(_, min, max) => (text(&units::general(min)), text(&units::general(max)), None),
        Kind::Enum(_, choices) => {
            let names = choices.iter().filter(|c| !c.hidden).map(|c| c.name);
            (None, None, Some(texts(s, names)?))
        }
        Kind::Named(_, names) => (None, None, Some(texts(s, names.iter().copied())?)),
        Kind::Bool(_) | Kind::Text(_) => (None, None, None),
    };
    let reset = state::reset_value(s, v).value;
    Ok(Row(vec![
        text(&v.name),
        text(&shown),
        v.unit.and_then(|u| text(units::name(u))),
        text(&table::text(v.group)),
        text(&table::text(v.short)),
        v.long.and_then(|l| text(&table::text(l))),
        text(v.context.name()),
        text(v.kind.name()),
        text(source.name()),
        min,
        max,
        choices,
        listed(v, value::boot(v)),
        listed(v, reset),
        // The values of the cluster have no file.
        None,
        None,
        Some(Datum::Bool(state::waits_for_restart(s, v))),
    ]))
}

/// The settings of the cluster, and whether each one could be used. They are in no file.
fn system_settings(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    const COLUMNS: [(&str, Oid); 7] = [
        ("sourcefile", pg_type::TEXTOID),
        ("sourceline", pg_type::INT4OID),
        ("seqno", pg_type::INT4OID),
        ("name", pg_type::TEXTOID),
        ("setting", pg_type::TEXTOID),
        ("applied", pg_type::BOOLOID),
        ("error", pg_type::TEXTOID),
    ];
    let mut rows = Vec::new();
    for (at, (name, value)) in system::written(s)?.into_iter().enumerate() {
        let error = system::why_not(s, &name, &value);
        rows.push(Row(vec![
            None,
            None,
            Some(Datum::Int4(at as i32 + 1)),
            Some(Datum::text(name)),
            Some(Datum::text(value)),
            Some(Datum::Bool(error.is_none())),
            error.map(Datum::text),
        ]));
    }
    let columns = COLUMNS.iter().map(|(name, t)| Attribute::new(*name, *t, -1, Oid::INVALID));
    call.state.set.desc = Some(Rc::new(TupleDesc::new(columns.collect())));
    call.state.set.rows = Some(rows);
    Ok(None)
}

fn all_settings(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let all = state::shown_in_lists(s);
    let mut rows = Vec::with_capacity(all.len());
    for v in &all {
        if show::is_visible(s, v)? {
            rows.push(setting(s, v)?);
        }
    }
    call.state.set.desc = Some(settings_desc());
    call.state.set.rows = Some(rows);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_testkit::Kit;

    use super::*;

    /// Rows of the view of a server of the reference, without the two texts that say what each one is for.
    const ROWS: [&str; 6] = [
        "autovacuum_vacuum_cost_delay|2|ms|Vacuuming / Automatic Vacuuming|sighup|real|default|-1|100||2|2",
        "bytea_output|hex||Client Connection Defaults / Statement Behavior|user|enum|default|||{escape,hex}|hex|hex",
        "log_statement|none||Reporting and Logging / What to Log|superuser|enum|default|||{none,ddl,mod,all}|none|none",
        "search_path|\"$user\", public||Client Connection Defaults / Statement Behavior|user|string|default||||\"$user\", public|\"$user\", public",
        "seq_page_cost|1||Query Tuning / Planner Cost Constants|user|real|default|0|1.79769e+308||1|1",
        "work_mem|4096|kB|Resource Usage / Memory|user|integer|default|64|2147483647||4096|4096",
    ];

    #[test]
    fn the_view_has_the_rows_of_the_reference() {
        let mut kit = Kit::new(&[]);
        let s = &mut kit.session;
        let layout = s.type_info(pg_type::TEXTOID).unwrap().layout;
        for expected in ROWS {
            let name = expected.split('|').next().unwrap();
            let v = state::find(s, name).unwrap();
            let row = setting(s, &v).unwrap();
            let shown = |i: usize| match (&row.0[i], i) {
                (None, _) => String::new(),
                (Some(names), 11) => {
                    let names = Array::from_datum(names, layout).unwrap().values;
                    let names: Vec<&str> =
                        names.iter().flatten().map(|n| n.as_str().unwrap()).collect();
                    format!("{{{}}}", names.join(","))
                }
                (Some(text), _) => text.as_str().unwrap().to_owned(),
            };
            let texts: Vec<String> = (0..14).filter(|i| !matches!(i, 4 | 5)).map(shown).collect();
            assert_eq!(texts.join("|"), expected);
        }
    }
}
