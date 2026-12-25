//! `INSERT … ON CONFLICT`. Translated from `ExecOnConflictLockRow`, `ExecOnConflictUpdate`, `ExecOnConflictSelect` and
//! `ExecCheckTupleVisible` of executor/nodeModifyTable.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::pg_index;
use teseladb_rel_core::services::{RowId, RowLock, WaitPolicy};
use teseladb_rel_core::{Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::map_variables;
use teseladb_rel_nodes::{
    INNER_VAR, LockClauseStrength, ModifyTable, Node, OnConflictAction, WCOKind,
};

use super::changes::Settled;
use super::describe::of_table;
use super::merge::condition;
use super::recheck::{Locked, concurrent, lock_row, one_snapshot};
use super::target::{Assignments, Target};
use super::write::{Writer, place};
use crate::expr::{Context, Env, Program, Projection, passes};
use crate::state::{EState, Slot, SlotData};

/// What `ON CONFLICT` says.
#[derive(Clone)]
pub(super) struct OnConflict {
    pub action: OnConflictAction,
    pub arbiters: Vec<Oid>,
    set: Vec<Node>,
    columns: Vec<Node>,
    condition: Option<Node>,
    lock: LockClauseStrength,
}

impl OnConflict {
    /// `None` when the statement does not have it.
    pub fn of(n: &ModifyTable) -> SqlResult<Option<OnConflict>> {
        if n.on_conflict_action == OnConflictAction::OnconflictNone {
            return Ok(None);
        }
        Ok(Some(OnConflict {
            action: n.on_conflict_action,
            arbiters: crate::expr::oid_list(&n.arbiter_indexes)?,
            set: n.on_conflict_set.clone(),
            columns: n.on_conflict_cols.clone(),
            condition: n.on_conflict_where.clone(),
            lock: n.on_conflict_lock_strength,
        }))
    }

    /// The same over a partition. `map` has the column of the partition for each one of the table `first`.
    pub fn for_partition(&self, first: i32, map: &[i16], row_type: Oid) -> SqlResult<OnConflict> {
        let mut over = self.clone();
        for relation in [INNER_VAR, first] {
            map_variables(&mut over.set, relation, map, row_type)?;
            if let Some(condition) = &mut over.condition {
                map_variables(condition, relation, map, row_type)?;
            }
        }
        for column in &mut over.columns {
            let Node::IntItem(number) = column else {
                return Err(SqlError::internal("a column to change is not a number"));
            };
            let to = usize::try_from(*number - 1).ok().and_then(|n| map.get(n));
            let to = to.filter(|to| **to != 0).ok_or_else(|| {
                SqlError::internal(format!("unexpected attno {number} in target column list"))
            })?;
            *number = i32::from(*to);
        }
        Ok(over)
    }
}

/// What to do with a row of a table whose key is there already.
pub(super) struct Conflict {
    pub action: OnConflictAction,
    /// The indexes it looks at; none is all of them.
    pub arbiters: Vec<Oid>,
    /// Those of the table that refuse a row and that it looks at, once they are needed.
    refusing: Option<Rc<[Oid]>>,
    /// The values of the columns `DO UPDATE` changes, and which they are.
    set: Option<(Projection, Assignments)>,
    condition: Option<Program>,
    lock: Option<RowLock>,
}

impl Conflict {
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        n: &OnConflict,
        arbiters: Vec<Oid>,
        target: &Target,
    ) -> SqlResult<Conflict> {
        // The row that was to be added is the inner one.
        let env = Env { inner: Some(target.rel.desc.clone()), ..target.env(es) };
        let set = if n.action == OnConflictAction::OnconflictUpdate {
            let columns = Assignments::new(s, &target.rel, &n.set, &n.columns)?;
            Some((Projection::new(s, &env, &n.set)?, columns))
        } else {
            None
        };
        let condition = condition(s, &env, n.condition.as_ref())?;
        let lock = match n.lock {
            LockClauseStrength::LcsNone => None,
            LockClauseStrength::LcsForkeyshare => Some(RowLock::KeyShare),
            LockClauseStrength::LcsForshare => Some(RowLock::Share),
            LockClauseStrength::LcsFornokeyupdate => Some(RowLock::NoKeyUpdate),
            LockClauseStrength::LcsForupdate => Some(RowLock::Update),
        };
        Ok(Conflict { action: n.action, arbiters, refusing: None, set, condition, lock })
    }

    /// Whether a repeated key of an index is a conflict and not an error.
    pub fn takes(&self, index: Oid) -> bool {
        self.arbiters.is_empty() || self.arbiters.contains(&index)
    }

    /// The indexes whose repeated keys are a conflict: the store takes back a row that one of them refuses. Fails when one is
    /// checked later than the row is written.
    pub fn refusing(&mut self, s: &mut Session, rel: &Relation) -> SqlResult<Rc<[Oid]>> {
        if let Some(refusing) = &self.refusing {
            return Ok(refusing.clone());
        }
        let mut refusing = Vec::new();
        for oid in &rel.indexes {
            let index = s.relation(*oid)?;
            let Some(info) = &index.index else { continue };
            let refuses = info.unique || info.row.bool(pg_index::INDISEXCLUSION)?;
            if !refuses || !info.row.bool(pg_index::INDISREADY)? || !self.takes(*oid) {
                continue;
            }
            if info.row.bool(pg_index::INDIMMEDIATE)? {
                refusing.push(*oid);
                continue;
            }
            let message = "ON CONFLICT does not support deferrable unique constraints/exclusion \
                           constraints as arbiters";
            let error = SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message);
            return Err(of_table(s, rel, error).constraint(&index.name));
        }
        let refusing: Rc<[Oid]> = refusing.into();
        self.refusing = Some(refusing.clone());
        Ok(refusing)
    }
}

