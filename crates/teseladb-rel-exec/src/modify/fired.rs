//! The triggers around the writes of a statement. Translated from `fireBSTriggers`, `fireASTriggers`,
//! `ExecSetupTransitionCaptureState` and the prologues and epilogues of the writes of executor/nodeModifyTable.c, and
//! `GetTupleForTrigger` of commands/trigger.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::{RowId, RowLock, WaitPolicy, WriteOutcome};
use teseladb_rel_core::trigger::{TriggerOp, TriggerWhen};
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::partition::partition_ancestors;
use teseladb_rel_nodes::{Bitmapset, CmdType};

use super::describe::FIRST_COLUMN;
use super::foreign::{not_captured, send_waiting};
use super::target::{Target, columns_of, generation};
use super::write::{Tried, Writer, changed_by_trigger};
use crate::state::{EState, Slot, SlotData};
use crate::trigger::{Capture, Changed, Firing};

impl Target {
    /// Finds the triggers of the table.
    pub fn load_triggers(&mut self, s: &mut Session, es: &EState) -> SqlResult<()> {
        let firing = Firing::new(s, self.rel.clone())?;
        es.calls_out.set(es.calls_out.get() || !firing.is_empty());
        self.firing = (!firing.is_empty()).then_some(firing);
        Ok(())
    }

    /// Whether some trigger runs for each row at a moment.
    pub fn fires(&self, when: TriggerWhen, op: TriggerOp) -> bool {
        self.firing.as_ref().is_some_and(|f| f.any(when, op))
    }

    /// The columns an update changes, with those worked out from them (`ExecGetAllUpdatedCols`).
    fn changed_columns(&mut self, s: &mut Session) -> SqlResult<Rc<Bitmapset>> {
        if let Some(columns) = &self.changed {
            return Ok(columns.clone());
        }
        // A trigger can change any column.
        let any = self.fires(TriggerWhen::Before, TriggerOp::Update);
        let mut columns = self.updated.clone();
        for (at, column) in self.rel.desc.attributes.iter().enumerate() {
            if column.generated == 0 {
                continue;
            }
            if any || columns_of(&generation(s, &self.rel, at)?).overlaps(&self.updated) {
                columns.insert((at as i32 + 1 + FIRST_COLUMN) as usize);
            }
        }
        let columns = Rc::new(columns);
        self.changed = Some(columns.clone());
        Ok(columns)
    }

    fn columns_for(&mut self, s: &mut Session, op: TriggerOp) -> SqlResult<Rc<Bitmapset>> {
        if op == TriggerOp::Update { self.changed_columns(s) } else { Ok(Rc::default()) }
    }
}

impl Writer {
    /// Where the rows of an event go, for the triggers that name them.
    fn capture(&self, op: TriggerOp) -> Option<&Capture> {
        // The rows `ON CONFLICT DO UPDATE` changes.
        let adds = self.operation == CmdType::CmdInsert && op == TriggerOp::Update;
        if adds { self.conflict_capture.as_ref() } else { self.capture.as_ref() }
    }

    /// Whether some trigger names the rows of an event.
    pub fn is_captured(&self, op: TriggerOp) -> bool {
        self.capture(op).is_some_and(|c| c.keeps(op))
    }

    /// Fails when a trigger wants a row that is in another place.
    fn check_capture(&self, at: usize, op: TriggerOp) -> SqlResult<()> {
        if self.targets[at].foreign.is_some() && self.is_captured(op) {
            return Err(not_captured());
        }
        Ok(())
    }

    /// Whether something reads the row a delete takes away.
    pub fn needs_deleted(&self, at: usize) -> bool {
        use TriggerWhen::{After, Before, InsteadOf};
        let target = &self.targets[at];
        target.returning.is_some()
            || [Before, After, InsteadOf].iter().any(|w| target.fires(*w, TriggerOp::Delete))
            || self.capture(TriggerOp::Delete).is_some_and(|c| c.keeps_old(TriggerOp::Delete))
    }

