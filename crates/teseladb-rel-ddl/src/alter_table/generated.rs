//! Translated from `ATExecSetExpression` and `ATExecDropExpression` of commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::dependency::{Deletion, delete_records};
use teseladb_rel_catalog::forms::{Form, PgAttrdef, PgAttribute};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_attribute::{
    self, ATTRIBUTE_GENERATED_STORED, ATTRIBUTE_GENERATED_VIRTUAL,
};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::AlterTableCmd;

use super::expressions::{column_default, ready};
use super::settings::is_published;
use super::{NewValue, Work, malformed, named, not_now, notice, reason, rebuild, user_column};
use crate::rows::{forms, save};
use crate::table::{
    NewDefault, NewRules, add_rules, default_of, remove_default, remove_statistics,
};

/// Forgets the values that the rows that came before a column have, as they are written again: `RelationClearMissing`.
pub(crate) fn clear_missing(s: &mut Session, table: Oid) -> SqlResult<()> {
    for mut column in forms::<PgAttribute>(s, &[(pg_attribute::ATTRELID, table.into())])? {
        if column.atthasmissing {
            column.atthasmissing = false;
            column.attmissingval = None;
            save(s, &column)?;
        }
    }
    increment(s)
}

/// Takes out the expression of a column, which nothing keeps from going.
fn drop_expression(s: &mut Session, table: Oid, number: i16) -> SqlResult<()> {
    let expression = default_of(s, table, number)?.ok_or_else(|| {
        SqlError::internal(format!(
            "could not find attrdef tuple for relation {table} attnum {number}"
        ))
    })?;
    delete_records(s, PgAttrdef::CATALOG, expression, false)?;
    increment(s)?;
    remove_default(s, table, number, Deletion::default(), false)
}

fn not_generated(name: &str, of: &Relation) -> String {
    format!("column \"{name}\" of relation \"{}\" is not a generated column", of.name)
}

/// `ALTER COLUMN … SET EXPRESSION`.
pub(super) fn change(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let name = named(step)?;
    let column = user_column(s, of, name)?;
    let number = column.attnum;
    match column.attgenerated {
        0 => return Err(not_now(not_generated(name, of))),
        ATTRIBUTE_GENERATED_VIRTUAL => {
            work.tables[at].verify_not_null |= column.attnotnull;
            if is_published(s, of.oid)? {
                return Err(SqlError::unsupported(
                    "ALTER TABLE / SET EXPRESSION is not supported for virtual generated columns \
                     in tables that are part of a publication",
                )
                .detail(format!(
                    "Column \"{name}\" of relation \"{}\" is a virtual generated column.",
                    of.name
                )));
            }
        }
        _ => {}
    }
    let kept = column.attgenerated == ATTRIBUTE_GENERATED_STORED;
    if kept {
        clear_missing(s, of.oid)?;
    }
    rebuild::remember_dependents(s, work, at, step.subtype, of, number, name)?;
    rebuild::remember_whole_row(s, work, at, of)?;
    drop_expression(s, of.oid, number)?;
    let raw = step.def.clone().ok_or_else(|| malformed(step.subtype))?;
    let default = NewDefault { column: number, raw, generated: true };
    let rules = NewRules {
        defaults: &[default],
        constraints: &[],
        merge: false,
        local: true,
        internal: false,
        text: "",
    };
    add_rules(s, of.oid, rules)?;
    increment(s)?;
    if kept {
        let expr = column_default(s, of.oid, number)?;
        let expr =
            expr.ok_or_else(|| SqlError::internal("a generated column has no expression"))?;
        let expr = ready(s, expr, of.oid)?;
        work.tables[at].values.push(NewValue { column: number, expr, generated: true });
        work.tables[at].rewrite |= reason::DEFAULT_VALUE;
    }
    remove_statistics(s, of.oid, Some(number))?;
    Ok(ObjectAddress::column(of.oid, number))
}

/// `ALTER COLUMN … DROP EXPRESSION`: the values stay, as those of any column.
pub(super) fn remove(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let name = named(step)?;
    let mut column = user_column(s, of, name)?;
    match column.attgenerated {
        ATTRIBUTE_GENERATED_VIRTUAL => {
            return Err(SqlError::unsupported(
                "ALTER TABLE / DROP EXPRESSION is not supported for virtual generated columns",
            )
            .detail(format!(
                "Column \"{name}\" of relation \"{}\" is a virtual generated column.",
                of.name
            )));
        }
        0 if step.missing_ok => {
            notice(s, format!("{}, skipping", not_generated(name, of)));
            return Ok(ObjectAddress::default());
        }
        0 => return Err(not_now(not_generated(name, of))),
        _ => {}
    }
    column.attgenerated = 0;
    save(s, &column)?;
    drop_expression(s, of.oid, column.attnum)?;
    Ok(ObjectAddress::column(of.oid, column.attnum))
}
