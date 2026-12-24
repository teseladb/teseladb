//! Translated from `ATRewriteCatalogs`, `ATParseTransformCmd` and `ATExecCmd` of commands/tablecmds.c of the reference (see
//! NOTICE): the steps, each in its pass.

use std::rc::Rc;

use teseladb_rel_catalog::acl::rolespec_oid;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::ids::pg_class::{RELKIND_PARTITIONED_INDEX, RELKIND_PARTITIONED_TABLE};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_lang::event_trigger::alter_table_change;
use teseladb_rel_lang::trigger_ddl::{Which, enable_disable};
use teseladb_rel_lang::{inheritance, partition, policy};
use teseladb_rel_nodes::AlterTableType::*;
use teseladb_rel_nodes::definitions::Definitions;
use teseladb_rel_nodes::{
    AlterTableCmd, AlterTableStmt, ConstrType, Node, ObjectType, PartitionCmd, RangeVar,
};

use super::constraints::{self, constraint_of};
use super::{
    Pass, Work, add_column, alter_type, column_settings, defaults, drop_column, drop_constraint,
    foreign_keys, generated, identity, indexes, malformed, named, not_null, options, owner,
    rebuild, settings, validate,
};
use crate::utility::run_inner;

/// When the triggers and the rules fire, as `tgenabled` and `ev_enabled` say it.
const ON_ORIGIN: u8 = b'O';
const ALWAYS: u8 = b'A';
const ON_REPLICA: u8 = b'R';
const NEVER: u8 = b'D';

fn pass_of(step: &AlterTableCmd, now: Pass) -> SqlResult<Pass> {
    Ok(match step.subtype {
        AtAddIndex => Pass::AddIndex,
        AtAddIndexConstraint => Pass::AddIndexConstraint,
        AtAddConstraint => match constraint_of(step)?.contype {
            ConstrType::ConstrNotnull => Pass::ColumnAttributes,
            ConstrType::ConstrPrimary | ConstrType::ConstrUnique | ConstrType::ConstrExclusion => {
                Pass::AddIndexConstraint
            }
            _ => Pass::AddOtherConstraint,
        },
        AtAlterColumnGenericOptions => Pass::Other,
        _ => now,
    })
}

/// Analyses a step now that the table has what the steps before it gave it. What comes out of it goes to its pass, except the
/// step itself, which is given back. Without `now` it is being prepared: all but the step waits.
pub(super) fn analyse(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    step: AlterTableCmd,
    recurse: bool,
    now: Option<Pass>,
) -> SqlResult<Option<AlterTableCmd>> {
    let table = s.relation(work.tables[at].table)?;
    let kind = step.subtype;
    let relation = RangeVar {
        schemaname: get_namespace_name(s, table.namespace)?,
        relname: Some(table.name.clone()),
        inh: recurse,
        relpersistence: table.persistence,
        location: -1,
        ..RangeVar::default()
    };
    let stmt = AlterTableStmt {
        relation: Some(Box::new(relation)),
        cmds: vec![step.into()],
        objtype: ObjectType::ObjectTable,
        missing_ok: false,
    };
    let analyse = s.slot::<Definitions>().alter_table;
    let text = work.text;
    let parts = analyse(s, table.oid, &stmt, text)?;
    for before in parts.before {
        run_inner(s, before, text)?;
    }
    let now = now.unwrap_or(Pass::AlterType);
    let mut out = None;
    for node in parts.stmt.cmds {
        let Node::AlterTableCmd(step) = node else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        };
        let mut step = *step;
        step.recurse |= recurse && step.subtype == AtAddConstraint;
        let pass = pass_of(&step, now)?;
        if pass < now {
            let text = format!("ALTER TABLE scheduling failure: too late for pass {}", pass as i32);
            return Err(SqlError::internal(text));
        }
        if pass > now {
            work.tables[at].passes[pass as usize].push(step);
        } else if out.is_none() && step.subtype == kind {
            out = Some(step);
        } else {
            let text =
                format!("ALTER TABLE scheduling failure: bogus item for pass {}", pass as i32);
            return Err(SqlError::internal(text));
        }
    }
    work.tables[at].after.extend(parts.after);
    Ok(out)
}

/// Changes the catalogs, pass by pass.
pub(super) fn change_catalogs(s: &mut Session, work: &mut Work<'_>) -> SqlResult<()> {
    for pass in Pass::ALL {
        // A step can put more tables in the queue, whose turn also comes in this pass.
        let mut at = 0;
        while at < work.tables.len() {
            let steps = std::mem::take(&mut work.tables[at].passes[pass as usize]);
            for step in &steps {
                run(s, work, at, step.clone(), pass)?;
            }
            if pass == Pass::AddConstraint {
                for step in &steps {
                    let table = s.relation(work.tables[at].table)?;
                    constraints::before_primary_key(s, work, at, &table, step)?;
                }
            }
            if !steps.is_empty() && matches!(pass, Pass::AlterType | Pass::SetExpression) {
                rebuild::make_again(s, work, at)?;
            }
            at += 1;
        }
    }
    Ok(())
}

