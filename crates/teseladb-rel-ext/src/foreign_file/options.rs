//! The options of the wrapper.

use teseladb_rel_catalog::acl::has_privs_of_role;
use teseladb_rel_catalog::foreign::{column_options, server, table, wrapper};
use teseladb_rel_catalog::known::{ROLE_PG_EXECUTE_SERVER_PROGRAM, ROLE_PG_READ_SERVER_FILES};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_attribute, pg_foreign_table, pg_type};
use teseladb_rel_core::levenshtein::closest_match;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::file_rows::{FileCopy, FileOrigin};
use teseladb_rel_nodes::{DefElem, Node};

const TABLE: Oid = pg_foreign_table::FOREIGN_TABLE_RELATION_ID;
const COLUMN: Oid = pg_attribute::ATTRIBUTE_RELATION_ID;

const FILENAME: &str = "filename";
const PROGRAM: &str = "program";
const FORCE_NOT_NULL: &str = "force_not_null";
const FORCE_NULL: &str = "force_null";

/// The options of a table.
const OF_TABLE: [&str; 13] = [
    FILENAME,
    PROGRAM,
    "format",
    "header",
    "delimiter",
    "quote",
    "escape",
    "null",
    "default",
    "encoding",
    "on_error",
    "log_verbosity",
    "reject_limit",
];
/// Those of a column.
const OF_COLUMN: [&str; 2] = [FORCE_NOT_NULL, FORCE_NULL];

/// The most changes between a name and the one it is taken for.
const MOST_CHANGES: u32 = 4;

/// An option of `COPY`.
pub fn element(name: &str, arg: Node) -> Node {
    DefElem { defname: Some(name.to_owned()), arg: Some(arg), location: -1, ..DefElem::default() }
        .into()
}

/// The options as they are given, each `name=text`.
fn written(given: &Datum) -> SqlResult<Vec<String>> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("a text has no layout"))?;
    let given = Array::from_datum(given, layout)?;
    given.values.iter().flatten().map(|option| Ok(option.as_str()?.to_owned())).collect()
}

fn of_text((name, value): (String, String)) -> Node {
    element(&name, Node::String(value))
}

/// `defGetBoolean` of a text.
fn boolean(name: &str, value: &str) -> SqlResult<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "on" => Ok(true),
        "false" | "off" => Ok(false),
        _ => {
            let message = format!("{name} requires a Boolean value");
            Err(SqlError::new(states::SYNTAX_ERROR, message))
        }
    }
}

fn unknown(name: &str, valid: &[&str]) -> SqlResult<SqlError> {
    let message = format!("invalid option \"{name}\"");
    let error = SqlError::new(states::FDW_INVALID_OPTION_NAME, message);
    if valid.is_empty() {
        return Ok(error.hint("There are no valid options in this context."));
    }
    Ok(match closest_match(name, valid.iter().copied(), MOST_CHANGES)? {
        Some(near) => error.hint(format!("Perhaps you meant the option \"{near}\".")),
        None => error,
    })
}

/// Only some roles choose which file is read or which program runs.
fn check_role(s: &mut Session, option: &str) -> SqlResult<()> {
    let (role, name) = if option == FILENAME {
        (ROLE_PG_READ_SERVER_FILES, "pg_read_server_files")
    } else {
        (ROLE_PG_EXECUTE_SERVER_PROGRAM, "pg_execute_server_program")
    };
    let user = s.user;
    if has_privs_of_role(s, user, role)? {
        return Ok(());
    }
    let message =
        format!("permission denied to set the \"{option}\" option of a file_fdw foreign table");
    let detail = format!("Only roles with privileges of the \"{name}\" role may set this option.");
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message).detail(detail))
}

/// `file_fdw_validator`
pub fn validate(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (given, catalog) = (written(call.arg(0)?)?, call.arg_oid(1)?);
    let valid: &[&str] = match catalog {
        TABLE => &OF_TABLE,
        COLUMN => &OF_COLUMN,
        _ => &[],
    };
    let twice = || SqlError::new(states::SYNTAX_ERROR, "conflicting or redundant options");
    let mut has_origin = false;
    let mut forced: Vec<String> = Vec::new();
    let mut others = Vec::new();
    for option in given {
        let (name, value) = option.split_once('=').unwrap_or((&option, ""));
        if !valid.contains(&name) {
            return Err(unknown(name, valid)?);
        }
        match name {
            FILENAME | PROGRAM => {
                if has_origin {
                    return Err(twice());
                }
                check_role(s, name)?;
                has_origin = true;
            }
            FORCE_NOT_NULL | FORCE_NULL => {
                if forced.iter().any(|f| f == name) {
                    let hint = format!("Option \"{name}\" supplied more than once for a column.");
                    return Err(twice().hint(hint));
                }
                forced.push(name.to_owned());
                boolean(name, value)?;
            }
            _ => others.push(of_text((name.to_owned(), value.to_owned()))),
        }
    }
    let FileCopy { check, .. } = *s.slot::<FileCopy>();
    check(s, &others)?;
    if catalog == TABLE && !has_origin {
        return Err(no_origin(states::FDW_DYNAMIC_PARAMETER_VALUE_NEEDED));
    }
    Ok(None)
}

fn no_origin(code: teseladb_rel_core::SqlState) -> SqlError {
    let message = "either filename or program is required for file_fdw foreign tables";
    SqlError::new(code, message)
}

/// `fileGetOptions`: what a table reads and with which options of `COPY`.
pub fn of(s: &mut Session, relation: &Relation) -> SqlResult<(FileOrigin, Vec<Node>)> {
    let table = table(s, relation.oid)?;
    let server = server(s, table.server)?;
    let wrapper = wrapper(s, server.wrapper)?;
    let all = [wrapper.options, server.options, table.options].concat();
    let mut origin = None;
    let mut options = Vec::with_capacity(all.len());
    for (name, value) in all {
        if origin.is_none() && (name == FILENAME || name == PROGRAM) {
            origin = Some(FileOrigin { is_program: name == PROGRAM, name: value });
        } else {
            options.push(of_text((name, value)));
        }
    }
    options.extend(of_columns(s, relation)?);
    let origin = origin.ok_or_else(|| no_origin(states::INTERNAL_ERROR))?;
    Ok((origin, options))
}

/// `get_file_fdw_attribute_options`: the options of the columns, as the lists `COPY` has.
fn of_columns(s: &mut Session, relation: &Relation) -> SqlResult<Vec<Node>> {
    let mut lists = [Vec::new(), Vec::new()];
    for (at, column) in relation.desc.attributes.iter().enumerate().filter(|(_, c)| !c.dropped) {
        for (name, value) in column_options(s, relation.oid, at as i16 + 1)? {
            let list = OF_COLUMN.iter().position(|known| *known == name);
            if let Some(list) = list
                && boolean(&name, &value)?
            {
                lists[list].push(Node::String(column.name.to_string()));
            }
        }
    }
    let named = OF_COLUMN.iter().zip(lists).filter(|(_, list)| !list.is_empty());
    Ok(named.map(|(name, list)| element(name, Node::List(list))).collect())
}
