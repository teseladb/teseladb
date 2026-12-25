//! Translated from the functions over arrays of utils/misc/guc.c, from `ApplySetting` of catalog/pg_db_role_setting.c and
//! from `process_settings` of utils/init/postinit.c of the reference (see NOTICE): the variables kept in the catalogs.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_db_role_setting, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::{VariableSetKind, VariableSetStmt};

use super::state::{self, Action, Change, begin_level, end_level, set};
use super::table::{Context, Source, flag};
use super::{check, show, statement, value};

/// The operations for the crates that keep variables.
pub(super) const SETTINGS: Settings = Settings {
    value,
    add,
    remove,
    reset,
    enter,
    leave: |s, nest| end_level(s, true, nest),
    undo: |s, nest| end_level(s, false, nest),
};

/// The value of a `SET` that is kept.
pub(super) fn value(s: &mut Session, command: &VariableSetStmt) -> SqlResult<Option<String>> {
    let name = command.name.as_deref().unwrap_or_default();
    match command.kind {
        VariableSetKind::VarSetValue => statement::flatten(s, name, &command.args),
        VariableSetKind::VarSetCurrent => Ok(Some(show::by_name(s, name)?.1)),
        _ => Ok(None),
    }
}

/// The context of what the role in use sets.
fn context(s: &mut Session) -> SqlResult<Context> {
    let user = s.user;
    Ok(if check::is_superuser(s, user)? { Context::Suset } else { Context::Userset })
}

/// Checks a variable of an array. `false` for one the role cannot set, when that is no error.
fn check_item(s: &mut Session, name: &str, value: Option<&str>, skips: bool) -> SqlResult<bool> {
    // One that no longer exists can always be taken out.
    let resets_custom = value.is_none() && state::is_custom_name(name);
    let found = match state::find(s, name) {
        Some(v) => Some(v),
        None if resets_custom => None,
        None => match state::find_or_make(s, name) {
            Ok(v) => Some(v),
            Err(_) if skips => return Ok(false),
            Err(e) => return Err(e),
        },
    };
    let from = context(s)?;
    let user = s.user;
    let refused = |s: &mut Session| {
        if from == Context::Suset { Ok(()) } else { check::may_set(s, name, user) }
    };
    let Some(v) = found.filter(|v| !v.has(flag::CUSTOM)) else {
        return match refused(s) {
            Err(_) if skips => Ok(false),
            other => other.map(|()| true),
        };
    };
    let may = match v.context {
        Context::Userset => true,
        Context::Suset => refused(s).is_ok(),
        _ => false,
    };
    if !may && skips {
        return Ok(false);
    }
    let action = Action::Set;
    set(s, Change { name, value, context: from, source: Source::Test, action }, false)?;
    Ok(true)
}

/// How the array holds its texts: a session that is in no database yet reads it too, and has no types.
fn layout() -> SqlResult<ElementLayout> {
    ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("a text has no layout"))
}

fn items(array: Option<&Datum>) -> SqlResult<Vec<String>> {
    let Some(array) = array else { return Ok(Vec::new()) };
    let values = Array::from_datum(array, layout()?)?.values;
    values.iter().flatten().map(|v| Ok(v.as_str()?.to_owned())).collect()
}

fn array(items: Vec<String>) -> SqlResult<Option<Datum>> {
    if items.is_empty() {
        return Ok(None);
    }
    let values = items.into_iter().map(|i| Some(Datum::text(i))).collect();
    Array::vector(pg_type::TEXTOID, values).to_datum(layout()?).map(Some)
}

/// The name of the table for a name a client gave.
fn known_name(s: &mut Session, name: &str) -> String {
    state::find(s, name).map_or_else(|| name.to_owned(), |v| v.name.into_owned())
}

fn is_of(item: &str, name: &str) -> bool {
    item.strip_prefix(name).is_some_and(|rest| rest.starts_with('='))
}

fn add(s: &mut Session, old: Option<&Datum>, name: &str, value: &str) -> SqlResult<Datum> {
    check_item(s, name, Some(value), false)?;
    let name = known_name(s, name);
    let mut items = items(old)?;
    let new = format!("{name}={value}");
    match items.iter_mut().find(|i| is_of(i, &name)) {
        Some(item) => *item = new,
        None => items.push(new),
    }
    array(items)?.ok_or_else(|| SqlError::internal("a setting was lost"))
}

