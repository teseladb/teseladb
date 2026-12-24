//! Translated from pg_get_constraintdef_worker of utils/adt/ruleutils.c of the reference (see NOTICE).

use teseladb_rel_catalog::forms::{Form, PgConstraint, PgIndex};
use teseladb_rel_catalog::lsyscache::{get_attname, get_namespace_name_or_temp, get_type};
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::ids::pg_constraint as c;
use teseladb_rel_core::quote::{quote_identifier, quote_qualified_identifier};
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};
use teseladb_rel_nodes::{
    FKCONSTR_ACTION_CASCADE, FKCONSTR_ACTION_NOACTION, FKCONSTR_ACTION_RESTRICT,
    FKCONSTR_ACTION_SETDEFAULT, FKCONSTR_ACTION_SETNULL, FKCONSTR_MATCH_FULL,
    FKCONSTR_MATCH_PARTIAL, FKCONSTR_MATCH_SIMPLE,
};

use super::expression_text;
use super::index::{IndexParts, index, relation_options, tablespace};
use super::objects::{missing, plain_relation_name, qualified_relation_name, relation_name};
use super::writer::{PrettyFlags, internal};
use crate::analyze::utility::like::read_tree;

/// `decompile_column_index_array`: some columns; with `period` the last one is a period.
fn columns(s: &mut Session, table: Oid, numbers: &[i16], period: bool) -> SqlResult<String> {
    let mut out = String::new();
    for (place, number) in numbers.iter().enumerate() {
        let name = get_attname(s, table, *number, false)?.unwrap_or_default();
        out.push_str(if place > 0 { ", " } else { "" });
        let is_period = period && place > 0 && place + 1 == numbers.len();
        out.push_str(if is_period { "PERIOD " } else { "" });
        out.push_str(&quote_identifier(s, &name));
    }
    Ok(out)
}

/// What happens with a row when the one it points to changes.
fn action(what: &str, kind: u8) -> SqlResult<Option<&'static str>> {
    Ok(match kind {
        FKCONSTR_ACTION_NOACTION => None,
        FKCONSTR_ACTION_RESTRICT => Some("RESTRICT"),
        FKCONSTR_ACTION_CASCADE => Some("CASCADE"),
        FKCONSTR_ACTION_SETNULL => Some("SET NULL"),
        FKCONSTR_ACTION_SETDEFAULT => Some("SET DEFAULT"),
        other => return internal(format!("unrecognized {what}: {other}")),
    })
}

fn foreign_key(s: &mut Session, form: &PgConstraint) -> SqlResult<String> {
    let own = form.conkey.as_deref().unwrap_or_default();
    let other = form.confkey.as_deref().unwrap_or_default();
    let own = columns(s, form.conrelid, own, form.conperiod)?;
    let table = plain_relation_name(s, form.confrelid)?;
    let other = columns(s, form.confrelid, other, form.conperiod)?;
    let mut out = format!("FOREIGN KEY ({own}) REFERENCES {table}({other})");
    out.push_str(match form.confmatchtype {
        FKCONSTR_MATCH_FULL => " MATCH FULL",
        FKCONSTR_MATCH_PARTIAL => " MATCH PARTIAL",
        FKCONSTR_MATCH_SIMPLE => "",
        kind => return internal(format!("unrecognized confmatchtype: {kind}")),
    });
    if let Some(action) = action("confupdtype", form.confupdtype)? {
        out.push_str(&format!(" ON UPDATE {action}"));
    }
    if let Some(action) = action("confdeltype", form.confdeltype)? {
        out.push_str(&format!(" ON DELETE {action}"));
    }
    if let Some(set) = &form.confdelsetcols {
        out.push_str(&format!(" ({})", columns(s, form.conrelid, set, false)?));
    }
    Ok(out)
}

