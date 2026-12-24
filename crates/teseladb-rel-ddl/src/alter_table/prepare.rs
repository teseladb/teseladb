//! Translated from `ATPrepCmd` of commands/tablecmds.c of the reference (see NOTICE): which tables a step reaches, and when
//! it goes.

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgClass, PgConstraint};
use teseladb_rel_catalog::inherit::{all_inheritors, children, has_pending_detach, has_subclass};
use teseladb_rel_catalog::lsyscache::get_rel_persistence;
use teseladb_rel_core::ids::{pg_class::*, pg_constraint};
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::AlterTableType::*;
use teseladb_rel_nodes::{AlterTableCmd, AlterTableType};

use super::settings::has_publication;
use super::typed::typed_tables;
use super::{
    Pass, Work, check_free, column_named, execute, invalid_table, named, no_column, not_now,
    open_free, permit, reason, wrong_kind,
};
use crate::rows::{class, forms};
use crate::table::access_method;
use crate::tablespace;

const TABLES: [u8; 2] = [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE];
const WITH_FOREIGN: [u8; 3] = [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_FOREIGN_TABLE];
const WITH_ROW_TYPE: [u8; 4] =
    [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_COMPOSITE_TYPE, RELKIND_FOREIGN_TABLE];
const WITH_VIEW: [u8; 4] =
    [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_VIEW, RELKIND_FOREIGN_TABLE];
const WITH_MATVIEW: [u8; 3] = [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_MATVIEW];
const WITH_MATVIEW_AND_FOREIGN: [u8; 4] =
    [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_MATVIEW, RELKIND_FOREIGN_TABLE];

/// The kinds of relation a step is for.
fn kinds(step: AlterTableType) -> &'static [u8] {
    match step {
        AtAddColumn | AtDropColumn | AtAlterColumnType => &WITH_ROW_TYPE,
        AtAddColumnToView => &[RELKIND_VIEW],
        AtColumnDefault | AtAddIdentity | AtSetIdentity | AtDropIdentity => &WITH_VIEW,
        AtSetStatistics => &[
            RELKIND_RELATION,
            RELKIND_PARTITIONED_TABLE,
            RELKIND_MATVIEW,
            RELKIND_INDEX,
            RELKIND_PARTITIONED_INDEX,
            RELKIND_FOREIGN_TABLE,
        ],
        AtSetOptions | AtResetOptions | AtSetStorage => &WITH_MATVIEW_AND_FOREIGN,
        AtSetCompression | AtSetAccessMethod | AtReplicaIdentity => &WITH_MATVIEW,
        AtAlterColumnGenericOptions | AtGenericOptions => &[RELKIND_FOREIGN_TABLE],
        AtClusterOn | AtDropCluster => &[RELKIND_RELATION, RELKIND_MATVIEW],
        AtSetLogged | AtSetUnLogged => &[RELKIND_RELATION, RELKIND_SEQUENCE],
        AtSetTableSpace => &[
            RELKIND_RELATION,
            RELKIND_PARTITIONED_TABLE,
            RELKIND_MATVIEW,
            RELKIND_INDEX,
            RELKIND_PARTITIONED_INDEX,
        ],
        AtSetRelOptions | AtResetRelOptions | AtReplaceRelOptions => &[
            RELKIND_RELATION,
            RELKIND_PARTITIONED_TABLE,
            RELKIND_VIEW,
            RELKIND_MATVIEW,
            RELKIND_INDEX,
        ],
        AtAddInherit | AtDropInherit => &[RELKIND_RELATION, RELKIND_FOREIGN_TABLE],
        AtAddIndex | AtAddIndexConstraint | AtAlterConstraint | AtEnableRule
        | AtEnableAlwaysRule | AtEnableReplicaRule | AtDisableRule | AtAddOf | AtDropOf
        | AtEnableRowSecurity | AtDisableRowSecurity | AtForceRowSecurity
        | AtNoForceRowSecurity => &TABLES,
        AtAttachPartition => &[RELKIND_PARTITIONED_TABLE, RELKIND_PARTITIONED_INDEX],
        AtDetachPartition | AtDetachPartitionFinalize => &[RELKIND_PARTITIONED_TABLE],
        _ => &WITH_FOREIGN,
    }
}

/// The same step for all the relations that inherit from this one: `ATSimpleRecursion`.
fn go_down(
    s: &mut Session,
    work: &mut Work<'_>,
    relation: &Relation,
    step: &AlterTableCmd,
    recurse: bool,
) -> SqlResult<()> {
    if !recurse || !has_subclass(s, relation.oid)? {
        return Ok(());
    }
    for (child, _) in all_inheritors(s, relation.oid, work.mode)? {
        if child != relation.oid {
            let child = open_free(s, child)?;
            prepare(s, work, &child, step, false, true)?;
        }
    }
    Ok(())
}

