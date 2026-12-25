//! The changes that come from another server. Translated from `ExecSimpleRelationInsert`, `ExecSimpleRelationUpdate` and
//! `ExecSimpleRelationDelete` of executor/execReplication.c of the reference (see NOTICE).
//!
//! In the reference a key that is there already is found after the row is written, and the change fails; here the store
//! refuses the row, and the rows in its way are given to whoever applies the change, who reports them.

mod find;
mod identity;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_rel_core::services::{StoredRow, WaitPolicy, WriteOutcome};
use teseladb_rel_core::trigger::{TriggerOp, TriggerWhen};
use teseladb_rel_core::{Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, CmdType, Node};

pub use find::{Conflicting, find_by_index, find_by_scan};
pub(crate) use identity::check_command_identity;
pub use identity::{Publications, Published, Publishing, check_subscription_target};

use super::describe::FIRST_COLUMN;
use super::recheck::Recheck;
use super::target::Target;
use super::write::{Tried, Writer, unwritten};
use crate::state::{EState, Slot, SlotData};
use crate::trigger;

/// The place of the only table.
const TABLE: usize = 0;

/// What came of a change.
#[derive(Clone, Debug)]
#[must_use]
pub enum Applied {
    /// It is written.
    Done,
    /// A trigger left it out.
    Skipped,
    /// It is not written: these rows have its key in some index. The change is an error for whoever applies it.
    Conflicts(Vec<Conflicting>),
}

/// A table ready for the changes of another server. Whoever makes it checked the table and its privileges.
pub struct ReplicaWriter {
    es: Rc<EState>,
    writer: Writer,
    /// The depth of its triggers.
    query: usize,
}

