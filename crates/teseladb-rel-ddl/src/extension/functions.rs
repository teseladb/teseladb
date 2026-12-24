//! Translated from the functions of SQL of commands/extension.c of the reference (see NOTICE).

use teseladb_names::rel;
use teseladb_rel_catalog::dependency::{CurrentExtension, extension_of};
use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::extension::Libraries;
use teseladb_rel_core::ids::pg_type::NAMEOID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, PgFn, Row, Session, SqlError, SqlResult, states};

use super::contents::add_config;
use super::control::{Control, check_extension_name};
use super::versions::Versions;

type Value = SqlResult<Option<Datum>>;

/// Where the files of an extension are: all of them come with the server.
const PLACE: &str = "$system";

/// The functions of the extensions.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_available_extensions", available),
    ("pg_available_extension_versions", available_versions),
    ("pg_extension_update_paths", update_paths),
    ("pg_extension_config_dump", config_dump),
    ("pg_get_loaded_modules", loaded_modules),
];

/// Gives all the rows in one call.
fn rows(call: &mut FnCall<'_>, rows: Vec<Row>) -> Value {
    call.state.set.rows = Some(rows);
    call.state.set.done = true;
    Ok(None)
}

fn text(of: Option<&str>) -> Option<Datum> {
    of.map(Datum::from)
}

fn controls(s: &Session) -> SqlResult<Vec<Control>> {
    s.functions().extensions().iter().map(|e| Control::read(e)).collect()
}

fn available(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let mut out = Vec::new();
    for c in controls(s)? {
        out.push(Row(vec![
            text(Some(c.of.name)),
            text(c.default_version.as_deref()),
            text(Some(PLACE)),
            text(c.comment.as_deref()),
        ]));
    }
    rows(call, out)
}

fn available_versions(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let mut out = Vec::new();
    for c in controls(s)? {
        let requires = if c.requires.is_empty() {
            None
        } else {
            let names = c.requires.iter().map(|n| Some(Datum::from(n.as_str()))).collect();
            let layout = ElementLayout::builtin(NAMEOID)
                .ok_or_else(|| SqlError::internal("a type of the system has no layout"))?;
            Some(Array::vector(NAMEOID, names).to_datum(layout)?)
        };
        let row = |version: &str| {
            Row(vec![
                text(Some(c.of.name)),
                text(Some(version)),
                Some(c.superuser.into()),
                Some(c.trusted.into()),
                Some(c.relocatable.into()),
                text(c.schema.as_deref()),
                requires.clone(),
                text(Some(PLACE)),
                text(c.comment.as_deref()),
            ])
        };
        let versions = Versions::of(c.of);
        for (first, _) in versions.names().filter(|(_, installable)| *installable) {
            out.push(row(first));
            for (later, _) in versions.names().filter(|(_, installable)| !*installable) {
                if versions.install(later).is_some_and(|(start, _)| start == first) {
                    out.push(row(later));
                }
            }
        }
    }
    rows(call, out)
}

fn update_paths(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let name = call.arg_str(0)?.to_owned();
    check_extension_name(&name)?;
    let versions = Versions::of(Control::of(s, &name)?.of);
    let mut out = Vec::new();
    for (from, _) in versions.names() {
        for (to, _) in versions.names().filter(|(to, _)| *to != from) {
            let path = versions.between(from, to);
            let path = path.map(|p| format!("{from}--{}", p.join("--")));
            out.push(Row(vec![text(Some(from)), text(Some(to)), text(path.as_deref())]));
        }
    }
    rows(call, out)
}

fn config_dump(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let (table, condition) = (call.arg_oid(0)?, call.arg_str(1)?.to_owned());
    let Some(current) = s.slot::<CurrentExtension>().0 else {
        let text = "pg_extension_config_dump() can only be called from an SQL script executed by CREATE EXTENSION";
        return Err(SqlError::unsupported(text));
    };
    let name = get_rel_name(s, table)?.ok_or_else(|| {
        let text = format!("OID {table} does not refer to a table");
        SqlError::new(states::UNDEFINED_TABLE, text)
    })?;
    if extension_of(s, PgClass::CATALOG, table)? != current {
        let text = format!("table \"{name}\" is not a member of the extension being created");
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    }
    add_config(s, current, table, &condition)?;
    Ok(Some(Datum::from("")))
}

fn loaded_modules(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let loaded = s.slot::<Libraries>().loaded.clone();
    let row = |name: &&str| {
        Row(vec![text(Some(name)), text(Some(rel::VERSION)), Some(format!("{name}.so").into())])
    };
    rows(call, loaded.iter().map(row).collect())
}
