//! Translated from `ATExecDetachPartition`, `ATExecDetachPartitionFinalize`, `DetachPartitionFinalize` and
//! `ATDetachCheckNoForeignKeyRefs` of commands/tablecmds.c of the reference (see NOTICE): a partition that becomes a table of
//! its own.

use teseladb_rel_catalog::inherit::{
    default_partition, has_superclass, partition_parent, set_default_partition,
};
use teseladb_rel_catalog::lock::{ACCESS_EXCLUSIVE, SHARE_UPDATE_EXCLUSIVE};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::RangeVar;

use super::index::{index_constraint, set_constraint_parent, set_index_parent};
use crate::foreign_key::LeavingPartition;
use crate::inheritance::{mark_detached, remove};
use crate::links::Links;
use crate::tables::{address, open};
use crate::trigger_ddl::drop_cloned_triggers;

fn not_now(message: impl Into<String>) -> SqlError {
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
}

/// `ALTER TABLE … DETACH PARTITION`. With `concurrently` it ends the transaction and goes on in another, so who calls it
/// has nothing open.
pub fn detach(
    s: &mut Session,
    parent: Oid,
    name: &RangeVar,
    concurrently: bool,
) -> SqlResult<ObjectAddress> {
    let whole = s.relation(parent)?;
    let default = default_partition(s, parent)?;
    if default.is_valid() {
        if concurrently {
            return Err(not_now(
                "cannot detach partitions concurrently when a default partition exists",
            ));
        }
        s.txn().lock_table(s, default, ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    }
    let mode = if concurrently { SHARE_UPDATE_EXCLUSIVE } else { ACCESS_EXCLUSIVE };
    let table = open(s, name, mode)?;
    // What the rows of the partition meet is not known once it is not one.
    let leaving = LeavingPartition::new(s, &table)?;
    if concurrently {
        mark_detached(s, &table, &whole)?;
    } else {
        remove(s, &table, &whole, false)?;
    }
    leaving.check(s)?;
    if concurrently {
        wait_for_readers(s, &whole, &table)?;
    }
    // The transaction that waited has no snapshot of its statement.
    let snapshot = s.txn().statement_snapshot(s)?;
    s.txn().push_snapshot(s, snapshot);
    let finished = finish(s, parent, table.oid, concurrently, default);
    s.txn().pop_snapshot(s);
    finished?;
    Ok(address(table.oid))
}

/// Lets the others see that the partition is going, and waits until nobody reads the table as it was.
fn wait_for_readers(s: &mut Session, whole: &Relation, table: &Relation) -> SqlResult<()> {
    let txn = s.txn();
    let (isolation, read_only) = (txn.isolation(s), txn.read_only(s));
    let deferrable = txn.deferrable(s);
    txn.commit(s)?;
    txn.begin(s, isolation, read_only, deferrable)?;
    let snapshot = txn.statement_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    txn.wait_for_lockers(s, whole.oid, ACCESS_EXCLUSIVE)?;
    let mut there = [false; 2];
    let wanted = [(whole.oid, SHARE_UPDATE_EXCLUSIVE), (table.oid, ACCESS_EXCLUSIVE)];
    for (there, (oid, mode)) in there.iter_mut().zip(wanted) {
        txn.lock_table(s, oid, mode, WaitPolicy::Block)?;
        *there = s.lookup(CacheId::Reloid, &[oid.into()])?.is_some();
    }
    let [parent, partition] = there;
    if !parent {
        if partition {
            let text = format!("dangling partition \"{}\" remains, can't fix", table.name);
            s.notice(SqlError::message(Severity::Warning, states::INTERNAL_ERROR, text));
        }
        let message = format!("partitioned table \"{}\" was removed concurrently", whole.name);
        return Err(not_now(message));
    }
    if !partition {
        let message = format!("partition \"{}\" was removed concurrently", table.name);
        return Err(not_now(message));
    }
    Ok(())
}

/// `ALTER TABLE … DETACH PARTITION … FINALIZE`: ends one with `CONCURRENTLY` that was stopped half way.
pub fn detach_finalize(s: &mut Session, parent: Oid, name: &RangeVar) -> SqlResult<ObjectAddress> {
    let table = open(s, name, ACCESS_EXCLUSIVE)?;
    s.txn().wait_for_older_snapshots(s)?;
    finish(s, parent, table.oid, true, Oid::INVALID)?;
    Ok(address(table.oid))
}

fn finish(
    s: &mut Session,
    parent: Oid,
    partition: Oid,
    concurrently: bool,
    default: Oid,
) -> SqlResult<()> {
    let (whole, table) = (s.relation(parent)?, s.relation(partition)?);
    if concurrently {
        remove(s, &table, &whole, true)?;
    }
    drop_cloned_triggers(s, partition)?;
    let links = *s.slot::<Links>();
    (links.detach_foreign_keys)(s, parent, partition)?;
    for index in &table.indexes {
        if !has_superclass(s, *index)? {
            continue;
        }
        let of = partition_parent(s, *index, false)?;
        s.txn().lock_table(s, *index, ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
        set_index_parent(s, *index, None)?;
        let own = index_constraint(s, partition, *index)?;
        // A constraint of the partition alone has nothing to let go.
        if index_constraint(s, parent, of)?.is_valid() && own.is_valid() {
            set_constraint_parent(s, own, None)?;
        }
    }
    let row = s.need(CacheId::Reloid, &[partition.into()])?;
    let row =
        row.with(pg_class::RELPARTBOUND, None).with(pg_class::RELISPARTITION, Some(false.into()));
    s.catalog().update(s, pg_class::RELATION_RELATION_ID, row)?;
    for (number, column) in (1i16..).zip(&table.desc.attributes) {
        if !column.dropped && column.identity != 0 {
            (links.drop_identity)(s, partition, number)?;
        }
    }
    if default.is_valid() && default == partition {
        set_default_partition(s, parent, Oid::INVALID)?;
    }
    Ok(())
}
