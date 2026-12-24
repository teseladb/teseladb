//! Translated from utils/misc/guc_funcs.c of the reference (see NOTICE): `SHOW`.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{
    Attribute, Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, functions, states,
};
use teseladb_rel_nodes::pipeline::Dest;

use super::table::{self, Kind, Variable, flag};
use super::{check, state, units, value};

/// The role whose members see every variable, by its name.
const READS_ALL: &str = "pg_read_all_settings";
/// The identifier of that role.
const READS_ALL_OID: Oid = Oid(3374);

/// The value of a variable for a person; with units if the variable has one and they are asked for.
pub(super) fn shown(s: &mut Session, v: &Variable, with_units: bool) -> String {
    match &*v.name {
        "seed" => return "unavailable".to_owned(),
        "transaction_isolation" if s.txn().depth(s) > 0 => {
            return match s.txn().isolation(s) {
                Isolation::Serializable => "serializable",
                Isolation::RepeatableRead => "repeatable read",
                Isolation::ReadCommitted => "read committed",
                Isolation::ReadUncommitted => "read uncommitted",
            }
            .to_owned();
        }
        "transaction_read_only" if s.txn().depth(s) > 0 => {
            return value::on_off(s.txn().read_only(s)).to_owned();
        }
        "transaction_deferrable" if s.txn().depth(s) > 0 => {
            return value::on_off(s.txn().deferrable(s)).to_owned();
        }
        "is_superuser" => {
            let user = s.user;
            return value::on_off(check::is_superuser(s, user).unwrap_or_default()).to_owned();
        }
        "role" if s.user == s.session_user => return "none".to_owned(),
        _ => {}
    }
    let Some(text) = state::current(s, v).value else { return String::new() };
    let unit = v.unit.filter(|_| with_units);
    match v.kind {
        Kind::Int(..)
            if matches!(
                &*v.name,
                "log_file_mode" | "unix_socket_permissions" | "data_directory_mode"
            ) =>
        {
            format!("{:04o}", text.parse::<i32>().unwrap_or_default())
        }
        Kind::Int(..) => {
            text.parse().map_or_else(|_| text.to_string(), |n| units::show_int(n, unit))
        }
        Kind::Real(..) => {
            text.parse().map_or_else(|_| text.to_string(), |n| units::show_real(n, unit))
        }
        _ => text.to_string(),
    }
}

/// Whether the role in use sees the value of a variable.
pub(super) fn is_visible(s: &mut Session, v: &Variable) -> SqlResult<bool> {
    if !v.has(flag::SUPERUSER_ONLY) {
        return Ok(true);
    }
    let args = [Some(s.user.into()), Some(READS_ALL_OID.into()), Some(Datum::text("USAGE"))];
    let has = s.call(functions::F_PG_HAS_ROLE_OID_OID_TEXT, Oid::INVALID, &args)?;
    Ok(has.map(|v| v.as_bool()).transpose()? == Some(true))
}

/// A variable by its name and its value; an error if there is none or the role does not see it.
pub fn by_name(s: &mut Session, name: &str) -> SqlResult<(String, String)> {
    let v = state::find(s, name).ok_or_else(|| state::unknown(name))?;
    if !is_visible(s, &v)? {
        let message = format!("permission denied to examine \"{name}\"");
        let detail = format!(
            "Only roles with privileges of the \"{READS_ALL}\" role may examine this parameter."
        );
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message).detail(detail));
    }
    let text = shown(s, &v, true);
    Ok((v.name.into_owned(), text))
}

fn is_all(name: Option<&str>) -> bool {
    name.is_none_or(|n| n.eq_ignore_ascii_case("all"))
}

fn text_columns(names: &[&str]) -> Rc<TupleDesc> {
    let column = |name: &&str| Attribute::new(*name, pg_type::TEXTOID, -1, Oid::INVALID);
    Rc::new(TupleDesc::new(names.iter().map(column).collect()))
}

/// The columns `SHOW` gives.
pub fn show_desc(s: &mut Session, name: Option<&str>) -> SqlResult<Option<Rc<TupleDesc>>> {
    Ok(Some(match name {
        Some(name) if !is_all(Some(name)) => text_columns(&[&by_name(s, name)?.0]),
        _ => text_columns(&["name", "setting", "description"]),
    }))
}

/// The variables that change the plans, with their values, when they are not as they are at first and the role in use sees
/// them (`get_explain_guc_options`).
pub fn show_of_plans(s: &mut Session) -> SqlResult<Vec<(String, Option<String>)>> {
    let mut all = Vec::new();
    for v in &state::of_plans(s) {
        if is_visible(s, v)? {
            all.push((v.name.to_string(), Some(shown(s, v, true))));
        }
    }
    Ok(all)
}

/// `SHOW`.
pub fn show(s: &mut Session, name: Option<&str>, dest: &mut dyn Dest) -> SqlResult<()> {
    if let Some(name) = name.filter(|n| !is_all(Some(n))) {
        let (name, text) = by_name(s, name)?;
        dest.start(s, &text_columns(&[&name]))?;
        dest.row(s, &Row(vec![Some(Datum::text(&text))]))?;
        return Ok(());
    }
    dest.start(s, &text_columns(&["name", "setting", "description"]))?;
    for v in &state::shown_in_lists(s) {
        if !is_visible(s, v)? {
            continue;
        }
        let texts = [v.name.to_string(), shown(s, v, true), table::text(v.short).into_owned()];
        if !dest.row(s, &Row(texts.iter().map(|t| Some(Datum::text(t))).collect()))? {
            break;
        }
    }
    Ok(())
}
