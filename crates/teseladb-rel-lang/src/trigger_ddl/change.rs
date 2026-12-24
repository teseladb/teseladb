//! Translated from `TriggerSetParentTrigger`, `RemoveTriggerById`, `get_trigger_oid`, `renametrig` and
//! `EnableDisableTrigger` of commands/trigger.c of the reference (see NOTICE): what happens to a trigger that is there.

use teseladb_rel_catalog::acl::{AclResult, denied, is_superuser, owner_check, relation_kind};
use teseladb_rel_catalog::dependency::{DependencyType, delete_records_of_class, record};
use teseladb_rel_catalog::forms::{Form, PgClass, PgTrigger};
use teseladb_rel_catalog::inherit::{all_inheritors, partition_parent};
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::syscache::{is_system_class, object_row};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::partition_desc;
use teseladb_rel_nodes::{RangeVar, RenameStmt};

use super::checks::without_triggers;
use super::{Kind, already, named, no_such, triggers};
use crate::tables::{WITH_TRIGGERS, address, open_oid, refuse_catalog};

fn by_oid(s: &mut Session, trigger: Oid) -> SqlResult<PgTrigger> {
    let row = object_row(s, PgTrigger::CATALOG, trigger)?;
    let missing = || SqlError::internal(format!("could not find tuple for trigger {trigger}"));
    PgTrigger::of(&*row.ok_or_else(missing)?)
}

/// Makes a trigger of a partition a copy of one of its table, or of none. With the trigger of the table comes the
/// partition.
pub fn set_parent(s: &mut Session, trigger: Oid, parent: Option<(Oid, Oid)>) -> SqlResult<()> {
    let catalog = PgTrigger::CATALOG;
    let row = by_oid(s, trigger)?;
    let itself = ObjectAddress::new(catalog, trigger);
    let Some((parent, table)) = parent else {
        let row = PgTrigger { tgparentid: Oid::INVALID, ..row };
        s.catalog().update(s, catalog, row.row())?;
        let how = DependencyType::PartitionPrimary;
        delete_records_of_class(s, catalog, trigger, catalog, how)?;
        let (on, how) = (pg_class::RELATION_RELATION_ID, DependencyType::PartitionSecondary);
        delete_records_of_class(s, catalog, trigger, on, how)?;
        return Ok(());
    };
    if row.tgparentid.is_valid() {
        let message = format!("trigger {trigger} already has a parent trigger");
        return Err(SqlError::internal(message));
    }
    let row = PgTrigger { tgparentid: parent, ..row };
    s.catalog().update(s, catalog, row.row())?;
    let parent = ObjectAddress::new(catalog, parent);
    record(s, itself, parent, DependencyType::PartitionPrimary)?;
    record(s, itself, address(table), DependencyType::PartitionSecondary)
}

/// Takes the row of a trigger that is being dropped.
pub fn remove(s: &mut Session, trigger: Oid) -> SqlResult<()> {
    let row = by_oid(s, trigger)?;
    let table = open_oid(s, row.tgrelid, ACCESS_EXCLUSIVE)?;
    if !WITH_TRIGGERS.contains(&table.kind) {
        return Err(without_triggers(&table.name, table.kind));
    }
    refuse_catalog(s, &table)?;
    // The table goes on saying that it has triggers.
    s.catalog().delete(s, PgTrigger::CATALOG, &row.row())
}

/// The trigger of a table with a name. The invalid identifier if there is none and it may be missing.
pub fn trigger_oid(s: &mut Session, relation: Oid, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    match named(s, relation, name)? {
        Some(trigger) => Ok(trigger.oid),
        None if missing_ok => Ok(Oid::INVALID),
        None => {
            let table = get_rel_name(s, relation)?.unwrap_or_default();
            Err(no_such(name, &table))
        }
    }
}

