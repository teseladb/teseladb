//! The writes of one row. Translated from `ExecInsert`, `ExecUpdate`, `ExecDelete` and `ExecCrossPartitionUpdate` of
//! executor/nodeModifyTable.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::services::{RowId, RowLock, WaitPolicy, WriteOutcome};
use teseladb_rel_core::trigger::{TriggerOp, TriggerWhen};
use teseladb_rel_core::{HashMap, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{CmdType, OnConflictAction, WCOKind};

use super::changes::Changes;
use super::describe::duplicate;
use super::recheck::{Locked, Recheck, concurrent, lock_row, moved_away, one_snapshot};
use super::route::{Routes, Template};
use super::target::Target;
use super::together::Together;
use crate::expr::Context;
use crate::foreign::NOWHERE;
use crate::state::{EState, Slot, SlotData, System};
use crate::trigger::Capture;

/// What the rows of a statement are written with.
pub(super) struct Writer {
    pub operation: CmdType,
    pub action: OnConflictAction,
    pub can_set_tag: bool,
    /// The tables that change, then the one the statement names if it is none of them, and then the partitions that take new
    /// rows.
    pub targets: Vec<Target>,
    /// The place of the table the statement names.
    pub root: usize,
    /// The numbers of the tables that change, for a second look at one of their rows.
    pub result_tables: Vec<u32>,
    pub recheck: Recheck,
    /// The column of the plan with the place of the row to change.
    pub place: Option<usize>,
    pub routes: Routes,
    pub template: Option<Template>,
    /// What the `MERGE` is doing.
    pub merge_action: Option<CmdType>,
    /// The row of the plan whose part of the source is still to be seen to.
    pub pending: Option<Slot>,
    /// What it does to the rows, in the order the triggers before the statement run.
    pub events: Vec<TriggerOp>,
    /// Where its rows go for the triggers that name them, and those `ON CONFLICT DO UPDATE` changes.
    pub capture: Option<Capture>,
    pub conflict_capture: Option<Capture>,
    pub counts: Counts,
    /// The new rows that wait for others.
    pub together: Together,
    /// The rows to change or to take away that wait for others.
    pub changes: Changes,
    /// The row that a move to another partition has just added, with the place of its table.
    pub arrived: Option<(usize, Slot)>,
}

/// What it did, for `EXPLAIN ANALYZE`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Counts {
    /// The rows whose key was there, and those of them that did not meet the condition of `DO UPDATE`.
    pub conflicts: u64,
    pub filtered: u64,
    /// The rows a `MERGE` added, changed and deleted.
    pub merged: (u64, u64, u64),
    /// The rows of the plan that another transaction left without their match, and count as two in it.
    pub split: u64,
}

/// What came of changing a row or of taking it away.
pub(super) enum Tried {
    /// It is done, with what `RETURNING` gives.
    Done(Option<Slot>),
    /// Another transaction changed it: where it is now, and the lock it needs.
    Moved(RowId, RowLock),
    Deleted,
    /// Another transaction moved it to another partition.
    MovedAway,
    SelfModified,
}

/// A row about to be written: of the system columns only its table is known.
pub(super) fn unwritten(rel: &Relation, row: Row) -> SlotData {
    SlotData { row, system: Some(nowhere(rel.oid)) }
}

/// A row of a foreign table, with its `ctid` there.
pub(super) fn there(rel: &Relation, row: Row, place: Option<(u32, u16)>) -> Slot {
    Slot::with_system(row, System { ctid: place.unwrap_or(NOWHERE), ..nowhere(rel.oid) })
}

fn nowhere(table: Oid) -> System {
    System { id: RowId(Rc::from([])), ctid: NOWHERE, xmin: 0, xmax: 0, table, bare: false }
}

/// The error of a row that a function changed while the statement was about to.
#[cold]
pub(super) fn changed_by_trigger(what: &str) -> SqlError {
    let message = format!(
        "tuple to be {what} was already modified by an operation triggered by the current command"
    );
    SqlError::new(states::TRIGGERED_DATA_CHANGE_VIOLATION, message).hint(
        "Consider using an AFTER trigger instead of a BEFORE trigger to propagate changes to other rows.",
    )
}

