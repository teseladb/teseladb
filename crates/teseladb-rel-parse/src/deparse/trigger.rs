//! Translated from pg_get_triggerdef_worker of utils/adt/ruleutils.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_catalog::lsyscache::get_attname;
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::ids::pg_trigger as t;
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};

use super::constant::literal;
use super::objects::{CalledFunction, function_name, plain_relation_name, qualified_relation_name};
use super::prepared;
use super::space::{Space, table_entry};
use super::writer::{INDENT_STD, PrettyFlags, Writer, internal};
use crate::analyze::utility::like::read_tree;

/// The command that makes a trigger, or nothing if there is no such trigger.
pub(super) fn trigger(s: &mut Session, oid: Oid, pretty: bool) -> SqlResult<Option<String>> {
    let Some(row) = object_row(s, t::TRIGGER_RELATION_ID, oid)? else { return Ok(None) };
    let form = PgTrigger::of(&row)?;
    let is_constraint = form.tgconstraint.is_valid();
    let name = quote_identifier(s, &form.tgname);
    let kind = if is_constraint { "CONSTRAINT " } else { "" };
    let mut out = format!("CREATE {kind}TRIGGER {name} ");
    let has = |bit: i32| i32::from(form.tgtype) & bit != 0;
    out.push_str(match (has(t::TRIGGER_TYPE_BEFORE), has(t::TRIGGER_TYPE_INSTEAD)) {
        (true, false) => "BEFORE",
        (false, false) => "AFTER",
        (false, true) => "INSTEAD OF",
        _ => return internal(format!("unexpected tgtype value: {}", form.tgtype)),
    });
    let mut separator = " ";
    for (bit, event) in [
        (t::TRIGGER_TYPE_INSERT, "INSERT"),
        (t::TRIGGER_TYPE_DELETE, "DELETE"),
        (t::TRIGGER_TYPE_UPDATE, "UPDATE"),
        (t::TRIGGER_TYPE_TRUNCATE, "TRUNCATE"),
    ] {
        if !has(bit) {
            continue;
        }
        out.push_str(separator);
        out.push_str(event);
        separator = " OR ";
        if bit == t::TRIGGER_TYPE_UPDATE {
            let mut separator = " OF ";
            for number in &form.tgattr.0 {
                let column = get_attname(s, form.tgrelid, *number, false)?.unwrap_or_default();
                out.push_str(separator);
                out.push_str(&quote_identifier(s, &column));
                separator = ", ";
            }
        }
    }
    let table = match pretty {
        true => plain_relation_name(s, form.tgrelid)?,
        false => qualified_relation_name(s, form.tgrelid)?,
    };
    out.push_str(&format!(" ON {table} "));
    if is_constraint {
        if form.tgconstrrelid.is_valid() {
            let other = plain_relation_name(s, form.tgconstrrelid)?;
            out.push_str(&format!("FROM {other} "));
        }
        out.push_str(if form.tgdeferrable { "" } else { "NOT " });
        out.push_str("DEFERRABLE INITIALLY ");
        out.push_str(if form.tginitdeferred { "DEFERRED " } else { "IMMEDIATE " });
    }
    if form.tgoldtable.is_some() || form.tgnewtable.is_some() {
        out.push_str("REFERENCING ");
    }
    for (which, table) in [("OLD", &form.tgoldtable), ("NEW", &form.tgnewtable)] {
        if let Some(table) = table {
            out.push_str(&format!("{which} TABLE AS {} ", quote_identifier(s, table)));
        }
    }
    let each = if has(t::TRIGGER_TYPE_ROW) { "ROW" } else { "STATEMENT" };
    out.push_str(&format!("FOR EACH {each} "));
    if let Some(condition) = &form.tgqual {
        let condition = condition_text(s, condition, form.tgrelid, pretty)?;
        out.push_str(&format!("WHEN ({condition}) "));
    }
    let function = function_name(s, CalledFunction::of(form.tgfoid))?;
    out.push_str(&format!("EXECUTE FUNCTION {function}("));
    if form.tgnargs > 0 {
        let Some(args) = &form.tgargs else {
            return internal(format!("tgargs is null for trigger {oid}"));
        };
        out.push_str(&arguments(args, form.tgnargs as usize)?);
    }
    out.push(')');
    Ok(Some(out))
}

/// The arguments of a trigger, each one with a zero after it.
fn arguments(args: &Datum, count: usize) -> SqlResult<String> {
    let args = args.as_bytes()?.split(|b| *b == 0).take(count);
    let args = args.map(|arg| literal(&String::from_utf8_lossy(arg)));
    Ok(args.collect::<Vec<_>>().join(", "))
}

fn condition_text(s: &mut Session, text: &str, table: Oid, pretty: bool) -> SqlResult<String> {
    let condition = prepared(s, &read_tree(text)?)?;
    let rtable = [table_entry("old", table), table_entry("new", table)];
    let space = Space::of_tables(s, &rtable)?;
    let mut writer = Writer::new(s, vec![Rc::new(space)]);
    writer.at.prefix = true;
    writer.at.flags = PrettyFlags::asked(pretty);
    writer.at.indent = INDENT_STD;
    writer.expr(&condition, false)?;
    Ok(writer.out)
}
