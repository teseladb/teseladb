//! Translated from the scripts of commands/extension.c of the reference (see NOTICE): what a script makes is of its
//! extension.

use std::rc::Rc;

use teseladb_rel_catalog::acl::{AclResult, is_superuser, object_check, role_name};
use teseladb_rel_catalog::dependency::CurrentExtension;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_authid::BOOTSTRAP_SUPERUSERID;
use teseladb_rel_core::ids::pg_database::DATABASE_RELATION_ID;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::{Datum, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::pipeline::{Collect, ParamTypes, Params, Pipeline, TopLevel};
use teseladb_rel_nodes::{ACL_CREATE, CmdType, Node, PlannedStmt, RawStmt};

use super::control::Control;

const CURSOR_OPT_PARALLEL_OK: i32 = 0x0800;

/// Where an extension goes, for its script.
pub(super) struct Place<'a> {
    pub extension: Oid,
    pub schema: &'a str,
    /// The schemas of those it needs, in their order.
    pub required: &'a [Oid],
}

/// Whether the extension can be installed by a user that is not a superuser.
fn is_trusted(s: &mut Session, control: &Control) -> SqlResult<bool> {
    let (database, user) = (s.database, s.user);
    Ok(control.trusted
        && object_check(s, DATABASE_RELATION_ID, database, user, ACL_CREATE)? == AclResult::Ok)
}

fn denied(control: &Control, update: bool) -> SqlError {
    let what = if update { "update" } else { "create" };
    let name = control.of.name;
    let text = format!("permission denied to {what} extension \"{name}\"");
    let hint = if control.trusted {
        format!("Must have CREATE privilege on current database to {what} this extension.")
    } else {
        format!("Must be superuser to {what} this extension.")
    };
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).hint(hint)
}

/// Fails for a schema that would be another one in the path of another session.
fn check_path_element(name: &str) -> SqlResult<()> {
    if name.starts_with("pg_temp_")
        || name.starts_with("pg_toast_temp_")
        || name == "pg_temp"
        || name == "$user"
    {
        let text = format!("unacceptable extension schema name \"{name}\"");
        return Err(SqlError::new(states::RESERVED_NAME, text));
    }
    Ok(())
}

/// Fails for a name that could change what a script says once it is in it. `extension` is that of the schema, or none for
/// the owner.
fn check_replacement(name: &str, extension: Option<&str>) -> SqlResult<()> {
    let of = match extension {
        Some(extension) => format!("extension \"{extension}\" schema"),
        None => "extension owner".to_owned(),
    };
    let text = if name.contains(['"', '$', '\'', '\\']) {
        format!("invalid character in {of}: must not contain any of \"\"$'\\\"")
    } else if name.contains(['\n', '\r'])
        || ["--", "/*", "*/"].iter().any(|part| name.contains(part))
    {
        format!(
            "invalid string in {of}: must not contain newline, carriage return, \"--\", \"/*\", or \"*/\""
        )
    } else if ["@extowner@", "@extschema", "MODULE_PATHNAME"].iter().any(|p| name.contains(p)) {
        format!(
            "invalid string in {of}: must not contain \"@extowner@\", \"@extschema\", or \"MODULE_PATHNAME\""
        )
    } else {
        return Ok(());
    };
    Err(SqlError::new(states::INVALID_TEXT_REPRESENTATION, text))
}

/// The text of a script as it runs: without the orders for the client, and with the names of this place.
fn ready(
    s: &mut Session,
    control: &Control,
    script: &str,
    place: &Place<'_>,
    owner: Oid,
) -> SqlResult<String> {
    let lines = script.split('\n').map(|l| if l.starts_with("\\echo") { "" } else { l });
    let mut text = lines.collect::<Vec<_>>().join("\n");
    if script.contains("@extowner@") {
        let name = role_name(s, owner)?;
        text = text.replace("@extowner@", &quote_identifier(s, &name));
        check_replacement(&name, None)?;
    }
    if !control.relocatable && text.contains("@extschema@") {
        text = text.replace("@extschema@", &quote_identifier(s, place.schema));
        check_replacement(place.schema, Some(control.of.name))?;
    }
    for (required, schema) in control.requires.iter().zip(place.required) {
        let token = format!("@extschema:{required}@");
        if text.contains(&token) {
            let name = get_namespace_name(s, *schema)?.unwrap_or_default();
            text = text.replace(&token, &quote_identifier(s, &name));
            check_replacement(&name, Some(required))?;
        }
    }
    Ok(match &control.module {
        Some(module) => text.replace("MODULE_PATHNAME", module),
        None => text,
    })
}