/// What `ALTER TRIGGER … RENAME TO` asks of the relation before it locks it.
fn check_rename(s: &mut Session, var: &RangeVar, found: Oid, _: Oid) -> SqlResult<()> {
    let Some(row) = s.lookup(CacheId::Reloid, &[found.into()])? else { return Ok(()) };
    let class = PgClass::of(&row)?;
    let name = var.relname.as_deref().unwrap_or_default();
    if !WITH_TRIGGERS.contains(&class.relkind) {
        return Err(without_triggers(name, class.relkind));
    }
    let user = s.user;
    if !owner_check(s, PgClass::CATALOG, found, user)? {
        return Err(denied(AclResult::NotOwner, relation_kind(class.relkind), name));
    }
    if is_system_class(&class) && !s.guc.on("allow_system_table_mods", false) {
        let message = format!("permission denied: \"{name}\" is a system catalog");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    Ok(())
}

/// `ALTER TRIGGER … RENAME TO`.
pub fn rename(s: &mut Session, stmt: &RenameStmt) -> SqlResult<ObjectAddress> {
    let missing = || SqlError::internal("a trigger to rename has no relation");
    let var = stmt.relation.as_deref().ok_or_else(missing)?;
    let how = Lookup { lock: ACCESS_EXCLUSIVE, ..Lookup::default() };
    let oid = range_var_relid(s, var, how, Some(&mut check_rename))?;
    let table = s.relation(oid)?;
    let partitioned = table.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    if partitioned {
        all_inheritors(s, oid, ACCESS_EXCLUSIVE)?;
    }
    let old = stmt.subname.as_deref().unwrap_or_default();
    let new = stmt.newname.as_deref().unwrap_or_default();
    let trigger = named(s, oid, old)?.ok_or_else(|| no_such(old, &table.name))?;
    if trigger.tgparentid.is_valid() {
        let message = format!("cannot rename trigger \"{old}\" on table \"{}\"", table.name);
        let parent = partition_parent(s, oid, false)?;
        let parent = get_rel_name(s, parent)?.unwrap_or_default();
        return Err(SqlError::unsupported(message)
            .hint(format!("Rename the trigger on the partitioned table \"{parent}\" instead.")));
    }
    rename_one(s, &table, &trigger, new, old)?;
    if partitioned {
        for partition in partition_desc(s, oid, true)?.oids.clone() {
            rename_in_partition(s, partition, trigger.oid, new, old)?;
        }
    }
    Ok(ObjectAddress::new(PgTrigger::CATALOG, trigger.oid))
}

fn rename_one(
    s: &mut Session,
    table: &Relation,
    trigger: &PgTrigger,
    name: &str,
    expected: &str,
) -> SqlResult<()> {
    if trigger.tgname == name {
        return Ok(());
    }
    if named(s, table.oid, name)?.is_some() {
        return Err(already(name, &table.name, "already exists"));
    }
    if trigger.tgname != expected {
        let (old, table) = (&trigger.tgname, &table.name);
        s.notice(SqlError::notice(format!("renamed trigger \"{old}\" on relation \"{table}\"")));
    }
    let row = PgTrigger { tgname: name.to_owned(), ..trigger.clone() };
    s.catalog().update(s, PgTrigger::CATALOG, row.row())
}

fn rename_in_partition(
    s: &mut Session,
    partition: Oid,
    parent: Oid,
    name: &str,
    expected: &str,
) -> SqlResult<()> {
    s.check_stack()?;
    let Some(own) = triggers(s, partition)?.into_iter().find(|t| t.tgparentid == parent) else {
        return Ok(());
    };
    let table = s.relation(partition)?;
    rename_one(s, &table, &own, name, expected)?;
    if table.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        for inner in partition_desc(s, partition, true)?.oids.clone() {
            rename_in_partition(s, inner, own.oid, name, &own.tgname)?;
        }
    }
    Ok(())
}

/// Which triggers `ALTER TABLE … ENABLE TRIGGER` and its like change.
#[derive(Clone, Copy, Debug)]
pub enum Which<'a> {
    /// All of them.
    All,
    /// The one with a name.
    Named(&'a str),
    /// The copy of one of the partitioned table.
    CopyOf(Oid),
}

/// Changes when the triggers of a table fire. Those the commands made are left if `skip_system`; with `recurse` the
/// copies in the partitions change too, which are locked in `mode`.
pub fn enable_disable(
    s: &mut Session,
    table: &Relation,
    which: Which<'_>,
    fires: u8,
    skip_system: bool,
    recurse: bool,
    mode: i32,
) -> SqlResult<()> {
    s.check_stack()?;
    let mut found = false;
    for trigger in triggers(s, table.oid)? {
        let wanted = match which {
            Which::All => true,
            Which::Named(name) => trigger.tgname == name,
            Which::CopyOf(parent) => trigger.tgparentid == parent,
        };
        if !wanted {
            continue;
        }
        if trigger.tgisinternal {
            if skip_system {
                continue;
            }
            let user = s.user;
            if !is_superuser(s, user)? {
                let name = &trigger.tgname;
                let message = format!("permission denied: \"{name}\" is a system trigger");
                return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
            }
        }
        found = true;
        if trigger.tgenabled != fires {
            let row = PgTrigger { tgenabled: fires, ..trigger.clone() };
            s.catalog().update(s, PgTrigger::CATALOG, row.row())?;
        }
        let of_rows = Kind(i32::from(trigger.tgtype)).row();
        if recurse && of_rows && table.kind == pg_class::RELKIND_PARTITIONED_TABLE {
            for partition in partition_desc(s, table.oid, true)?.oids.clone() {
                s.txn().lock_table(s, partition, mode, WaitPolicy::Block)?;
                let own = s.relation(partition)?;
                let which = Which::CopyOf(trigger.oid);
                enable_disable(s, &own, which, fires, skip_system, recurse, mode)?;
            }
        }
    }
    match which {
        Which::Named(name) if !found => Err(no_such(name, &table.name)),
        _ => Ok(()),
    }
}