/// The same step for the tables made with a type: `ATTypedTableRecursion`.
pub(super) fn go_to_typed(
    s: &mut Session,
    work: &mut Work<'_>,
    relation: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<()> {
    for table in typed_tables(s, relation, step.behavior)? {
        s.txn().lock_table(s, table, work.mode, teseladb_rel_core::services::WaitPolicy::Block)?;
        let table = open_free(s, table)?;
        prepare(s, work, &table, step, true, true)?;
    }
    Ok(())
}

/// A table made with a type has the columns of the type: `ATPrepAddColumn` and `ATPrepDropColumn`.
fn check_typed(
    s: &mut Session,
    work: &mut Work<'_>,
    relation: &Relation,
    step: &AlterTableCmd,
    recursing: bool,
) -> SqlResult<()> {
    if class(s, relation.oid)?.reloftype.is_valid() && !recursing {
        let what = match step.subtype {
            AtDropColumn => "cannot drop column from typed table",
            _ => "cannot add column to typed table",
        };
        return Err(wrong_kind(what));
    }
    if relation.kind == RELKIND_COMPOSITE_TYPE {
        go_to_typed(s, work, relation, step)?;
    }
    Ok(())
}

/// `ATPrepDropExpression`.
fn check_drop_expression(
    s: &mut Session,
    relation: &Relation,
    step: &AlterTableCmd,
    recurse: bool,
) -> SqlResult<()> {
    if !recurse && !children(s, relation.oid, true, 0)?.is_empty() {
        return Err(SqlError::unsupported(
            "ALTER TABLE / DROP EXPRESSION must be applied to child tables too",
        ));
    }
    let name = named(step)?;
    let column = column_named(s, relation.oid, name)?.ok_or_else(|| no_column(name, relation))?;
    if column.attinhcount > 0 {
        return Err(invalid_table("cannot drop generation expression from inherited column"));
    }
    Ok(())
}

/// Fails when a foreign key would go from a table that survives a fall to one that does not.
fn check_persistence(s: &mut Session, relation: &Relation, logged: bool) -> SqlResult<()> {
    let name = &relation.name;
    if !logged && has_publication(s, relation.oid)? {
        let text = format!(
            "cannot change table \"{name}\" to unlogged because it is referenced by a publication"
        );
        return Err(not_now(text)
            .detail("Unlogged relations cannot be published or excluded via an EXCEPT clause.")
            .hint(
                "Drop the table from the publication, or remove it from the publication's EXCEPT \
                 clause, first.",
            ));
    }
    let side = if logged { pg_constraint::CONRELID } else { pg_constraint::CONFRELID };
    for key in forms::<PgConstraint>(s, &[(side, relation.oid.into())])? {
        let other = if logged { key.confrelid } else { key.conrelid };
        if key.contype != pg_constraint::CONSTRAINT_FOREIGN || other == relation.oid {
            continue;
        }
        let permanent = get_rel_persistence(s, other)? == RELPERSISTENCE_PERMANENT;
        if permanent == logged {
            continue;
        }
        let of = s.relation(other)?.name.clone();
        let (to, with) = if logged { ("logged", "unlogged") } else { ("unlogged", "logged") };
        let text = format!(
            "could not change table \"{name}\" to {to} because it references {with} table \"{of}\""
        );
        return Err(invalid_table(text).table(&relation.name).constraint(&key.conname));
    }
    Ok(())
}

/// `ATPrepChangePersistence`.
fn change_persistence(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    relation: &Relation,
    logged: bool,
) -> SqlResult<()> {
    if work.tables[at].persistence.is_some() {
        return Err(SqlError::unsupported("cannot change persistence setting twice"));
    }
    match relation.persistence {
        RELPERSISTENCE_TEMP => {
            let text = format!(
                "cannot change logged status of table \"{}\" because it is temporary",
                relation.name
            );
            return Err(invalid_table(text).table(&relation.name));
        }
        now if (now == RELPERSISTENCE_PERMANENT) == logged => return Ok(()),
        _ => {}
    }
    check_persistence(s, relation, logged)?;
    let table = &mut work.tables[at];
    table.rewrite |= reason::PERSISTENCE;
    table.persistence =
        Some(if logged { RELPERSISTENCE_PERMANENT } else { RELPERSISTENCE_UNLOGGED });
    Ok(())
}

/// `ATPrepSetAccessMethod`.
fn change_method(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    relation: &Relation,
    name: Option<&str>,
) -> SqlResult<()> {
    if work.tables[at].access_method.is_some() {
        let text = "cannot have multiple SET ACCESS METHOD subcommands";
        return Err(SqlError::unsupported(text));
    }
    let default = s.guc.get("default_table_access_method").unwrap_or("heap").to_owned();
    let method = match name {
        Some(name) => access_method(s, name, teseladb_rel_core::ids::pg_am::AMTYPE_TABLE)?.oid,
        None if relation.kind == RELKIND_PARTITIONED_TABLE => Default::default(),
        None => access_method(s, &default, teseladb_rel_core::ids::pg_am::AMTYPE_TABLE)?.oid,
    };
    if class(s, relation.oid)?.relam != method {
        work.tables[at].rewrite |= reason::ACCESS_METHOD;
        work.tables[at].access_method = Some(method);
    }
    Ok(())
}

/// `ATPrepSetTableSpace`.
fn change_tablespace(s: &mut Session, work: &mut Work<'_>, at: usize, name: &str) -> SqlResult<()> {
    let tablespace = tablespace::tablespace_oid(s, name, false)?;
    tablespace::can_create(s, tablespace)?;
    if work.tables[at].tablespace.is_some() {
        let text = "cannot have multiple SET TABLESPACE subcommands";
        return Err(SqlError::new(states::SYNTAX_ERROR, text));
    }
    work.tables[at].tablespace = Some(tablespace);
    Ok(())
}

/// Looks at a step, and puts it in the queue of its table and of those it reaches.
pub(super) fn prepare(
    s: &mut Session,
    work: &mut Work<'_>,
    relation: &Rc<Relation>,
    step: &AlterTableCmd,
    recurse: bool,
    recursing: bool,
) -> SqlResult<()> {
    let at = work.entry(s, relation)?;
    if step.subtype != AtDetachPartitionFinalize
        && PgClass::of(&relation.row)?.relispartition
        && has_pending_detach(s, relation.oid)?
    {
        let text =
            format!("cannot alter partition \"{}\" with an incomplete detach", relation.name);
        return Err(not_now(text).hint(
            "Use ALTER TABLE ... DETACH PARTITION ... FINALIZE to complete the pending detach \
             operation.",
        ));
    }
    let mut step = step.clone();
    let kind = step.subtype;
    if kind != AtChangeOwner {
        permit(s, kind, relation, kinds(kind))?;
    }
    let pass = match kind {
        AtAddColumn | AtAddColumnToView => {
            check_typed(s, work, relation, &step, recursing)?;
            step.recurse |= recurse && kind == AtAddColumn;
            Pass::AddColumn
        }
        AtColumnDefault => {
            go_down(s, work, relation, &step, recurse)?;
            if step.def.is_some() { Pass::AddOtherConstraint } else { Pass::Drop }
        }
        AtCookedColumnDefault => Pass::AddOtherConstraint,
        AtAddIdentity => {
            step.recurse |= recurse;
            Pass::AddOtherConstraint
        }
        AtDropIdentity | AtDropNotNull => {
            step.recurse |= recurse;
            Pass::Drop
        }
        AtSetNotNull => {
            step.recurse |= recurse;
            Pass::ColumnAttributes
        }
        AtSetExpression => {
            go_down(s, work, relation, &step, recurse)?;
            Pass::SetExpression
        }
        AtDropExpression => {
            go_down(s, work, relation, &step, recurse)?;
            if !recursing {
                check_drop_expression(s, relation, &step, recurse)?;
            }
            Pass::Drop
        }
        AtSetStatistics | AtSetStorage => {
            go_down(s, work, relation, &step, recurse)?;
            Pass::Other
        }
        AtDropColumn => {
            check_typed(s, work, relation, &step, recursing)?;
            step.recurse |= recurse;
            Pass::Drop
        }
        AtAddIndex => Pass::AddIndex,
        AtAddConstraint => {
            if recurse {
                // All are locked now, not in the middle.
                all_inheritors(s, relation.oid, work.mode)?;
                step.recurse = true;
            }
            Pass::AddConstraint
        }
        AtAddIndexConstraint => Pass::AddIndexConstraint,
        AtDropConstraint => {
            if relation.kind == RELKIND_PARTITIONED_TABLE {
                for (part, _) in all_inheritors(s, relation.oid, work.mode)?.into_iter().skip(1) {
                    let part = s.relation(part)?;
                    check_free(s, &part)?;
                }
            }
            step.recurse |= recurse;
            Pass::Drop
        }
        AtAlterColumnType => {
            let ready = execute::analyse(s, work, at, step, recurse, None)?;
            step = ready.ok_or_else(|| super::malformed(kind))?;
            super::alter_type::prepare(s, work, at, relation, &step, recurse, recursing)?;
            Pass::AlterType
        }
        AtSetLogged | AtSetUnLogged => {
            change_persistence(s, work, at, relation, kind == AtSetLogged)?;
            Pass::Other
        }
        AtDropOids => Pass::Drop,
        AtSetAccessMethod => {
            change_method(s, work, at, relation, step.name.as_deref())?;
            Pass::Other
        }
        AtSetTableSpace => {
            change_tablespace(s, work, at, named(&step)?)?;
            Pass::Other
        }
        AtAddInherit | AtDropInherit => {
            teseladb_rel_lang::inheritance::check_can_change(relation)?;
            Pass::Other
        }
        AtSetIdentity | AtAlterConstraint | AtValidateConstraint | AtEnableTrig
        | AtEnableAlwaysTrig | AtEnableReplicaTrig | AtEnableTrigAll | AtEnableTrigUser
        | AtDisableTrig | AtDisableTrigAll | AtDisableTrigUser => {
            step.recurse |= recurse;
            Pass::Other
        }
        AtReAddIndex
        | AtReAddConstraint
        | AtReAddDomainConstraint
        | AtReAddComment
        | AtReAddStatistics => {
            let text = format!("unrecognized alter table type: {}", kind as i32);
            return Err(SqlError::internal(text));
        }
        _ => Pass::Other,
    };
    work.tables[at].passes[pass as usize].push(step);
    Ok(())
}