/// The variables a script runs with.
fn variables(s: &mut Session, place: &Place<'_>) -> SqlResult<Datum> {
    let quiet = |level: Option<&str>| {
        level.is_some_and(|l| {
            ["warning", "error", "fatal", "panic"].iter().any(|q| l.eq_ignore_ascii_case(q))
        })
    };
    let mut out: Vec<String> = Vec::new();
    if !quiet(s.guc.get("client_min_messages")) {
        out.push("client_min_messages=warning".to_owned());
    }
    let user = s.user;
    let log = s.guc.get("log_min_messages");
    if log.is_some() && !quiet(log) && is_superuser(s, user)? {
        out.push("log_min_messages=warning".to_owned());
    }
    out.push("check_function_bodies=off".to_owned());
    check_path_element(place.schema)?;
    let mut path = format!("search_path={}", quote_identifier(s, place.schema));
    for schema in place.required {
        let name = get_namespace_name(s, *schema)?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for schema {schema}"))
        })?;
        check_path_element(&name)?;
        if name != "pg_catalog" {
            path += ", ";
            path += &quote_identifier(s, &name);
        }
    }
    out.push(path + ", pg_temp");
    let values = out.into_iter().map(|v| Some(v.into())).collect();
    let layout = ElementLayout::builtin(TEXTOID)
        .ok_or_else(|| SqlError::internal("a type of the system has no layout"))?;
    Array::vector(TEXTOID, values).to_datum(layout)
}

/// Runs the script that installs a version, or that goes to it from another.
pub(super) fn run(
    s: &mut Session,
    control: &Control,
    from: Option<&str>,
    to: &str,
    place: &Place<'_>,
) -> SqlResult<()> {
    let user = s.user;
    let change = control.superuser && !is_superuser(s, user)?;
    if change && !is_trusted(s, control)? {
        return Err(denied(control, from.is_some()));
    }
    let name = control.of.name;
    let (key, doing) = match from {
        None => (to.to_owned(), format!("version '{to}'")),
        Some(from) => (format!("{from}--{to}"), format!("update from version '{from}' to '{to}'")),
    };
    let text = format!("executing extension script for \"{name}\" {doing}");
    s.notice(SqlError::message(Severity::Debug(1), states::SUCCESSFUL_COMPLETION, text));
    let file = format!("{name}--{key}.sql");
    let script = control.of.scripts.iter().find(|(k, _)| *k == key).map(|(_, text)| *text);
    let script = script.ok_or_else(|| {
        let text =
            format!("could not open extension script file \"{file}\": No such file or directory");
        SqlError::new(states::UNDEFINED_FILE, text)
    })?;
    let work = |s: &mut Session| {
        let settings = *s.slot::<Settings>();
        let values = variables(s, place)?;
        let level = (settings.enter)(s, &values)?;
        s.slot::<CurrentExtension>().0 = Some(place.extension);
        let done =
            ready(s, control, script, place, user).and_then(|text| statements(s, &text, &file));
        s.slot::<CurrentExtension>().0 = None;
        done?;
        (settings.leave)(s, level)
    };
    if change {
        let limits = SecurityContext { local_user: true, ..SecurityContext::default() };
        as_user(s, Oid(BOOTSTRAP_SUPERUSERID as u32), limits, work)
    } else {
        work(s)
    }
}

/// Runs the statements of a text: `execute_sql_string`.
fn statements(s: &mut Session, text: &str, file: &str) -> SqlResult<()> {
    let parse = s.slot::<Pipeline>().parse;
    let all = parse(s, text).map_err(|e| placed(e, text, file, None))?;
    for raw in &all {
        let at = (raw.stmt_location, raw.stmt_len);
        statement(s, raw, text).map_err(|e| placed(e, text, file, Some(at)))?;
    }
    increment(s)
}

fn statement(s: &mut Session, raw: &RawStmt, text: &str) -> SqlResult<()> {
    increment(s)?;
    let stages = *s.slot::<Pipeline>();
    let query = (stages.analyze)(s, raw, text, &mut ParamTypes::default())?;
    if query.command_type == CmdType::CmdUtility {
        let plan = PlannedStmt {
            command_type: CmdType::CmdUtility,
            utility_stmt: query.utility_stmt,
            stmt_location: raw.stmt_location,
            stmt_len: raw.stmt_len,
            ..PlannedStmt::default()
        };
        return seen(s, |s| command(s, &plan, text));
    }
    let queries = (stages.rewrite)(s, query)?;
    let mut plans = Vec::with_capacity(queries.len());
    for query in queries {
        plans.push(if query.command_type == CmdType::CmdUtility {
            PlannedStmt {
                command_type: CmdType::CmdUtility,
                utility_stmt: query.utility_stmt,
                ..PlannedStmt::default()
            }
        } else {
            (stages.plan)(s, query, CURSOR_OPT_PARALLEL_OK, None)?
        });
    }
    for plan in plans {
        seen(s, |s| match plan.utility_stmt {
            Some(_) => command(s, &plan, text),
            None => {
                let mut course = (stages.execute)(s, Rc::new(plan), Params::from([]))?;
                course.run(s, true, 0, &mut Collect::default())?;
                course.finish(s)
            }
        })?;
    }
    Ok(())
}

/// Does something with all that was done before it in sight.
fn seen(s: &mut Session, work: impl FnOnce(&mut Session) -> SqlResult<()>) -> SqlResult<()> {
    increment(s)?;
    let snapshot = s.txn().statement_snapshot(s)?;
    s.txn().push_snapshot(s, snapshot);
    let done = work(s);
    s.txn().pop_snapshot(s);
    done
}

