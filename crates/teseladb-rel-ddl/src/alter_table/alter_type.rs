//! Translated from `ATPrepAlterColumnType` and `ATExecAlterColumnType` of commands/tablecmds.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::acl::{AclResult, denied_type, object_check};
use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, delete_records, record, remove, rows_of,
};
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::{Form, PgAttrdef, PgAttribute, PgClass, PgType};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::{all_inheritors, children};
use teseladb_rel_catalog::lsyscache::{format_type_be, format_type_extended};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions::{F_TIMESTAMP_TIMESTAMPTZ, F_TIMESTAMPTZ_TIMESTAMP};
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::{
    self, RELKIND_COMPOSITE_TYPE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::ids::{pg_collation, pg_type};
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::map_by_name;
use teseladb_rel_nodes::{ACL_USAGE, AlterTableCmd, ColumnDef, Node, TypeName};
use teseladb_rel_parse::analyze::build::strip_implicit_coercions;
use teseladb_rel_parse::analyze::collate::assign_expr_collations;
use teseladb_rel_parse::analyze::state::ParseState;
use teseladb_rel_parse::analyze::type_name::{column_def_collation, typename_type};
use teseladb_rel_plan::util::const_fold::domain_has_constraints;
use teseladb_rel_plan::util::manip::map_variable_attnos;

use super::drop_column::in_partition_key;
use super::expressions::{assign_to, column_default, expand, ready, var_of};
use super::generated::clear_missing;
use super::prepare::{go_to_typed, prepare as prepare_step};
use super::typed::{Origin, check_uses};
use super::{
    NewValue, Work, check_free, column_named, invalid_table, malformed, named, no_column, reason,
    rebuild, system_column, wrong_kind,
};
use crate::rows::{column, save};
use crate::table::{
    COLUMN_VERSION, ColumnUse, check_column_type, default_of, has_row_type, has_storage,
    remove_default, remove_statistics, store_default,
};

/// The most dimensions a column says it has.
const MOST_DIMENSIONS: usize = 32767;

fn definition(step: &AlterTableCmd) -> SqlResult<(&ColumnDef, &TypeName)> {
    match &step.def {
        Some(Node::ColumnDef(new)) => match new.type_name.as_deref() {
            Some(name) => Ok((new, name)),
            None => Err(malformed(step.subtype)),
        },
        _ => Err(malformed(step.subtype)),
    }
}

/// The column of the user a step names; the errors point to its definition.
fn column_to_change(
    s: &mut Session,
    text: &str,
    of: &Relation,
    name: &str,
    location: i32,
) -> SqlResult<PgAttribute> {
    let found = column_named(s, of.oid, name)?;
    let found = found.ok_or_else(|| no_column(name, of).at(text, location))?;
    if found.attnum <= 0 {
        return Err(system_column(name).at(text, location));
    }
    Ok(found)
}

/// Whether a zone has never been away from UTC, so that a time with zone and one without are the same number.
fn is_utc(zone: &str) -> bool {
    let zone = zone.strip_prefix("Etc/").unwrap_or(zone).to_ascii_lowercase();
    ["utc", "gmt", "uct", "zulu", "universal", "greenwich", "gmt0", "gmt+0", "gmt-0"]
        .contains(&zone.as_str())
}

/// Whether the values change with the type: `ATColumnChangeRequiresRewrite`.
fn changes_values(s: &mut Session, mut expr: &Node, number: i16) -> SqlResult<bool> {
    loop {
        let inside = match expr {
            Node::Var(v) if v.varattno == number => return Ok(false),
            Node::RelabelType(r) => r.arg.as_ref(),
            Node::CoerceToDomain(d) => {
                if domain_has_constraints(s, d.resulttype)? {
                    return Ok(true);
                }
                d.arg.as_ref()
            }
            Node::FuncExpr(f)
                if matches!(f.funcid, F_TIMESTAMPTZ_TIMESTAMP | F_TIMESTAMP_TIMESTAMPTZ)
                    && s.guc.get("timezone").is_some_and(is_utc) =>
            {
                f.args.first()
            }
            _ => None,
        };
        match inside {
            Some(inside) => expr = inside,
            None => return Ok(true),
        }
    }
}

/// Puts in the queue the value the column gets in each row.
fn queue_value(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Relation,
    old: &PgAttribute,
    using: Option<Node>,
    (type_oid, typmod): (Oid, i32),
) -> SqlResult<()> {
    let name = &old.attname;
    let is_using = using.is_some();
    let expr = using.unwrap_or_else(|| var_of(of, old.attnum).into());
    let Some(mut expr) = assign_to(s, expr, type_oid, typmod)? else {
        let to = format_type_be(s, type_oid)?;
        if is_using {
            let text = format!(
                "result of USING clause for column \"{name}\" cannot be cast automatically to type {to}"
            );
            return Err(SqlError::new(states::DATATYPE_MISMATCH, text)
                .hint("You might need to add an explicit cast."));
        }
        let text = format!("column \"{name}\" cannot be cast automatically to type {to}");
        let error = SqlError::new(states::DATATYPE_MISMATCH, text);
        if old.attgenerated != 0 {
            return Err(error);
        }
        let to = format_type_extended(s, type_oid, Some(typmod), false)?.unwrap_or_default();
        let hint =
            format!("You might need to specify \"USING {}::{to}\".", quote_identifier(s, name));
        return Err(error.hint(hint));
    };
    assign_expr_collations(s, &ParseState::default(), &mut expr)?;
    let expr = expand(s, of, expr)?;
    let expr = ready(s, expr)?;
    if changes_values(s, &expr, old.attnum)? {
        work.tables[at].rewrite |= reason::COLUMN;
    }
    work.tables[at].values.push(NewValue { column: old.attnum, expr, generated: false });
    Ok(())
}

/// Looks at `ALTER COLUMN … TYPE`, with its expression analysed already.
pub(super) fn prepare(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Rc<Relation>,
    step: &AlterTableCmd,
    recurse: bool,
    recursing: bool,
) -> SqlResult<()> {
    let name = named(step)?;
    let (new, type_name) = definition(step)?;
    let text = work.text;
    let here = |error: SqlError| error.at(text, new.location);
    if !recursing && PgClass::of(&of.row)?.reloftype.is_valid() {
        return Err(here(wrong_kind("cannot alter column type of typed table")));
    }
    let old = column_to_change(s, text, of, name, new.location)?;
    if old.attgenerated != 0 && new.cooked_default.is_some() {
        let message = "cannot specify USING when altering type of generated column";
        let error = SqlError::new(states::INVALID_COLUMN_DEFINITION, message);
        return Err(here(error.detail(format!("Column \"{name}\" is a generated column."))));
    }
    if old.attinhcount > 0 && !recursing {
        return Err(here(invalid_table(format!("cannot alter inherited column \"{name}\""))));
    }
    if in_partition_key(s, of.oid, &[old.attnum])?.is_some() {
        return Err(here(invalid_table(format!(
            "cannot alter column \"{name}\" because it is part of the partition key of relation \"{}\"",
            of.name
        ))));
    }
    let (form, typmod) = typename_type(s, type_name, Some(text))?;
    let user = s.user;
    let allowed = object_check(s, PgType::CATALOG, form.oid, user, ACL_USAGE)?;
    if allowed != AclResult::Ok {
        return Err(denied_type(s, allowed, form.oid)?);
    }
    let collation = column_def_collation(s, new, form.oid, Some(text))?;
    let is_virtual = old.attgenerated == ATTRIBUTE_GENERATED_VIRTUAL;
    let row = of.row.oid(pg_class::RELTYPE)?;
    let how = ColumnUse { row, virtual_column: is_virtual, ..ColumnUse::default() };
    check_column_type(s, Some(name), form.oid, collation, how)?;
    if !is_virtual {
        if matches!(of.kind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE) {
            let using = new.cooked_default.clone();
            queue_value(s, work, at, of, &old, using, (form.oid, typmod))?;
        } else if new.cooked_default.is_some() {
            return Err(wrong_kind(format!("\"{}\" is not a table", of.name)));
        }
    }
    if !has_storage(of.kind) || is_virtual {
        // The rows that hold rows of this one are looked at when it is written again, and it is not.
        check_uses(s, row, Origin::Relation(of))?;
    }
    if recurse {
        go_down(s, work, of, step)?;
    } else if !recursing && !children(s, of.oid, true, 0)?.is_empty() {
        return Err(invalid_table(format!(
            "type of inherited column \"{name}\" must be changed in child tables too"
        )));
    }
    if of.kind == RELKIND_COMPOSITE_TYPE {
        go_to_typed(s, work, of, step)?;
    }
    Ok(())
}

fn go_down(
    s: &mut Session,
    work: &mut Work<'_>,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<()> {
    let name = named(step)?;
    for (child, parents) in all_inheritors(s, of.oid, work.mode)? {
        if child == of.oid {
            continue;
        }
        let child = s.relation(child)?;
        check_free(s, &child)?;
        let own = column_named(s, child.oid, name)?.ok_or_else(|| no_column(name, &child))?;
        if i64::from(own.attinhcount) > i64::from(parents) {
            return Err(invalid_table(format!(
                "cannot alter inherited column \"{name}\" of relation \"{}\"",
                child.name
            )));
        }
        let mut step = step.clone();
        if let Some(Node::ColumnDef(new)) = &mut step.def
            && let Some(using) = &mut new.cooked_default
        {
            let map = map_by_name(s, &child.desc, &of.desc, false)?;
            if map_variable_attnos(using, 1, 0, &map, Oid::INVALID)? {
                return Err(SqlError::unsupported("cannot convert whole-row table reference")
                    .detail("USING expression contains a whole-row table reference."));
            }
        }
        prepare_step(s, work, &child, &step, false, true)?;
    }
    Ok(())
}

/// The default of the column in its new type, if it has one.
fn new_default(
    s: &mut Session,
    of: &Relation,
    old: &PgAttribute,
    (type_oid, typmod): (Oid, i32),
) -> SqlResult<Option<Node>> {
    if !old.atthasdef {
        return Ok(None);
    }
    let expr = column_default(s, of.oid, old.attnum)?;
    let expr = expr.ok_or_else(|| SqlError::internal("a column has no default"))?;
    let expr = strip_implicit_coercions(&expr).clone();
    if let Some(expr) = assign_to(s, expr, type_oid, typmod)? {
        return Ok(Some(expr));
    }
    let what = if old.attgenerated != 0 { "generation expression" } else { "default" };
    let to = format_type_be(s, type_oid)?;
    let text =
        format!("{what} for column \"{}\" cannot be cast automatically to type {to}", old.attname);
    Err(SqlError::new(states::DATATYPE_MISMATCH, text))
}

/// Forgets that the column depends on its type and its collation, the only things it depends on.
fn forget_type(s: &mut Session, table: Oid, old: &PgAttribute) -> SqlResult<()> {
    let own = ObjectAddress::column(table, old.attnum);
    let rows = rows_of(s, own)?;
    for row in &rows {
        let on = (row.refclassid, row.refobjid);
        if row.deptype != DependencyType::Normal.letter() {
            let kind = char::from(row.deptype);
            return Err(SqlError::internal(format!("found unexpected dependency type '{kind}'")));
        }
        if on != (PgType::CATALOG, old.atttypid)
            && on != (pg_collation::COLLATION_RELATION_ID, old.attcollation)
        {
            let of = ObjectAddress { catalog: on.0, object: on.1, sub: row.refobjsubid };
            let of = description(s, of, false)?.unwrap_or_default();
            let text = format!("found unexpected dependency for column: {of}");
            return Err(SqlError::internal(text));
        }
    }
    remove(s, &rows)
}

/// Notes in a column, and in those after it, the version of the change.
fn with_version(options: Option<Vec<String>>, version: u64) -> Option<Vec<String>> {
    let mut options = options.unwrap_or_default();
    options.retain(|o| o.split('=').next() != Some(COLUMN_VERSION));
    options.push(format!("{COLUMN_VERSION}={version}"));
    Some(options)
}

/// Changes the type of a column in the catalogs.
pub(super) fn change(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let name = named(step)?;
    let (new, type_name) = definition(step)?;
    if work.tables[at].rewrite != 0 {
        clear_missing(s, of.oid)?;
    }
    let mut form = column_named(s, of.oid, name)?.ok_or_else(|| no_column(name, of))?;
    let number = form.attnum;
    let before = work.tables[at].old_columns.iter().find(|c| c.attnum == number);
    if before.is_none_or(|c| (c.atttypid, c.atttypmod) != (form.atttypid, form.atttypmod)) {
        let text = format!("cannot alter type of column \"{name}\" twice");
        return Err(SqlError::unsupported(text));
    }
    let (to, typmod) = typename_type(s, type_name, None)?;
    let collation = column_def_collation(s, new, to.oid, None)?;
    let default = new_default(s, of, &form, (to.oid, typmod))?;
    rebuild::remember_dependents(s, work, at, step.subtype, of, number, name)?;
    forget_type(s, of.oid, &form)?;
    if let Some(kept) = &form.attmissingval {
        // The rows that lack it are not written again: the value is the same in the new type.
        let layout = s.type_info(form.atttypid)?.layout;
        let values = Array::from_datum(kept, layout)?.values;
        let layout = s.type_info(to.oid)?.layout;
        form.attmissingval = Some(Array::vector(to.oid, values).to_datum(layout)?);
    }
    if type_name.array_bounds.len() > MOST_DIMENSIONS {
        let text = "too many array dimensions";
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, text));
    }
    let versioned = has_row_type(of.kind);
    let version = s.catalog().version(s);
    let options = form.attoptions.take();
    let form = PgAttribute {
        atttypid: to.oid,
        atttypmod: typmod,
        attcollation: collation,
        attndims: type_name.array_bounds.len() as i16,
        attlen: to.typlen,
        attbyval: to.typbyval,
        attalign: to.typalign,
        attstorage: to.typstorage,
        attcompression: 0,
        attoptions: if versioned { with_version(options, version) } else { options },
        ..form
    };
    save(s, &form)?;
    if versioned {
        for later in number + 1..=of.desc.attributes.len() as i16 {
            let mut later = column(s, of.oid, later)?;
            later.attoptions = with_version(later.attoptions.take(), version);
            save(s, &later)?;
        }
    }
    let own = ObjectAddress::column(of.oid, number);
    let on = ObjectAddress::new(pg_type::TYPE_RELATION_ID, to.oid);
    record(s, own, on, DependencyType::Normal)?;
    if collation.is_valid() && collation != pg_collation::DEFAULT_COLLATION_OID {
        let on = ObjectAddress::new(pg_collation::COLLATION_RELATION_ID, collation);
        record(s, own, on, DependencyType::Normal)?;
    }
    remove_statistics(s, of.oid, Some(number))?;
    if let Some(default) = default {
        if form.attgenerated != 0 {
            let kept = default_of(s, of.oid, number)?.ok_or_else(|| {
                SqlError::internal(format!(
                    "could not find attrdef tuple for relation {} attnum {number}",
                    of.oid
                ))
            })?;
            delete_records(s, PgAttrdef::CATALOG, kept, false)?;
        }
        increment(s)?;
        let how = Deletion { internal: true, ..Deletion::default() };
        remove_default(s, of.oid, number, how, true)?;
        store_default(s, of.oid, number, &default)?;
    }
    Ok(own)
}