fn partition_of(step: &AlterTableCmd) -> SqlResult<(&PartitionCmd, &RangeVar)> {
    match &step.def {
        Some(Node::PartitionCmd(cmd)) => match cmd.name.as_deref() {
            Some(name) => Ok((cmd, name)),
            None => Err(malformed(step.subtype)),
        },
        _ => Err(malformed(step.subtype)),
    }
}

fn ready(step: Option<AlterTableCmd>) -> SqlResult<AlterTableCmd> {
    step.ok_or_else(|| SqlError::internal("a step of ALTER TABLE has no analysis"))
}

fn run(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    mut step: AlterTableCmd,
    pass: Pass,
) -> SqlResult<()> {
    let of = s.relation(work.tables[at].table)?;
    let of = &of;
    let mode = work.mode;
    match step.subtype {
        AtAddIdentity | AtSetIdentity | AtAttachPartition | AtDetachPartition => {
            step = ready(analyse(s, work, at, step, false, Some(pass))?)?;
        }
        AtAddConstraint if pass == Pass::AddConstraint => {
            let recurse = step.recurse;
            match analyse(s, work, at, step, recurse, Some(pass))? {
                Some(ready) => step = ready,
                // It is of a later pass, and is told of then.
                None => return increment(s),
            }
        }
        _ => {}
    }
    match step.subtype {
        AtAddColumn | AtAddColumnToView => {
            add_column::add(s, work, at, of, &mut step, false, pass)?;
        }
        AtColumnDefault => {
            defaults::change(s, of, named(&step)?, step.def.as_ref())?;
        }
        AtCookedColumnDefault => {
            let expr = step.def.as_ref().ok_or_else(|| malformed(step.subtype))?;
            defaults::change_cooked(s, of, step.num, expr)?;
        }
        AtAddIdentity => {
            identity::add(s, of, &step, mode, false)?;
        }
        AtSetIdentity => {
            identity::change(s, of, &step, mode, false)?;
        }
        AtDropIdentity => {
            identity::remove(s, of, &step, mode, false)?;
        }
        AtDropNotNull => {
            not_null::remove(s, of, &step, mode)?;
        }
        AtSetNotNull => {
            not_null::set(s, work, of, &step, None)?;
        }
        AtSetExpression => {
            generated::change(s, work, at, of, &step)?;
        }
        AtDropExpression => {
            generated::remove(s, of, &step)?;
        }
        AtSetStatistics => {
            column_settings::set_statistics(s, of, &step)?;
        }
        AtSetOptions | AtResetOptions => {
            column_settings::set_options(s, of, &step)?;
        }
        AtSetStorage => {
            column_settings::set_storage(s, of, &step)?;
        }
        AtSetCompression => {
            column_settings::set_compression(s, of, &step)?;
        }
        AtAlterColumnGenericOptions => {
            column_settings::set_generic_options(s, of, &step)?;
        }
        AtDropColumn => {
            drop_column::remove(s, of, &step, mode)?;
        }
        AtAddIndex => {
            indexes::add(s, work, at, of, &step, false)?;
        }
        AtReAddIndex => {
            indexes::add(s, work, at, of, &step, true)?;
        }
        AtAddIndexConstraint => {
            indexes::add_constraint(s, of, &step)?;
        }
        AtAddConstraint => {
            constraints::add(s, work, at, of, &step, false)?;
        }
        AtReAddConstraint => {
            constraints::add(s, work, at, of, &step, true)?;
        }
        AtReAddStatistics | AtReAddDomainConstraint | AtReAddComment => {
            rebuild::again(s, of, &step)?;
        }
        AtAlterConstraint => {
            validate::alter(s, work, of, &step)?;
        }
        AtValidateConstraint => {
            validate::validate(s, work, of, named(&step)?, step.recurse, false)?;
        }
        AtDropConstraint => {
            drop_constraint::remove(s, of, &step, mode)?;
        }
        AtAlterColumnType => {
            alter_type::change(s, work, at, of, &step)?;
        }
        AtClusterOn => {
            settings::cluster_on(s, of, named(&step)?, mode)?;
        }
        AtAddInherit | AtDropInherit => {
            let Some(Node::RangeVar(parent)) = &step.def else {
                return Err(malformed(step.subtype));
            };
            match step.subtype {
                AtAddInherit => {
                    inheritance::add_parent(s, of, parent)?;
                }
                _ => {
                    inheritance::drop_parent(s, of, parent)?;
                }
            };
        }
        AtAddOf => {
            let name = settings::type_of_step(step.def.as_ref());
            settings::take_type(s, of, name.ok_or_else(|| malformed(step.subtype))?)?;
        }
        AtAttachPartition => {
            let (cmd, _) = partition_of(&step)?;
            let text = work.text;
            s.slot::<foreign_keys::Waiting>().0.clear();
            let (_, checks) = partition::attach(s, of.oid, cmd, text)?;
            work.partitions.extend(checks);
            let waiting = std::mem::take(&mut s.slot::<foreign_keys::Waiting>().0);
            foreign_keys::enqueue(s, work, waiting)?;
        }
        AtDetachPartition => {
            let (cmd, name) = partition_of(&step)?;
            partition::detach(s, of.oid, name, cmd.concurrent)?;
        }
        AtDetachPartitionFinalize => {
            partition::detach_finalize(s, of.oid, partition_of(&step)?.1)?;
        }
        _ => {
            set(s, work, at, of, &step)?;
        }
    }
    alter_table_change(s);
    increment(s)
}