impl ReplicaWriter {
    /// Gets a table ready.
    pub fn new(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<ReplicaWriter> {
        let es = Rc::new(EState::new(Rc::default(), Rc::new([])));
        let mut target = Target::over(rel.clone(), 1, Bitmapset::default(), Bitmapset::default());
        target.load_triggers(s, &es)?;
        let recheck = Recheck::new(Node::Null, Vec::new());
        let writer = Writer::new(CmdType::CmdInsert, vec![target], TABLE, recheck);
        Ok(ReplicaWriter { es, writer, query: trigger::begin(s)? })
    }

    /// The partition of the table that a row goes to, and the row as one of that partition: `ExecFindPartition`.
    pub fn partition(&mut self, s: &mut Session, row: Row) -> SqlResult<(Rc<Relation>, Row)> {
        let (at, row) = self.writer.route(s, &self.es, TABLE, row)?;
        Ok((self.writer.targets[at].rel.clone(), row))
    }

    /// Adds a row.
    pub fn insert(&mut self, s: &mut Session, row: &Row) -> SqlResult<Applied> {
        let rel = self.writer.targets[TABLE].rel.clone();
        check_command_identity(s, &rel, CmdType::CmdInsert)?;
        let mut new = unwritten(&rel, row.clone());
        let when = TriggerWhen::Before;
        if !self.writer.before_new_row(s, &self.es, TABLE, when, (None, &mut new))? {
            return Ok(Applied::Skipped);
        }
        self.check(s, &mut new, false)?;
        self.writer.targets[TABLE].check_overlaps(s, &new.row)?;
        let id = loop {
            s.check()?;
            match s.store().insert(s, &rel, &new.row, None)? {
                WriteOutcome::Done(id) => break id,
                refused => {
                    let found = self.conflicts(s, &new, None, refused)?;
                    if !found.is_empty() {
                        return Ok(Applied::Conflicts(found));
                    }
                }
            }
        };
        let row = self.writer.written(s, TABLE, &id, new)?;
        self.writer.after_insert(s, &self.es, TABLE, &row)?;
        Ok(Applied::Done)
    }

    /// Changes the row `old`, which is locked, into `row`. `columns` are those the other server sent, for the triggers and the
    /// lock that depend on them.
    pub fn update(
        &mut self,
        s: &mut Session,
        old: &StoredRow,
        row: &Row,
        columns: &[i16],
    ) -> SqlResult<Applied> {
        let target = &mut self.writer.targets[TABLE];
        let rel = target.rel.clone();
        let updated = columns.iter().map(|c| (i32::from(*c) + FIRST_COLUMN) as usize).collect();
        if target.updated != updated {
            (target.updated, target.changed) = (updated, None);
        }
        check_command_identity(s, &rel, CmdType::CmdUpdate)?;
        if let Some(tried) =
            self.writer.lock_before(s, &self.es, TABLE, &old.id, TriggerOp::Update)?
        {
            return Err(changed(&tried));
        }
        let before = Slot::stored(old.clone(), rel.oid);
        let mut new = unwritten(&rel, row.clone());
        let when = TriggerWhen::Before;
        if !self.writer.before_new_row(s, &self.es, TABLE, when, (Some(&before), &mut new))? {
            return Ok(Applied::Skipped);
        }
        self.check(s, &mut new, true)?;
        self.writer.targets[TABLE].check_overlaps(s, &new.row)?;
        let id = loop {
            s.check()?;
            match s.store().update(s, &rel, &old.id, &new.row, WaitPolicy::Block)? {
                WriteOutcome::Done(id) => break id,
                WriteOutcome::SelfModified => return Err(changed(&Tried::SelfModified)),
                WriteOutcome::Deleted => return Err(changed(&Tried::Deleted)),
                WriteOutcome::MovedAway => return Err(changed(&Tried::MovedAway)),
                WriteOutcome::Updated(to) => {
                    let lock = self.writer.targets[TABLE].update_lock(s)?;
                    return Err(changed(&Tried::Moved(to, lock)));
                }
                refused => {
                    let found = self.conflicts(s, &new, Some(old), refused)?;
                    if !found.is_empty() {
                        return Ok(Applied::Conflicts(found));
                    }
                }
            }
        };
        let after = self.writer.written(s, TABLE, &id, new)?;
        self.writer.after_update(s, &self.es, TABLE, (&before, &after))?;
        Ok(Applied::Done)
    }

    /// Takes away the row `old`, which is locked.
    pub fn delete(&mut self, s: &mut Session, old: &StoredRow) -> SqlResult<Applied> {
        let rel = self.writer.targets[TABLE].rel.clone();
        check_command_identity(s, &rel, CmdType::CmdDelete)?;
        let slot = Slot::stored(old.clone(), rel.oid);
        match self.writer.remove(s, &self.es, TABLE, (&old.id, Some(&slot)), false)? {
            None => Ok(Applied::Skipped),
            Some(Tried::Done(_)) => Ok(Applied::Done),
            Some(other) => Err(changed(&other)),
        }
    }

    /// Runs the triggers after the changes. Those of the statements do not run.
    pub fn finish(self, s: &mut Session) -> SqlResult<()> {
        trigger::end(s, self.query)
    }

    /// Completes a row and checks that the table takes it.
    fn check(&mut self, s: &mut Session, row: &mut SlotData, updates: bool) -> SqlResult<()> {
        let target = &mut self.writer.targets[TABLE];
        target.generate(s, &self.es, updates, row)?;
        target.check_row(s, &self.es, row)?;
        if !target.in_partition(s, &self.es, row)? {
            return Err(target.partition_error(s, row)?);
        }
        Ok(())
    }

    /// The rows with the key of one that the store did not take; none when they are gone by now.
    fn conflicts(
        &self,
        s: &mut Session,
        row: &SlotData,
        own: Option<&StoredRow>,
        outcome: WriteOutcome,
    ) -> SqlResult<Vec<Conflicting>> {
        let WriteOutcome::Duplicate { index, existing } = outcome else {
            return Err(SqlError::internal("a row could not be written"));
        };
        if !find::is_arbiter(s, index)? {
            return Err(self.writer.repeated(s, TABLE, index, &row.row, existing)?);
        }
        let rel = self.writer.targets[TABLE].rel.clone();
        find::conflicts(s, &rel, &row.row, own.map(|o| &o.id))
    }
}

/// The error of a row that is not as it was when it was found (`simple_table_tuple_update` and `simple_table_tuple_delete`).
#[cold]
fn changed(tried: &Tried) -> SqlError {
    SqlError::internal(match tried {
        Tried::Deleted => "tuple concurrently deleted",
        Tried::Moved(..) | Tried::MovedAway => "tuple concurrently updated",
        Tried::SelfModified | Tried::Done(_) => "tuple already updated by self",
    })
}