fn unique(s: &mut Session, form: &PgConstraint, command: bool) -> SqlResult<String> {
    let index = s.lookup(CacheId::Indexrelid, &[form.conindid.into()])?;
    let index = PgIndex::of(&*index.ok_or_else(|| missing("index", form.conindid))?)?;
    let is_unique = form.contype == c::CONSTRAINT_UNIQUE;
    let mut out = String::from(if is_unique { "UNIQUE " } else { "PRIMARY KEY " });
    out.push_str(if is_unique && index.indnullsnotdistinct { "NULLS NOT DISTINCT " } else { "" });
    let keys = form.conkey.as_deref().unwrap_or_default();
    let period = if form.conperiod { " WITHOUT OVERLAPS" } else { "" };
    out.push_str(&format!("({}{period})", columns(s, form.conrelid, keys, false)?));
    if let Some(more @ [_, ..]) = index.indkey.0.get(keys.len()..) {
        out.push_str(&format!(" INCLUDE ({})", columns(s, form.conrelid, more, false)?));
    }
    if command && form.conindid.is_valid() {
        if let Some(options) = relation_options(s, form.conindid)? {
            out.push_str(&format!(" WITH ({options})"));
        }
        if let Some(name) = tablespace(s, form.conindid)? {
            out.push_str(&format!(" USING INDEX TABLESPACE {name}"));
        }
    }
    Ok(out)
}

/// The command up to what the constraint is.
fn start(s: &mut Session, form: &PgConstraint) -> SqlResult<String> {
    let name = quote_identifier(s, &form.conname);
    if form.conrelid.is_valid() {
        let table = qualified_relation_name(s, form.conrelid)?;
        return Ok(format!("ALTER TABLE {table} ADD CONSTRAINT {name} "));
    }
    let of = get_type(s, form.contypid)?;
    let schema = get_namespace_name_or_temp(s, of.typnamespace)?;
    let schema = schema.ok_or_else(|| missing("namespace", of.typnamespace))?;
    let domain = quote_qualified_identifier(s, Some(&schema), &of.typname);
    Ok(format!("ALTER DOMAIN {domain} ADD CONSTRAINT {name} "))
}

/// What a constraint says, or nothing if there is no such constraint; with `command` the whole command that makes it.
pub(super) fn constraint(
    s: &mut Session,
    oid: Oid,
    command: bool,
    flags: PrettyFlags,
) -> SqlResult<Option<String>> {
    let Some(row) = object_row(s, c::CONSTRAINT_RELATION_ID, oid)? else { return Ok(None) };
    let form = PgConstraint::of(&row)?;
    let mut out = if command { start(s, &form)? } else { String::new() };
    let no_inherit = if form.connoinherit { " NO INHERIT" } else { "" };
    match form.contype {
        c::CONSTRAINT_FOREIGN => out.push_str(&foreign_key(s, &form)?),
        c::CONSTRAINT_PRIMARY | c::CONSTRAINT_UNIQUE => out.push_str(&unique(s, &form, command)?),
        c::CONSTRAINT_CHECK => {
            let condition = read_tree(form.conbin.as_deref().unwrap_or_default())?;
            let name = match form.conrelid.is_valid() {
                true => Some(relation_name(s, form.conrelid)?),
                false => None,
            };
            let table = name.as_deref().map(|name| (form.conrelid, name));
            let text = expression_text(s, &condition, table, false, false, flags)?;
            out.push_str(&format!("CHECK ({text}){no_inherit}"));
        }
        c::CONSTRAINT_NOTNULL if form.conrelid.is_valid() => {
            let Some([column]) = form.conkey.as_deref() else {
                return internal("conkey is not a 1-D smallint array");
            };
            let name = columns(s, form.conrelid, &[*column], false)?;
            out.push_str(&format!("NOT NULL {name}{no_inherit}"));
        }
        c::CONSTRAINT_NOTNULL => out.push_str("NOT NULL"),
        c::CONSTRAINT_TRIGGER => out.push_str("TRIGGER"),
        c::CONSTRAINT_EXCLUSION => {
            let operators = form.conexclop.as_deref().unwrap_or_default();
            let parts = IndexParts { exclusion: Some(operators), flags, ..IndexParts::default() };
            let text = index(s, form.conindid, parts)?;
            out.push_str(&text.ok_or_else(|| missing("index", form.conindid))?);
        }
        other => {
            let kind = char::from(other);
            return internal(format!("invalid constraint type \"{kind}\""));
        }
    }
    out.push_str(if form.condeferrable { " DEFERRABLE" } else { "" });
    out.push_str(if form.condeferred { " INITIALLY DEFERRED" } else { "" });
    out.push_str(match (form.conenforced, form.convalidated) {
        (false, _) => " NOT ENFORCED",
        (true, false) => " NOT VALID",
        (true, true) => "",
    });
    Ok(Some(out))
}