    /// Runs the triggers before the statement.
    pub fn start(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let (operation, target) = (self.operation, &self.targets[self.root]);
        let relation = target.rel.oid;
        let Some(firing) = &target.firing else { return Ok(()) };
        self.capture = Capture::new(s, &firing.triggers, relation, operation)?;
        if operation == CmdType::CmdInsert && self.events.contains(&TriggerOp::Update) {
            let update = CmdType::CmdUpdate;
            self.conflict_capture = Capture::new(s, &firing.triggers, relation, update)?;
        }
        for op in self.events.clone() {
            let target = &mut self.targets[self.root];
            let columns = target.columns_for(s, op)?;
            if let Some(firing) = &mut target.firing {
                firing.before_statement(s, es, op, &columns)?;
            }
        }
        Ok(())
    }

    /// Leaves those after the statement for its end.
    pub fn end(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        for op in self.events.clone().into_iter().rev() {
            let target = &mut self.targets[self.root];
            if target.firing.is_none() {
                return Ok(());
            }
            let columns = target.columns_for(s, op)?;
            let firing = target.firing.take();
            let change = Changed {
                op,
                old: None,
                new: None,
                columns: &columns,
                recheck: &[],
                capture: self.capture(op),
                moves: false,
            };
            if let Some(mut firing) = firing {
                firing.after_statement(s, es, change)?;
                self.targets[self.root].firing = Some(firing);
            }
        }
        Ok(())
    }

    /// Locks a row before the triggers that run ahead of its change. Gives what came of it when it cannot be changed as it is.
    pub fn lock_before(
        &self,
        s: &mut Session,
        es: &EState,
        at: usize,
        id: &RowId,
        op: TriggerOp,
    ) -> SqlResult<Option<Tried>> {
        let target = &self.targets[at];
        if target.foreign.is_some() || !target.fires(TriggerWhen::Before, op) {
            return Ok(None);
        }
        let lock = if op == TriggerOp::Update { target.update_lock(s)? } else { RowLock::Update };
        Ok(match s.store().lock(s, &target.rel, id, lock, WaitPolicy::Block)? {
            WriteOutcome::Done(_) => None,
            WriteOutcome::Updated(to) => Some(Tried::Moved(to, lock)),
            WriteOutcome::Deleted => Some(Tried::Deleted),
            WriteOutcome::MovedAway => Some(Tried::MovedAway),
            WriteOutcome::SelfModified if self.changed_by_another(s, es, at, id)? => {
                return Err(changed_by_trigger("updated"));
            }
            WriteOutcome::SelfModified => Some(Tried::SelfModified),
            WriteOutcome::Duplicate { .. } | WriteOutcome::WouldBlock => {
                return Err(SqlError::internal("a row could not be locked for its triggers"));
            }
        })
    }