impl Writer {
    /// What to do with a row whose key has the row at `existing`: what `RETURNING` gives, or `None` to try again to add it.
    pub fn on_conflict(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        excluded: &SlotData,
        existing: &RowId,
    ) -> SqlResult<Option<Option<Slot>>> {
        let missing = || SqlError::internal("a table without its ON CONFLICT");
        let conflict = self.targets[at].conflict.as_ref().ok_or_else(missing)?;
        let updates = match conflict.action {
            OnConflictAction::OnconflictUpdate => true,
            OnConflictAction::OnconflictSelect => false,
            _ => {
                self.check_visible(s, es, at, existing)?;
                self.counts.conflicts += 1;
                return Ok(Some(None));
            }
        };
        let lock = if updates { Some(self.targets[at].update_lock(s)?) } else { conflict.lock };
        let Some(old) = self.conflicting(s, es, at, existing, lock, updates)? else {
            return Ok(None);
        };
        self.check_visible(s, es, at, &place(&old)?)?;
        self.counts.conflicts += 1;
        let target = &mut self.targets[at];
        target.check_views(s, es, WCOKind::WcoRlsConflictCheck, &old)?;
        target.check_views(s, es, WCOKind::WcoViewConflictCheck, &old)?;
        let conflict = target.conflict.as_mut().ok_or_else(missing)?;
        let cx = Context::new(es).joined(None, Some(excluded)).scan(&old);
        if !passes(&mut conflict.condition, s, &cx)? {
            self.counts.filtered += 1;
            return Ok(Some(None));
        }
        if !updates {
            let old = if lock.is_some() { self.held(s, at, &old)? } else { old };
            let row = self.returned(s, es, at, plan, (Some(&old), Some(&old)))?;
            self.count(es);
            return Ok(Some(row));
        }
        let Some((values, columns)) = &mut conflict.set else {
            return Err(SqlError::internal("ON CONFLICT DO UPDATE without its columns"));
        };
        let values: Row = values.row(s, &cx)?;
        let row = columns.row(&target.rel, &old.row, &values);
        let id = place(&old)?;
        self.update(s, es, at, plan, (id, old, row)).map(Some)
    }