fn command(s: &mut Session, plan: &PlannedStmt, text: &str) -> SqlResult<()> {
    if let Some(Node::TransactionStmt(_)) = &plan.utility_stmt {
        let text = "transaction control statements are not allowed within an extension script";
        return Err(SqlError::unsupported(text));
    }
    *s.slot::<TopLevel>() = TopLevel(false);
    let utility = s.slot::<Pipeline>().utility;
    utility(s, plan, text, Params::from([]), &mut Collect::default()).map(|_| ())
}

/// Says where in the script an error is: `script_error_callback`. `at` is where its statement is, if one ran.
fn placed(mut error: SqlError, text: &str, file: &str, at: Option<(i32, i32)>) -> SqlError {
    let (mut start, mut len) = match at {
        Some((start, len)) => (usize::try_from(start).ok(), usize::try_from(len).unwrap_or(0)),
        None => (None, 0),
    };
    let position = error
        .fields
        .position
        .take()
        .map(|p| text.char_indices().nth(p as usize - 1).map_or(text.len(), |(byte, _)| byte));
    if let Some(position) = position {
        let inside = start.is_some_and(|s| position >= s && (len == 0 || position <= s + len));
        if !inside {
            // The statement was not read: it is looked for by the ends of the lines.
            (start, len) = (Some(0), 0);
            let bytes = text.as_bytes();
            for (i, _) in text.match_indices(';') {
                let i = if bytes.get(i + 1) == Some(&b'\r') { i + 1 } else { i };
                if bytes.get(i + 1) == Some(&b'\n') {
                    let end = i + 2;
                    if end <= position {
                        start = Some(end);
                    } else {
                        len = end - start.unwrap_or(0);
                        break;
                    }
                }
            }
        }
        let (statement, begins) = clean(text, start.unwrap_or(0), len);
        let inner = position.saturating_sub(begins).min(statement.len());
        let chars = statement.char_indices().take_while(|(i, _)| *i < inner).count();
        error.fields.internal_position = u32::try_from(chars + 1).ok();
        error.fields.internal_query = Some(statement.to_owned());
        start = Some(begins);
    } else if let Some(at) = start {
        let (statement, begins) = clean(text, at, len);
        error = error.within(format!("SQL statement \"{statement}\""));
        start = Some(begins);
    }
    let line = match start {
        Some(start) => {
            let line = 1 + text[..start].matches('\n').count();
            format!("extension script file \"{file}\", near line {line}")
        }
        None => format!("extension script file \"{file}\""),
    };
    error.within(line)
}

/// A statement without the spaces around it, and where it begins: `CleanQuerytext`.
fn clean(text: &str, start: usize, len: usize) -> (&str, usize) {
    const SPACES: &[char] = &[' ', '\t', '\n', '\r', '\u{b}', '\u{c}'];
    let rest = &text[start..];
    let whole = if len == 0 { rest } else { rest.get(..len).unwrap_or(rest) };
    let from = whole.trim_start_matches(SPACES);
    (from.trim_end_matches(SPACES), start + whole.len() - from.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_says_where_it_is_in_the_script() {
        let text = "select 1;\n\nselect no;\n";
        let error = SqlError::internal("x").at(text, 18);
        let error = placed(error, text, "one--1.sql", Some((9, 11)));
        assert_eq!(error.fields.position, None);
        assert_eq!(error.fields.internal_query.as_deref(), Some("select no"));
        assert_eq!(error.fields.internal_position, Some(8));
        assert_eq!(error.fields.context, ["extension script file \"one--1.sql\", near line 3"]);

        let error = placed(SqlError::internal("x"), text, "one--1.sql", Some((9, 11)));
        assert_eq!(
            error.fields.context,
            ["SQL statement \"select no\"", "extension script file \"one--1.sql\", near line 3"]
        );
        // Of a text that cannot be read, the statement is found by its end.
        let error = placed(SqlError::internal("x").at(text, 18), text, "one--1.sql", None);
        assert_eq!(error.fields.internal_query.as_deref(), Some("select no;"));
    }

    #[test]
    fn the_names_that_go_into_a_script_cannot_change_it() {
        let fails = |name, of| check_replacement(name, of).unwrap_err().message;
        assert_eq!(
            fails("a'b", Some("one")),
            "invalid character in extension \"one\" schema: must not contain any of \"\"$'\\\""
        );
        assert_eq!(
            fails("a--b", None),
            "invalid string in extension owner: must not contain newline, carriage return, \"--\", \"/*\", or \"*/\""
        );
        assert_eq!(
            fails("@extschema", None),
            "invalid string in extension owner: must not contain \"@extowner@\", \"@extschema\", or \"MODULE_PATHNAME\""
        );
        assert!(check_replacement("a b", None).is_ok());
        assert_eq!(
            check_path_element("pg_temp_1").unwrap_err().message,
            "unacceptable extension schema name \"pg_temp_1\""
        );
    }
}
