//! The changes of rows that wait to be written together: those of an `UPDATE`, a `DELETE`, a `MERGE` and an `INSERT` with
//! `ON CONFLICT`. The reference writes each where it is in memory; here each write waits for the log, so that many go in one.
//!
//! What a change does is worked out from the rows as the statement sees them. When the changes cannot be made together —
//! another transaction changed one of the rows, two are of the same one, a key is repeated — each goes by itself, as if none
//! had waited.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::services::{Change, RowId};
use teseladb_rel_core::trigger::{TriggerOp, TriggerWhen};
use teseladb_rel_core::{Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::pipeline::MOST_WAITING;
use teseladb_rel_nodes::{CmdType, WCOKind};

use super::together::{MOST_BYTES, size};
use super::write::{Writer, unwritten};
use crate::state::{EState, Slot, SlotData};

/// How many rows wait the first time, before it is known how large they are, and by how much more each time after it.
const FIRST_ROWS: usize = 32;
const GROWTH: usize = 4;

/// The rows of the plan that wait, all of one table, with the place of the row each is of. A row of a `MERGE` may be of none.
pub(super) struct Changes {
    at: usize,
    rows: Vec<(Slot, Option<RowId>)>,
    /// How many may wait now.
    most: usize,
}

impl Default for Changes {
    fn default() -> Changes {
        Changes { at: 0, rows: Vec::new(), most: FIRST_ROWS }
    }
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// What a change does to the table.
pub(super) enum Does {
    /// It adds a row, that may come through the table with partitions.
    Add(SlotData, bool),
    /// The row at a place has other values.
    Change(RowId, Slot, SlotData),
    /// The row at a place goes.
    Remove(RowId, Option<Slot>),
}

/// What came of working a change out.
pub(super) enum Settled {
    Does(Does),
    Nothing,
    /// It has to be made by itself, after those before it.
    Alone,
}

/// What a change is worked out from again, when it goes by itself.
pub(super) enum Origin {
    /// What it does is all there is.
    Done,
    /// A new row whose key was there, and whether it came through the table with partitions.
    Conflict(SlotData, bool),
    /// The row of the target of a `MERGE`.
    Match(RowId),
}

/// A change that is checked and can be made.
pub(super) struct Ready {
    pub plan: Slot,
    pub from: Origin,
    pub does: Does,
}

impl Ready {
    fn change(&self) -> Change {
        match &self.does {
            Does::Add(row, _) => Change::Insert(row.row.clone()),
            Does::Change(id, _, new) => Change::Update(id.clone(), new.row.clone()),
            Does::Remove(id, _) => Change::Delete(id.clone()),
        }
    }
}

impl Writer {
    /// Whether the rows of a table can change some at a time: nothing runs, checks or gives each of them as it changes.
    fn changes_together(&mut self, at: usize) -> bool {
        use TriggerOp::{Delete, Insert, Update};
        let ops = match self.operation {
            CmdType::CmdUpdate => &[Update][..],
            CmdType::CmdDelete => &[Delete][..],
            // Its new rows go to one table.
            CmdType::CmdMerge if self.targets.len() == 1 => &[Insert, Update, Delete][..],
            _ => return false,
        };
        if !self.together.allowed {
            return false;
        }
        let target = &mut self.targets[at];
        if let Some(known) = target.together {
            return known;
        }
        let each = target.foreign.is_some()
            || target.is_view()
            || target.rel.kind == pg_class::RELKIND_PARTITIONED_TABLE
            || target.returning.is_some()
            || target.reads_system
            || ops.iter().any(|op| target.fires(TriggerWhen::Before, *op))
            || ops.iter().any(|op| target.fires(TriggerWhen::InsteadOf, *op))
            || target.checks_see
            || target.options.iter().any(|(option, _)| option.kind == WCOKind::WcoViewCheck);
        target.together = Some(!each);
        !each
    }

    /// Leaves the change of a row to be made with others. `false` when it has to go by itself.
    pub fn leave_change(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        (plan, id): (&Slot, Option<&RowId>),
    ) -> SqlResult<bool> {
        let together = self.changes_together(at);
        if !together || self.changes.at != at {
            self.write_changes(s, es)?;
        }
        if !together {
            return Ok(false);
        }
        self.changes.at = at;
        self.changes.rows.push((plan.clone(), id.cloned()));
        if self.changes.rows.len() >= self.changes.most {
            self.write_changes(s, es)?;
        }
        Ok(true)
    }

    /// Makes the changes that wait.
    pub fn write_changes(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let (at, rows) = (self.changes.at, std::mem::take(&mut self.changes.rows));
        if rows.is_empty() {
            return Ok(());
        }
        let count = rows.len();
        let mut olds = Vec::new().into_iter();
        if self.operation != CmdType::CmdDelete || self.needs_deleted(at) {
            let ids: Vec<_> = rows.iter().filter_map(|(_, id)| id.clone()).collect();
            olds = self.seen(s, at, &ids)?.into_iter();
        }
        let mut bytes = 0;
        let mut ready = Vec::with_capacity(count);
        for (plan, id) in rows {
            s.check()?;
            let old = if id.is_some() { olds.next().flatten() } else { None };
            bytes += old.as_ref().map_or(0, |old| size(&old.row));
            match self.settle(s, es, at, &plan, (id.clone(), old)) {
                Ok(Settled::Nothing) => {}
                Ok(Settled::Does(does)) => {
                    if let Does::Add(new, _) | Does::Change(_, _, new) = &does {
                        bytes += size(&new.row);
                    }
                    let from = match id {
                        Some(id) if self.operation == CmdType::CmdMerge => Origin::Match(id),
                        _ => Origin::Done,
                    };
                    ready.push(Ready { plan, from, does });
                }
                Ok(Settled::Alone) => {
                    self.make(s, es, at, std::mem::take(&mut ready))?;
                    self.by_itself(s, es, at, (&plan, id))?;
                }
                // Those before it go first.
                Err(error) => {
                    self.make(s, es, at, ready)?;
                    return Err(error);
                }
            }
        }
        let fit = MOST_BYTES / (bytes / count).max(1);
        self.changes.most = fit.clamp(1, MOST_WAITING.min(self.changes.most * GROWTH));
        self.make(s, es, at, ready)
    }

    /// The rows at some places as the statement sees them.
    pub(super) fn seen(
        &self,
        s: &mut Session,
        at: usize,
        ids: &[RowId],
    ) -> SqlResult<Vec<Option<Slot>>> {
        let rel = &self.targets[at].rel;
        let found = s.store().fetch_many(s, rel, ids, None)?;
        Ok(found.into_iter().map(|row| row.map(|row| Slot::stored(row, rel.oid))).collect())
    }

    /// What the statement does for a row of the plan.
    fn settle(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (id, old): (Option<RowId>, Option<Slot>),
    ) -> SqlResult<Settled> {
        let id = match (self.operation, id) {
            (CmdType::CmdMerge, None) => return self.settle_not_matched(s, es, plan),
            (CmdType::CmdMerge, Some(id)) => return self.settle_matched(s, es, plan, (id, old)),
            (CmdType::CmdDelete, Some(id)) => return Ok(Settled::Does(Does::Remove(id, old))),
            (_, Some(id)) => id,
            (_, None) => return Err(SqlError::internal("a row to change is in no place")),
        };
        let old = old.ok_or_else(|| SqlError::internal("failed to fetch tuple being updated"))?;
        let row = self.assigned(at, &old, plan)?;
        self.settle_change(s, es, at, (id, old, row))
    }

    /// The change of a row, once the table takes what it leaves. It goes by itself when it is of another partition.
    pub(super) fn settle_change(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        (id, old, row): (RowId, Slot, Row),
    ) -> SqlResult<Settled> {
        let target = &mut self.targets[at];
        let mut new = unwritten(&target.rel, row);
        target.generate(s, es, true, &mut new)?;
        if !target.in_partition(s, es, &new)? {
            return Ok(Settled::Alone);
        }
        target.check_views(s, es, WCOKind::WcoRlsUpdateCheck, &new)?;
        target.check_row(s, es, &new)?;
        target.check_overlaps(s, &new.row)?;
        Ok(Settled::Does(Does::Change(id, old, new)))
    }

    /// Does what the statement says for a row of the plan and nothing else.
    fn by_itself(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        (plan, id): (&Slot, Option<RowId>),
    ) -> SqlResult<()> {
        if self.operation == CmdType::CmdMerge {
            self.merge(s, es, plan, id.map(|id| (at, id, None)))?;
            if let Some(plan) = self.pending.take() {
                self.merge_not_matched(s, es, &plan)?;
            }
            return Ok(());
        }
        let id = id.ok_or_else(|| SqlError::internal("a row to change is in no place"))?;
        if self.operation == CmdType::CmdDelete {
            return self.delete(s, es, at, plan, (id, None)).map(drop);
        }
        let old = self.read(s, at, &id)?;
        let old = old.ok_or_else(|| SqlError::internal("failed to fetch tuple being updated"))?;
        let row = self.assigned(at, &old, plan)?;
        self.update(s, es, at, plan, (id, old, row)).map(drop)
    }

    /// Makes changes together, or one by one when they cannot be.
    pub(super) fn make(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        ready: Vec<Ready>,
    ) -> SqlResult<()> {
        let changes: Vec<Change> = ready.iter().map(Ready::change).collect();
        let rel = self.targets[at].rel.clone();
        let made = if changes.len() > 1 { s.store().change_all(s, &rel, &changes)? } else { None };
        let Some(ids) = made else {
            return ready.into_iter().try_for_each(|one| self.make_one(s, es, at, one));
        };
        for (now, Ready { plan, from, does }) in ids.into_iter().zip(ready) {
            match does {
                Does::Add(row, routed) => {
                    self.added(s, es, at, &now, (row, routed))?;
                    self.counts.merged.0 += 1;
                }
                Does::Change(id, old, new) => {
                    self.changed(s, es, at, &plan, ((&id, &old), (now, new)))?;
                }
                Does::Remove(id, old) => {
                    self.note(es, at, &id, None);
                    self.gone(s, es, at, old.as_ref())?;
                }
            }
            self.counts.conflicts += u64::from(matches!(from, Origin::Conflict(..)));
        }
        Ok(())
    }

    fn make_one(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        Ready { plan, from, does }: Ready,
    ) -> SqlResult<()> {
        match (from, does) {
            (Origin::Match(id), _) => self.by_itself(s, es, at, (&plan, Some(id))),
            (Origin::Conflict(row, routed), _) => self.add_one(s, es, at, &plan, (row, routed)),
            (Origin::Done, Does::Add(row, routed)) => {
                self.counts.merged.0 += 1;
                self.add_one(s, es, at, &plan, (row, routed))
            }
            (Origin::Done, Does::Change(id, old, new)) => {
                self.update(s, es, at, &plan, (id, old, new.row)).map(drop)
            }
            (Origin::Done, Does::Remove(id, old)) => {
                self.delete(s, es, at, &plan, (id, old)).map(drop)
            }
        }
    }

    /// Adds a row that is checked, or does what the statement says when its key is there.
    pub(super) fn add_one(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (row, routed): (SlotData, bool),
    ) -> SqlResult<()> {
        if let Ok(id) = self.place_row(s, es, at, plan, &row)? {
            self.added(s, es, at, &id, (row, routed))?;
        }
        Ok(())
    }

    /// What follows a new row, once it is in its table.
    pub(super) fn added(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        id: &RowId,
        (row, routed): (SlotData, bool),
    ) -> SqlResult<()> {
        self.note(es, at, id, Some(id));
        let row = self.written(s, at, id, row)?;
        let row = self.as_routed(at, row, routed);
        self.follows(s, es, at, &row)
    }

    /// What follows a new row, whatever took it.
    pub(super) fn follows(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        row: &Slot,
    ) -> SqlResult<()> {
        self.count(es);
        self.after_insert(s, es, at, row)
    }
}