    /// What a new row does to the row with its key, as the statement sees it. That nobody has changed it is for the write to say.
    pub(super) fn settle_conflict(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        excluded: &SlotData,
        (id, old): (RowId, Option<Slot>),
    ) -> SqlResult<Settled> {
        let Some(old) = old.filter(|_| !self.wrote(es, at, &id)) else { return Ok(Settled::Alone) };
        if place(&old)? != id {
            return Ok(Settled::Alone);
        }
        let target = &mut self.targets[at];
        target.check_views(s, es, WCOKind::WcoRlsConflictCheck, &old)?;
        target.check_views(s, es, WCOKind::WcoViewConflictCheck, &old)?;
        let Some(conflict) = &mut target.conflict else { return Ok(Settled::Alone) };
        let cx = Context::new(es).joined(None, Some(excluded)).scan(&old);
        // A row that is left as it is stays locked all the same.
        if !passes(&mut conflict.condition, s, &cx)? {
            return Ok(Settled::Alone);
        }
        let Some((values, columns)) = &mut conflict.set else { return Ok(Settled::Alone) };
        let values: Row = values.row(s, &cx)?;
        let row = columns.row(&target.rel, &old.row, &values);
        self.settle_change(s, es, at, (id, old, row))
    }

    /// The row with the key, locked if it has to be; `None` when it is not there any more.
    fn conflicting(
        &self,
        s: &mut Session,
        es: &EState,
        at: usize,
        existing: &RowId,
        lock: Option<RowLock>,
        updates: bool,
    ) -> SqlResult<Option<Slot>> {
        let rel = &self.targets[at].rel;
        let Some(lock) = lock else {
            let row = s.store().fetch_latest(s, rel, existing)?;
            let message = "failed to fetch conflicting tuple for ON CONFLICT";
            let row = row.ok_or_else(|| SqlError::internal(message))?;
            return Ok(Some(Slot::stored(row, rel.oid)));
        };
        let again = |own: bool| {
            let what = if updates { "UPDATE" } else { "SELECT" };
            let message = format!("ON CONFLICT DO {what} command cannot affect row a second time");
            let hint = "Ensure that no rows proposed for insertion within the same command have duplicate constrained values.";
            own.then(|| SqlError::new(states::CARDINALITY_VIOLATION, message).hint(hint))
        };
        if let Some(error) = again(self.wrote(es, at, existing)) {
            return Err(error);
        }
        match lock_row(s, rel, existing, lock, WaitPolicy::Block)? {
            Locked::Row(row, false) => Ok(Some(Slot::stored(row, rel.oid))),
            // Its key may be another one now.
            Locked::Row(_, true) | Locked::Deleted | Locked::MovedAway => Ok(None),
            Locked::SelfModified => Err(SqlError::internal("unexpected self-updated tuple")),
            Locked::WouldBlock => Err(SqlError::internal("a lock that waits did not wait")),
        }
    }

    /// Fails when the transaction reads at one moment and the row is of a later one.
    fn check_visible(&self, s: &mut Session, es: &EState, at: usize, id: &RowId) -> SqlResult<()> {
        if !one_snapshot(s) || self.wrote(es, at, id) {
            return Ok(());
        }
        let rel = &self.targets[at].rel;
        let seen = s.store().fetch(s, rel, id)?.map(|row| row.xmin);
        let last = s.store().fetch_latest(s, rel, id)?.map(|row| row.xmin);
        // The place may have an older version of the row, which another transaction changed since.
        if seen.is_some() && seen == last {
            return Ok(());
        }
        // What the transaction itself wrote is no conflict with another one.
        if last.is_some() && last == s.txn().xid(s).ok() {
            return Ok(());
        }
        Err(concurrent("update"))
    }
}