impl Writer {
    pub fn new(operation: CmdType, targets: Vec<Target>, root: usize, recheck: Recheck) -> Writer {
        Writer {
            operation,
            action: OnConflictAction::OnconflictNone,
            can_set_tag: true,
            targets,
            root,
            result_tables: Vec::new(),
            recheck,
            place: None,
            routes: Routes::default(),
            template: None,
            merge_action: None,
            pending: None,
            events: Vec::new(),
            capture: None,
            conflict_capture: None,
            counts: Counts::default(),
            together: Together::default(),
            changes: Changes::default(),
            arrived: None,
        }
    }

    /// Counts a row for the tag of the statement.
    pub fn count(&self, es: &EState) {
        if self.can_set_tag {
            es.processed.set(es.processed.get() + 1);
        }
    }

    /// Notes that the statement wrote a row, and where it is now.
    pub fn note(&self, es: &EState, at: usize, id: &RowId, now: Option<&RowId>) {
        if self.action != OnConflictAction::OnconflictNone
            || self.operation == CmdType::CmdMerge
            || es.calls_out.get()
        {
            let row = (self.targets[at].rel.oid, id.clone());
            es.written.borrow_mut().insert(row, now.cloned());
        }
    }

    /// Notes where another transaction left a row before the statement took it, so that a second look at the first place finds
    /// what the statement did.
    pub fn follow(&self, es: &EState, at: usize, from: &RowId, to: &RowId) {
        if from != to {
            self.note(es, at, from, Some(to));
        }
    }

    /// Whether the statement wrote a row.
    pub fn wrote(&self, es: &EState, at: usize, id: &RowId) -> bool {
        es.written.borrow().contains_key(&(self.targets[at].rel.oid, id.clone()))
    }

    /// Whether the last change of a row the transaction itself changed is not of the statement, but of a trigger or of a
    /// function it called.
    pub fn changed_by_another(
        &self,
        s: &mut Session,
        es: &EState,
        at: usize,
        id: &RowId,
    ) -> SqlResult<bool> {
        let rel = &self.targets[at].rel;
        let mut last = id.clone();
        loop {
            let next = es.written.borrow().get(&(rel.oid, last.clone())).cloned();
            match next {
                None => return Ok(true),
                Some(None) => return Ok(false),
                Some(Some(now)) if now == last => break,
                Some(Some(now)) => last = now,
            }
        }
        let locked = s.store().lock(s, rel, &last, RowLock::KeyShare, WaitPolicy::Block)?;
        Ok(matches!(locked, WriteOutcome::SelfModified))
    }

    /// The row once it is written, with its system columns when something reads them.
    pub(super) fn written(
        &self,
        s: &mut Session,
        at: usize,
        id: &RowId,
        mut row: SlotData,
    ) -> SqlResult<Slot> {
        let target = &self.targets[at];
        row.system = Some(System { id: id.clone(), ..nowhere(target.rel.oid) });
        if target.reads_system {
            let found = s.store().fetch_latest(s, &target.rel, id)?;
            let found =
                found.ok_or_else(|| SqlError::internal("a row just written is not there"))?;
            let (table, id) = (target.rel.oid, found.id);
            row.system = Some(System { ctid: found.ctid, xmin: found.xmin, id, ..nowhere(table) });
        }
        Ok(Slot::from(row))
    }

    /// A row the transaction changes, takes away or holds, as `RETURNING` sees it.
    pub(super) fn held(&self, s: &mut Session, at: usize, row: &Slot) -> SqlResult<Slot> {
        let Some(system) = row.system.as_ref().filter(|_| self.targets[at].reads_system) else {
            return Ok(row.clone());
        };
        let system = System { xmax: s.txn().xid(s)?, ..system.clone() };
        Ok(Slot::with_system(row.row.clone(), system))
    }