/// The steps that change something of the table and have no object to tell of.
fn set(
    s: &mut Session,
    work: &Work<'_>,
    at: usize,
    of: &Rc<Relation>,
    step: &AlterTableCmd,
) -> SqlResult<()> {
    let table = &work.tables[at];
    let partitioned = of.kind == RELKIND_PARTITIONED_TABLE;
    let kind = step.subtype;
    match kind {
        AtChangeOwner => {
            let to = step.newowner.as_deref().ok_or_else(|| malformed(kind))?;
            let to = rolespec_oid(s, to, false)?;
            owner::give_relation(s, of.oid, to, false, work.mode)
        }
        AtDropCluster => settings::mark_clustered(s, of, Oid::INVALID),
        // They are done with the rows, or there is nothing to do.
        AtSetLogged | AtSetUnLogged | AtDropOids => Ok(()),
        AtSetAccessMethod => match table.access_method.filter(|_| partitioned) {
            Some(method) => settings::set_method(s, of, method),
            None => Ok(()),
        },
        AtSetTableSpace => {
            match table.tablespace.filter(|_| partitioned || of.kind == RELKIND_PARTITIONED_INDEX) {
                Some(to) => settings::set_tablespace(s, of.oid, to),
                None => Ok(()),
            }
        }
        AtSetRelOptions | AtResetRelOptions | AtReplaceRelOptions => options::change(s, of, step),
        AtGenericOptions => options::change_foreign(s, of, step),
        AtEnableTrig | AtEnableAlwaysTrig | AtEnableReplicaTrig | AtDisableTrig => {
            let fires = match kind {
                AtEnableTrig => ON_ORIGIN,
                AtEnableAlwaysTrig => ALWAYS,
                AtEnableReplicaTrig => ON_REPLICA,
                _ => NEVER,
            };
            let which = Which::Named(named(step)?);
            enable_disable(s, of, which, fires, false, step.recurse, work.mode)
        }
        AtEnableTrigAll | AtDisableTrigAll | AtEnableTrigUser | AtDisableTrigUser => {
            let on = matches!(kind, AtEnableTrigAll | AtEnableTrigUser);
            let users = matches!(kind, AtEnableTrigUser | AtDisableTrigUser);
            let fires = if on { ON_ORIGIN } else { NEVER };
            enable_disable(s, of, Which::All, fires, users, step.recurse, work.mode)
        }
        AtEnableRule => settings::set_rule(s, of, named(step)?, ON_ORIGIN),
        AtEnableAlwaysRule => settings::set_rule(s, of, named(step)?, ALWAYS),
        AtEnableReplicaRule => settings::set_rule(s, of, named(step)?, ON_REPLICA),
        AtDisableRule => settings::set_rule(s, of, named(step)?, NEVER),
        AtDropOf => settings::drop_type(s, of),
        AtReplicaIdentity => match &step.def {
            Some(Node::ReplicaIdentityStmt(stmt)) => settings::replica_identity(s, of, stmt),
            _ => Err(malformed(kind)),
        },
        AtEnableRowSecurity | AtDisableRowSecurity => {
            policy::enable(s, of, kind == AtEnableRowSecurity)
        }
        AtForceRowSecurity | AtNoForceRowSecurity => {
            policy::force(s, of, kind == AtForceRowSecurity)
        }
        _ => {
            let text = format!("unrecognized alter table type: {}", kind as i32);
            Err(SqlError::internal(text))
        }
    }
}