    /// Runs the triggers before or in place of a new row, or of a change of the row `old`. `false` when they leave it out.
    pub fn before_new_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        when: TriggerWhen,
        (old, new): (Option<&SlotData>, &mut SlotData),
    ) -> SqlResult<bool> {
        let op = if old.is_some() { TriggerOp::Update } else { TriggerOp::Insert };
        if !self.targets[at].fires(when, op) {
            return Ok(true);
        }
        if when == TriggerWhen::Before {
            send_waiting(s, es)?;
        }
        let target = &mut self.targets[at];
        let columns = target.columns_for(s, op)?;
        let Some(mut firing) = target.firing.take() else { return Ok(true) };
        let mut is_of = |s: &mut Session, row: &SlotData| target.in_partition(s, es, row);
        let goes = firing.on_new_row(s, es, when, &columns, (old, new), &mut is_of);
        target.firing = Some(firing);
        goes
    }

    /// Runs the triggers before or in place of taking a row away. `false` when they leave it.
    pub fn before_old_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        when: TriggerWhen,
        old: Option<&Slot>,
    ) -> SqlResult<bool> {
        if !self.targets[at].fires(when, TriggerOp::Delete) {
            return Ok(true);
        }
        if when == TriggerWhen::Before {
            send_waiting(s, es)?;
        }
        let target = &mut self.targets[at];
        let old = old.ok_or_else(|| SqlError::internal("failed to fetch tuple for trigger"))?;
        match &mut target.firing {
            Some(firing) => firing.on_old_row(s, es, when, old),
            None => Ok(true),
        }
    }

    /// Leaves the triggers after a new row for the end of the statement.
    pub fn after_insert(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        new: &Slot,
    ) -> SqlResult<()> {
        // For the triggers that name the rows, one that comes from another partition was changed.
        let moves = self.operation == CmdType::CmdUpdate;
        let op = if moves { TriggerOp::Update } else { TriggerOp::Insert };
        self.check_capture(at, op)?;
        if let Some(capture) = self.capture(op) {
            capture.add_new(op, || self.targets[at].row_to_root(new.row.clone()));
        }
        self.after_row(s, es, at, TriggerOp::Insert, (None, Some(new)), false)
    }

    /// Leaves the triggers after the change of a row for the end of the statement.
    pub fn after_update(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        (old, new): (&Slot, &Slot),
    ) -> SqlResult<()> {
        let op = TriggerOp::Update;
        self.check_capture(at, op)?;
        if let Some(capture) = self.capture(op) {
            capture.add_old(op, || self.targets[at].row_to_root(old.row.clone()));
            capture.add_new(op, || self.targets[at].row_to_root(new.row.clone()));
        }
        self.after_row(s, es, at, op, (Some(old), Some(new)), false)
    }

    /// Leaves the triggers after a row that is gone for the end of the statement. `moves` says that it goes to another
    /// partition.
    pub fn after_delete(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        old: Option<&Slot>,
        moves: bool,
    ) -> SqlResult<()> {
        let op = if self.operation == CmdType::CmdUpdate {
            TriggerOp::Update
        } else {
            TriggerOp::Delete
        };
        self.check_capture(at, op)?;
        let Some(old) = old else { return Ok(()) };
        if let Some(capture) = self.capture(op) {
            capture.add_old(op, || self.targets[at].row_to_root(old.row.clone()));
        }
        self.after_row(s, es, at, TriggerOp::Delete, (Some(old), None), moves)
    }

    /// Leaves the triggers of the table the statement names after a row of it that went from one partition to another
    /// (`ExecCrossPartitionUpdateForeignKey`). `old` is already a row of that table.
    pub fn after_move(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        (from, old): (usize, &Slot),
        (to, new): (usize, &Slot),
    ) -> SqlResult<()> {
        let source = &self.targets[from];
        if !source.fires(TriggerWhen::After, TriggerOp::Update) {
            return Ok(());
        }
        let (source, root) = (source.rel.oid, self.targets[self.root].rel.clone());
        for table in partition_ancestors(s, source)? {
            if table == root.oid {
                break;
            }
            let rel = s.relation(table)?;
            if Firing::new(s, rel.clone())?.is_referenced_itself() {
                return Err(between_partitions(&rel, &root));
            }
        }
        let new = new.moved(self.targets[to].row_to_root(new.row.clone()));
        self.after_row(s, es, self.root, TriggerOp::Update, (Some(old), Some(&new)), true)
    }

    fn after_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        op: TriggerOp,
        (old, new): (Option<&Slot>, Option<&Slot>),
        moves: bool,
    ) -> SqlResult<()> {
        let target = &mut self.targets[at];
        if !target.fires(TriggerWhen::After, op) {
            return Ok(());
        }
        let columns = target.columns_for(s, op)?;
        let Some(mut firing) = target.firing.take() else { return Ok(()) };
        let mut recheck = Vec::new();
        // The rows of a table with partitions are in them, and so are its keys.
        if let Some(place) = new.and_then(|r| r.system.as_ref()).filter(|_| !moves) {
            for index in firing.deferred_indexes(op) {
                if s.store().check_unique(s, &target.rel, index, &place.id)?.is_some() {
                    recheck.push(index);
                }
            }
        }
        let capture = if moves { None } else { self.capture(op) };
        let recheck = &recheck;
        let change = Changed { op, old, new, columns: &columns, recheck, capture, moves };
        let done = firing.after_row(s, es, change);
        self.targets[at].firing = Some(firing);
        done
    }
}

#[cold]
fn between_partitions(above: &Relation, root: &Relation) -> SqlError {
    let message = "cannot move tuple across partitions when a non-root ancestor of the source partition is directly referenced in a foreign key";
    let (above, root) = (&above.name, &root.name);
    SqlError::unsupported(message)
        .detail(format!(
            "A foreign key points to ancestor \"{above}\" but not the root ancestor \"{root}\"."
        ))
        .hint(format!("Consider defining the foreign key on table \"{root}\"."))
}