    /// What `RETURNING` gives for a change (`ExecProcessReturning`).
    pub fn returned(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (old, new): (Option<&Slot>, Option<&Slot>),
    ) -> SqlResult<Option<Slot>> {
        let Some(returning) = &mut self.targets[at].returning else { return Ok(None) };
        let (old, new) = (old.map(|r| &**r), new.map(|r| &**r));
        let cx = Context {
            scan: new.or(old),
            outer: Some(plan),
            old,
            new,
            merge_action: self.merge_action,
            ..Context::new(es)
        };
        returning.slot(s, &cx, None).map(Some)
    }

    /// The error of a key that is there already.
    #[cold]
    pub(super) fn repeated(
        &self,
        s: &mut Session,
        at: usize,
        index: Oid,
        row: &Row,
        existing: Option<RowId>,
    ) -> SqlResult<SqlError> {
        let rel = self.targets[at].rel.clone();
        let existing = match existing {
            Some(id) => s.store().fetch_latest(s, &rel, &id)?,
            None => None,
        };
        duplicate(s, &rel, index, row, existing.as_ref().map(|e| &e.row))
    }

    /// Which conditions of the policies a new row meets: that of a changed row when it only moves to another partition.
    fn policies(&self) -> WCOKind {
        let command = match self.operation {
            CmdType::CmdMerge => self.merge_action,
            operation => Some(operation),
        };
        match command {
            Some(CmdType::CmdUpdate) => WCOKind::WcoRlsUpdateCheck,
            _ => WCOKind::WcoRlsInsertCheck,
        }
    }

    /// Adds a row of the table `at`, or of one of its partitions. `moved` is the row of that table it was, when it comes from
    /// another partition. Gives what `RETURNING` does.
    pub fn insert(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (row, moved): (Row, Option<Slot>),
    ) -> SqlResult<Option<Slot>> {
        let has_partitions = self.targets[at].rel.kind == pg_class::RELKIND_PARTITIONED_TABLE;
        let (at, row) = if has_partitions { self.route(s, es, at, row)? } else { (at, row) };
        let mut row = unwritten(&self.targets[at].rel, row);
        if !self.before_new_row(s, es, at, TriggerWhen::Before, (None, &mut row))? {
            return Ok(None);
        }
        let row = if self.targets[at].fires(TriggerWhen::InsteadOf, TriggerOp::Insert) {
            if !self.before_new_row(s, es, at, TriggerWhen::InsteadOf, (None, &mut row))? {
                return Ok(None);
            }
            Slot::from(row)
        } else if self.targets[at].foreign.is_some() {
            let Some(row) = self.insert_there(s, es, at, plan, row)? else { return Ok(None) };
            row
        } else {
            self.check_new_row(s, es, at, &mut row)?;
            if moved.is_none() {
                match self.leave(s, es, at, plan, (row, has_partitions))? {
                    Some(alone) => row = alone,
                    None => return Ok(None),
                }
            }
            let id = match self.place_row(s, es, at, plan, &row)? {
                Ok(id) => id,
                Err(returned) => return Ok(returned),
            };
            self.note(es, at, &id, Some(&id));
            let row = self.written(s, at, &id, row)?;
            self.as_routed(at, row, has_partitions)
        };
        self.follows(s, es, at, &row)?;
        self.arrived = moved.is_some().then(|| (at, row.clone()));
        self.targets[at].check_views(s, es, WCOKind::WcoViewCheck, &row)?;
        let moved = moved.map(|m| m.moved(self.targets[at].row_from_root(m.row.clone())));
        self.returned(s, es, at, plan, (moved.as_ref(), Some(&row)))
    }