fn remove(s: &mut Session, old: Option<&Datum>, name: &str) -> SqlResult<Option<Datum>> {
    check_item(s, name, None, false)?;
    let name = known_name(s, name);
    let mut items = items(old)?;
    items.retain(|i| !is_of(i, &name));
    array(items)
}

fn reset(s: &mut Session, old: Option<&Datum>) -> SqlResult<Option<Datum>> {
    if context(s)? == Context::Suset {
        return Ok(None);
    }
    let mut left = Vec::new();
    for item in items(old)? {
        let name = item.split('=').next().unwrap_or_default();
        if !check_item(s, name, None, true)? {
            left.push(item);
        }
    }
    array(left)
}

/// The names and the values of an array.
fn pairs(s: &mut Session, array: &Datum) -> SqlResult<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    for item in items(Some(array))? {
        match item.split_once('=') {
            Some((name, value)) => pairs.push((name.replace('-', "_"), value.to_owned())),
            None => {
                let message = format!("could not parse setting for parameter \"{item}\"");
                s.notice(SqlError::message(Severity::Warning, states::SYNTAX_ERROR, message));
            }
        }
    }
    Ok(pairs)
}

fn enter(s: &mut Session, settings: &Datum) -> SqlResult<usize> {
    let pairs = pairs(s, settings)?;
    let nest = begin_level(s);
    for (name, value) in &pairs {
        let (value, context) = (Some(&**value), context(s)?);
        let (source, action) = (Source::Session, Action::Save);
        set(s, Change { name, value, context, source, action }, true)?;
    }
    Ok(nest)
}

/// Sets a variable that nobody asked for now: what is wrong with it is a notice of some severity.
pub(super) fn set_or_tell(s: &mut Session, change: Change<'_>, severity: Severity) {
    if let Err(e) = set(s, change, true) {
        s.notice(SqlError { severity, ..e });
    }
}

/// The value that a variable has for the database of the session, whoever its role is: that of `ALTER DATABASE … SET`, or
/// that of `ALTER ROLE ALL SET`. It is read again each time, unlike those the session started with.
pub(crate) fn of_database(s: &mut Session, name: &str) -> SqlResult<Option<String>> {
    let database = s.database;
    of_another(s, database, name)
}

/// The same for any database.
pub(crate) fn of_another(s: &mut Session, database: Oid, name: &str) -> SqlResult<Option<String>> {
    let v = state::find(s, name).ok_or_else(|| state::unknown(name))?;
    for database in [database, Oid::INVALID] {
        let filter = [
            (pg_db_role_setting::SETDATABASE, database.into()),
            (pg_db_role_setting::SETROLE, Oid::INVALID.into()),
        ];
        let rows =
            s.catalog().known(s, pg_db_role_setting::DB_ROLE_SETTING_RELATION_ID, &filter)?;
        for row in rows.iter() {
            let Some(settings) = row.get(pg_db_role_setting::SETCONFIG) else { continue };
            let found = pairs(s, settings)?.into_iter().find(|(n, _)| n.eq_ignore_ascii_case(name));
            if let Some((_, value)) = found {
                return value::parse(&v, &value).map(|value| Some(value.to_string()));
            }
        }
    }
    Ok(value::boot(&v).map(|value| value.to_string()))
}

/// Sets the variables `ALTER ROLE … SET` and `ALTER DATABASE … SET` left for a session that starts.
pub fn apply(s: &mut Session) -> SqlResult<()> {
    let (database, role, any) = (s.database, s.session_user, Oid::INVALID);
    // The closest ones go first: the others do not change what they set.
    let kinds = [
        (database, role, Source::DatabaseUser),
        (any, role, Source::User),
        (database, any, Source::Database),
        (any, any, Source::Global),
    ];
    for (database, role, source) in kinds {
        let filter = [
            (pg_db_role_setting::SETDATABASE, database.into()),
            (pg_db_role_setting::SETROLE, role.into()),
        ];
        let rows =
            s.catalog().known(s, pg_db_role_setting::DB_ROLE_SETTING_RELATION_ID, &filter)?;
        for row in rows.iter() {
            let Some(settings) = row.get(pg_db_role_setting::SETCONFIG) else { continue };
            for (name, value) in pairs(s, settings)? {
                let (value, context, action) = (Some(&*value), Context::Suset, Action::Set);
                let change = Change { name: &name, value, context, source, action };
                set_or_tell(s, change, Severity::Warning);
            }
        }
    }
    Ok(())
}