    /// Completes a new row and checks that the table takes it.
    pub(super) fn check_new_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        row: &mut SlotData,
    ) -> SqlResult<()> {
        let policies = self.policies();
        let target = &mut self.targets[at];
        target.generate(s, es, false, row)?;
        target.check_views(s, es, policies, row)?;
        target.check_row(s, es, row)?;
        // The way to a partition already says that the row is one of its own, unless a trigger changed it.
        if (target.root.is_none() || target.fires(TriggerWhen::Before, TriggerOp::Insert))
            && !target.in_partition(s, es, row)?
        {
            return Err(target.partition_error(s, row)?);
        }
        Ok(())
    }

    /// Writes a new row and says where it is, or what `RETURNING` gives when its key was there and something else was done.
    pub(super) fn place_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        row: &SlotData,
    ) -> SqlResult<Result<RowId, Option<Slot>>> {
        let rel = self.targets[at].rel.clone();
        let mut arbiters = None;
        if let Some(conflict) = &mut self.targets[at].conflict {
            arbiters = Some(conflict.refusing(s, &rel)?);
        }
        self.targets[at].check_overlaps(s, &row.row)?;
        loop {
            s.check()?;
            match s.store().insert(s, &rel, &row.row, arbiters.as_deref())? {
                WriteOutcome::Done(id) => return Ok(Ok(id)),
                WriteOutcome::Duplicate { index, existing } => {
                    let conflict = self.targets[at].conflict.as_ref();
                    if !conflict.is_some_and(|c| c.takes(index)) {
                        return Err(self.repeated(s, at, index, &row.row, existing)?);
                    }
                    // Whoever held the key may be gone by now.
                    let Some(existing) = existing else { continue };
                    if let Some(returned) = self.on_conflict(s, es, at, plan, row, &existing)? {
                        return Ok(Err(returned));
                    }
                }
                _ => return Err(SqlError::internal("a new row was already there")),
            }
        }
    }

    /// What the plan gives for the last version of a row another transaction changed; `None` when the statement does not
    /// change it any more.
    pub fn again(
        &self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        found: &Slot,
    ) -> SqlResult<Option<Slot>> {
        let mut instead: HashMap<u32, Option<Slot>> =
            self.result_tables.iter().map(|rti| (*rti, None)).collect();
        instead.insert(self.targets[at].rti, Some(found.clone()));
        self.recheck.run(s, es, plan, instead)
    }

    /// The last version of a row another transaction moved, and what the plan gives for it.
    fn look_again(
        &self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (id, lock): (&RowId, RowLock),
    ) -> SqlResult<Option<(Slot, Slot)>> {
        if one_snapshot(s) {
            return Err(concurrent("update"));
        }
        let rel = &self.targets[at].rel;
        let found = match lock_row(s, rel, id, lock, WaitPolicy::Block)? {
            Locked::Row(found, _) => found,
            Locked::MovedAway => return Err(moved_away(s)),
            Locked::Deleted | Locked::SelfModified | Locked::WouldBlock => return Ok(None),
        };
        let found = Slot::stored(found, rel.oid);
        let plan = self.again(s, es, at, plan, &found)?;
        Ok(plan.map(|plan| (found, plan)))
    }

    /// The row an `UPDATE` leaves, from the one there is and the one the plan gives.
    pub fn assigned(&self, at: usize, old: &Slot, plan: &Slot) -> SqlResult<Row> {
        let target = &self.targets[at];
        let assignments = target
            .assignments
            .as_ref()
            .ok_or_else(|| SqlError::internal("an update without its columns"))?;
        Ok(assignments.row(&target.rel, &old.row, &plan.row))
    }

    /// Changes the row `old`, which is at `id`. Gives what `RETURNING` does.
    pub fn update(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (mut id, mut old, mut row): (RowId, Slot, Row),
    ) -> SqlResult<Option<Slot>> {
        loop {
            s.check()?;
            match self.try_update(s, es, at, plan, (&id, &old, row))? {
                Tried::Done(returned) => return Ok(returned),
                Tried::SelfModified => return self.already_changed(s, es, at, &id, "updated"),
                Tried::MovedAway => return Err(moved_away(s)),
                Tried::Deleted if one_snapshot(s) => return Err(concurrent("delete")),
                Tried::Deleted => return Ok(None),
                Tried::Moved(to, lock) => {
                    let Some((found, plan)) = self.look_again(s, es, at, plan, (&to, lock))? else {
                        return Ok(None);
                    };
                    row = self.assigned(at, &found, &plan)?;
                    self.follow(es, at, &id, &place(&found)?);
                    id = place(&found)?;
                    old = found;
                }
            }
        }
    }

    /// Changes a row once.
    pub fn try_update(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (id, old, row): (&RowId, &Slot, Row),
    ) -> SqlResult<Tried> {
        if let Some(tried) = self.lock_before(s, es, at, id, TriggerOp::Update)? {
            return Ok(tried);
        }
        let rel = self.targets[at].rel.clone();
        let mut new = unwritten(&rel, row);
        if !self.before_new_row(s, es, at, TriggerWhen::Before, (Some(old), &mut new))? {
            return Ok(Tried::Done(None));
        }
        if self.targets[at].fires(TriggerWhen::InsteadOf, TriggerOp::Update) {
            if !self.before_new_row(s, es, at, TriggerWhen::InsteadOf, (Some(old), &mut new))? {
                return Ok(Tried::Done(None));
            }
            return self.updated(s, es, at, plan, (old, &Slot::from(new)));
        }
        if self.targets[at].foreign.is_some() {
            return match self.update_there(s, es, at, plan, new)? {
                Some(new) => self.updated(s, es, at, plan, (old, &new)),
                None => Ok(Tried::Done(None)),
            };
        }
        let target = &mut self.targets[at];
        target.generate(s, es, true, &mut new)?;
        if !target.in_partition(s, es, &new)? {
            return self.move_row(s, es, at, plan, (id, old, new));
        }
        target.check_views(s, es, WCOKind::WcoRlsUpdateCheck, &new)?;
        target.check_row(s, es, &new)?;
        target.check_overlaps(s, &new.row)?;
        let sees = is_seen(s, es, &rel, id)?;
        let written = match s.store().update(s, &rel, id, &new.row, WaitPolicy::Block)? {
            WriteOutcome::Done(_) if !sees => return Err(concurrent("update")),
            WriteOutcome::Done(written) => written,
            WriteOutcome::Duplicate { index, existing } => {
                return Err(self.repeated(s, at, index, &new.row, existing)?);
            }
            WriteOutcome::SelfModified => return Ok(Tried::SelfModified),
            WriteOutcome::Deleted => return Ok(Tried::Deleted),
            WriteOutcome::MovedAway => return Ok(Tried::MovedAway),
            WriteOutcome::Updated(to) => return Ok(Tried::Moved(to, target.update_lock(s)?)),
            WriteOutcome::WouldBlock => {
                return Err(SqlError::internal("a write that waits did not wait"));
            }
        };
        self.changed(s, es, at, plan, ((id, old), (written, new)))
    }

    /// What follows the change of a row in its table: `written` is where it is now.
    pub(super) fn changed(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        ((id, old), (written, new)): ((&RowId, &Slot), (RowId, SlotData)),
    ) -> SqlResult<Tried> {
        self.note(es, at, id, Some(&written));
        self.note(es, at, &written, Some(&written));
        let mut row = self.written(s, at, &written, new)?;
        // The triggers and `ON CONFLICT` hold the row before it changes.
        if self.action == OnConflictAction::OnconflictUpdate
            || self.targets[at].fires(TriggerWhen::Before, TriggerOp::Update)
        {
            row = self.held(s, at, &row)?;
        }
        let old = self.held(s, at, old)?;
        self.updated(s, es, at, plan, (&old, &row))
    }

    /// What follows the change of a row.
    fn updated(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (old, new): (&Slot, &Slot),
    ) -> SqlResult<Tried> {
        self.count(es);
        self.counts.merged.1 += 1;
        self.after_update(s, es, at, (old, new))?;
        self.targets[at].check_views(s, es, WCOKind::WcoViewCheck, new)?;
        self.returned(s, es, at, plan, (Some(old), Some(new))).map(Tried::Done)
    }

    /// A row the transaction itself changed after the statement read it: it is left as it is when the statement did it, and is
    /// an error when it was one of its triggers or of its functions.
    fn already_changed(
        &self,
        s: &mut Session,
        es: &EState,
        at: usize,
        id: &RowId,
        what: &str,
    ) -> SqlResult<Option<Slot>> {
        if es.calls_out.get() && self.changed_by_another(s, es, at, id)? {
            return Err(changed_by_trigger(what));
        }
        Ok(None)
    }

    /// Takes a changed row out of its partition and puts it in the one it is of now.
    fn move_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (id, old, new): (&RowId, &Slot, SlotData),
    ) -> SqlResult<Tried> {
        if self.action == OnConflictAction::OnconflictUpdate {
            let detail =
                "The result tuple would appear in a different partition than the original tuple.";
            return Err(SqlError::unsupported("invalid ON UPDATE specification").detail(detail));
        }
        // The statement names the partition itself.
        if at == self.root {
            return Err(self.targets[at].partition_error(s, &new)?);
        }
        match self.remove(s, es, at, (id, Some(old)), true)? {
            None => return Ok(Tried::Done(None)),
            Some(Tried::Done(_)) => {}
            Some(other) => return Ok(other),
        }
        let old = self.held(s, at, old)?;
        let target = &self.targets[at];
        let row = target.row_to_root(new.row);
        let old = old.moved(target.row_to_root(old.row.clone()));
        self.arrived = None;
        let returned = self.insert(s, es, self.root, plan, (row, Some(old.clone())))?;
        if let Some((to, new)) = self.arrived.take() {
            self.after_move(s, es, (at, &old), (to, &new))?;
        }
        self.counts.merged.1 += 1;
        Ok(Tried::Done(returned))
    }

    /// Takes a row away with its triggers; `None` when one of them leaves it. `moves` says that it goes to another partition.
    pub(super) fn remove(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        (id, old): (&RowId, Option<&Slot>),
        moves: bool,
    ) -> SqlResult<Option<Tried>> {
        if let Some(tried) = self.lock_before(s, es, at, id, TriggerOp::Delete)? {
            return Ok(Some(tried));
        }
        if !self.before_old_row(s, es, at, TriggerWhen::Before, old)? {
            return Ok(None);
        }
        if self.targets[at].fires(TriggerWhen::InsteadOf, TriggerOp::Delete) {
            if !self.before_old_row(s, es, at, TriggerWhen::InsteadOf, old)? {
                return Ok(None);
            }
        } else {
            match self.take_away(s, es, at, id, moves)? {
                Tried::Done(_) => {}
                other => return Ok(Some(other)),
            }
        }
        if moves {
            self.after_delete(s, es, at, old, moves)?;
        } else {
            self.gone(s, es, at, old)?;
        }
        Ok(Some(Tried::Done(None)))
    }

    /// What follows a row that was taken away.
    pub(super) fn gone(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        old: Option<&Slot>,
    ) -> SqlResult<()> {
        self.count(es);
        self.counts.merged.2 += 1;
        self.after_delete(s, es, at, old, false)
    }

    /// Takes a row away and nothing else. `moves` says that it goes to another partition.
    fn take_away(
        &mut self,
        s: &mut Session,
        es: &EState,
        at: usize,
        id: &RowId,
        moves: bool,
    ) -> SqlResult<Tried> {
        let rel = self.targets[at].rel.clone();
        let sees = is_seen(s, es, &rel, id)?;
        let outcome = if moves {
            s.store().move_away(s, &rel, id, WaitPolicy::Block)?
        } else {
            s.store().delete(s, &rel, id, WaitPolicy::Block)?
        };
        Ok(match outcome {
            WriteOutcome::Done(_) if !sees => return Err(concurrent("update")),
            WriteOutcome::Done(_) => {
                self.note(es, at, id, None);
                Tried::Done(None)
            }
            WriteOutcome::SelfModified => Tried::SelfModified,
            WriteOutcome::Deleted => Tried::Deleted,
            WriteOutcome::MovedAway => Tried::MovedAway,
            WriteOutcome::Updated(to) => Tried::Moved(to, RowLock::Update),
            WriteOutcome::Duplicate { .. } | WriteOutcome::WouldBlock => {
                return Err(SqlError::internal("a row could not be taken away"));
            }
        })
    }

    /// Takes away the row at `id`. Gives what `RETURNING` does.
    pub fn delete(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (mut id, mut old): (RowId, Option<Slot>),
    ) -> SqlResult<Option<Slot>> {
        if self.targets[at].foreign.is_some() {
            return self.delete_foreign(s, es, at, plan, old.as_ref());
        }
        if old.is_none() && self.needs_deleted(at) {
            old = self.read(s, at, &id)?;
        }
        loop {
            s.check()?;
            match self.try_delete(s, es, at, plan, (&id, old.as_ref()))? {
                Tried::Done(returned) => return Ok(returned),
                Tried::SelfModified => return self.already_changed(s, es, at, &id, "deleted"),
                Tried::MovedAway => return Err(moved_away(s)),
                Tried::Deleted if one_snapshot(s) => return Err(concurrent("delete")),
                Tried::Deleted => return Ok(None),
                Tried::Moved(to, lock) => {
                    let Some((found, _)) = self.look_again(s, es, at, plan, (&to, lock))? else {
                        return Ok(None);
                    };
                    self.follow(es, at, &id, &place(&found)?);
                    id = place(&found)?;
                    old = Some(found);
                }
            }
        }
    }

    /// Takes a row of another place away with its triggers.
    fn delete_foreign(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        old: Option<&Slot>,
    ) -> SqlResult<Option<Slot>> {
        if !self.before_old_row(s, es, at, TriggerWhen::Before, old)? {
            return Ok(None);
        }
        let Some(gone) = self.delete_there(s, at, plan)? else { return Ok(None) };
        self.count(es);
        self.counts.merged.2 += 1;
        self.after_delete(s, es, at, old, false)?;
        self.returned(s, es, at, plan, (Some(&gone), None))
    }

    /// Takes a row away once.
    pub fn try_delete(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (id, old): (&RowId, Option<&Slot>),
    ) -> SqlResult<Tried> {
        match self.remove(s, es, at, (id, old), false)? {
            None => return Ok(Tried::Done(None)),
            Some(Tried::Done(_)) => {}
            Some(other) => return Ok(other),
        }
        if self.targets[at].returning.is_none() {
            return Ok(Tried::Done(None));
        }
        let message = "failed to fetch deleted tuple for DELETE RETURNING";
        let old = old.ok_or_else(|| SqlError::internal(message))?;
        let old = self.held(s, at, old)?;
        self.returned(s, es, at, plan, (Some(&old), None)).map(Tried::Done)
    }

    /// The row at `id` as the statement reads it.
    pub fn read(&self, s: &mut Session, at: usize, id: &RowId) -> SqlResult<Option<Slot>> {
        let rel = &self.targets[at].rel;
        Ok(s.store().fetch(s, rel, id)?.map(|row| Slot::stored(row, rel.oid)))
    }
}

/// Where a row read from its table is.
pub(super) fn place(row: &Slot) -> SqlResult<RowId> {
    let system = row.system.as_ref();
    system.map(|y| y.id.clone()).ok_or_else(|| SqlError::internal("a row of no table"))
}

/// Whether the snapshot of the transaction sees the version of a row that the statement does, when it has to.
fn is_seen(s: &mut Session, es: &EState, rel: &Rc<Relation>, id: &RowId) -> SqlResult<bool> {
    let Some(snapshot) = &es.crosscheck else { return Ok(true) };
    let Some(current) = s.store().fetch(s, rel, id)? else { return Ok(true) };
    let txn = s.txn();
    txn.push_snapshot(s, snapshot.clone());
    let found = s.store().fetch(s, rel, id);
    txn.pop_snapshot(s);
    Ok(found?.is_some_and(|row| row.xmin == current.xmin))
}
