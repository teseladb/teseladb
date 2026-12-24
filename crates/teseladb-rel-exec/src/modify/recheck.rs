//! A second look at a row another transaction changed: the plan runs again with that row alone in the place of its table.
//! Translated from the `EvalPlanQual` part of executor/execMain.c of the reference (see NOTICE).

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::rc::Rc;

use teseladb_rel_core::services::{
    Direction, Isolation, RowId, RowLock, StoredRow, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{HashMap, Relation, Session, SqlError, SqlResult, record, states};
use teseladb_rel_nodes::{LockWaitPolicy, Node, PlanRowMark, RowMarkType};

use crate::expr::row_id;
use crate::node::build;
use crate::state::{EState, Slot};
use crate::typing::target;

/// The place of the column of a plan with a name that only the executor reads.
pub(crate) fn junk(list: &[Node], name: &str) -> SqlResult<Option<usize>> {
    for (i, entry) in list.iter().enumerate() {
        let entry = target(entry)?;
        if entry.resjunk && entry.resname.as_deref() == Some(name) {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

fn need_junk(list: &[Node], name: String) -> SqlResult<usize> {
    junk(list, &name)?
        .ok_or_else(|| SqlError::internal(format!("could not find junk {name} column")))
}

/// A table whose rows a statement locks or finds again, and where a row of the plan says which one it is.
pub(super) struct Mark {
    pub rti: u32,
    pub kind: RowMarkType,
    pub wait: WaitPolicy,
    /// `None` for what is not a table.
    pub rel: Option<Rc<Relation>>,
    /// The column with its `ctid`, or with the whole row.
    place: usize,
    /// The column with its table, when the mark is of one of several.
    table: Option<usize>,
}

/// The strength of the lock of a mark; `None` when it only finds the row again.
pub(crate) fn lock_of(kind: RowMarkType) -> Option<RowLock> {
    match kind {
        RowMarkType::RowMarkExclusive => Some(RowLock::Update),
        RowMarkType::RowMarkNokeyexclusive => Some(RowLock::NoKeyUpdate),
        RowMarkType::RowMarkShare => Some(RowLock::Share),
        RowMarkType::RowMarkKeyshare => Some(RowLock::KeyShare),
        RowMarkType::RowMarkReference | RowMarkType::RowMarkCopy => None,
    }
}

impl Mark {
    fn new(s: &mut Session, es: &EState, mark: &PlanRowMark, list: &[Node]) -> SqlResult<Mark> {
        let id = mark.rowmark_id;
        let whole = mark.mark_type == RowMarkType::RowMarkCopy;
        let place = need_junk(list, format!("{}{id}", if whole { "wholerow" } else { "ctid" }))?;
        let table = if mark.rti == mark.prti {
            None
        } else {
            Some(need_junk(list, format!("tableoid{id}"))?)
        };
        let rel = if es.range_table(mark.rti)?.relid.is_valid() {
            Some(es.relation(s, mark.rti)?)
        } else {
            None
        };
        let wait = match mark.wait_policy {
            LockWaitPolicy::LockWaitBlock => WaitPolicy::Block,
            LockWaitPolicy::LockWaitSkip => WaitPolicy::Skip,
            LockWaitPolicy::LockWaitError => WaitPolicy::Error,
        };
        Ok(Mark { rti: mark.rti, kind: mark.mark_type, wait, rel, place, table })
    }

    /// The marks of a plan over the rows with these columns.
    pub fn all(
        s: &mut Session,
        es: &EState,
        marks: &[Node],
        list: &[Node],
    ) -> SqlResult<Vec<Mark>> {
        let mut all = Vec::with_capacity(marks.len());
        for mark in marks {
            let Node::PlanRowMark(mark) = mark else {
                return Err(SqlError::internal("a mark of rows is of another kind"));
            };
            // The table above others has no rows of its own.
            let number = mark.rti as usize;
            if !mark.is_parent && !es.left_out.borrow().contains(number) {
                all.push(Mark::new(s, es, mark, list)?);
            }
        }
        Ok(all)
    }

    /// The strength of its lock; `None` when it only finds the row again.
    pub fn lock(&self) -> Option<RowLock> {
        lock_of(self.kind)
    }

    /// Whether the row of the plan is of this table; `None` when a null says that it is of none.
    fn is_of(&self, row: &Slot) -> SqlResult<Option<bool>> {
        let (Some(at), Some(rel)) = (self.table, &self.rel) else { return Ok(Some(true)) };
        row.row.0[at].as_ref().map(|v| Ok(v.as_oid()? == rel.oid)).transpose()
    }

    /// Where the row to lock is; `None` when the row of the plan is of another table.
    pub fn locked(&self, row: &Slot) -> SqlResult<Option<RowId>> {
        match self.is_of(row)? {
            None => return Err(SqlError::internal("tableoid is NULL")),
            Some(false) => return Ok(None),
            Some(true) => {}
        }
        let place = row.row.0[self.place].as_ref();
        row_id(place.ok_or_else(|| SqlError::internal("ctid is NULL"))?).map(Some)
    }

    /// The row it stands for, as the statement read it (`EvalPlanQualFetchRowMark`).
    fn again(&self, s: &mut Session, row: &Slot) -> SqlResult<Option<Slot>> {
        if self.is_of(row)? != Some(true) {
            return Ok(None);
        }
        let Some(value) = &row.row.0[self.place] else { return Ok(None) };
        match (self.kind, &self.rel) {
            (RowMarkType::RowMarkCopy, _) => Ok(Some(Slot::new(record::deform(s, value)?.1))),
            (RowMarkType::RowMarkReference, Some(rel)) => {
                let found = s.store().fetch(s, rel, &row_id(value)?)?;
                let found = found.ok_or_else(|| {
                    SqlError::internal("failed to fetch tuple for EvalPlanQual recheck")
                })?;
                Ok(Some(Slot::stored(found, rel.oid)))
            }
            _ => Err(SqlError::internal("EvalPlanQual doesn't support locking rowmarks")),
        }
    }
}

/// The plan of the rows a statement changes or locks, ready to look again at one of them.
pub(super) struct Recheck {
    plan: Node,
    /// The tables whose rows it only finds again.
    marks: Vec<Mark>,
}

impl Recheck {
    pub fn new(plan: Node, marks: Vec<Mark>) -> Recheck {
        Recheck { plan, marks }
    }

    /// The row the plan gives for `row` now that some of its tables have other rows; `None` when it is no longer one of
    /// its rows. `instead` has the new row of each table, or none for a table that takes no part.
    pub fn run(
        &self,
        s: &mut Session,
        es: &Rc<EState>,
        row: &Slot,
        mut instead: HashMap<u32, Option<Slot>>,
    ) -> SqlResult<Option<Slot>> {
        for mark in &self.marks {
            if let Entry::Vacant(place) = instead.entry(mark.rti) {
                place.insert(mark.again(s, row)?);
            }
        }
        // It happens only when two transactions meet, so the plan is made for each time.
        let again = Rc::new(EState::new(es.stmt.clone(), es.params.clone()));
        *again.recheck.borrow_mut() = Some(instead);
        for plan in &es.stmt.subplans {
            let node = match plan {
                Node::Null => None,
                plan => Some(Rc::new(RefCell::new(build(s, &again, plan)?))),
            };
            again.subplans.borrow_mut().push(node);
        }
        let mut plan = build(s, &again, &self.plan)?;
        again.take_params(es);
        plan.next(s, &again, Direction::Forward)
    }
}

/// What came of locking a row.
pub(super) enum Locked {
    /// It is locked: its last version, and whether another transaction had changed it.
    Row(StoredRow, bool),
    Deleted,
    /// Another transaction moved it to another partition.
    MovedAway,
    SelfModified,
    WouldBlock,
}

/// Whether the statements of the transaction all read at the same moment.
pub(super) fn one_snapshot(s: &mut Session) -> bool {
    s.txn().isolation(s) >= Isolation::RepeatableRead
}

/// The error of a row changed after the moment the transaction reads at.
#[cold]
pub(super) fn concurrent(what: &str) -> SqlError {
    let message = format!("could not serialize access due to concurrent {what}");
    SqlError::new(states::T_R_SERIALIZATION_FAILURE, message)
}

/// The error of a row that another transaction moved to another partition, where nobody can follow it.
#[cold]
pub(super) fn moved_away(s: &mut Session) -> SqlError {
    if one_snapshot(s) {
        return concurrent("update");
    }
    let message =
        "tuple to be locked was already moved to another partition due to concurrent update";
    SqlError::new(states::T_R_SERIALIZATION_FAILURE, message)
}

/// Locks a row and follows it to its last version (`table_tuple_lock`).
pub(super) fn lock_row(
    s: &mut Session,
    rel: &Rc<Relation>,
    id: &RowId,
    lock: RowLock,
    wait: WaitPolicy,
) -> SqlResult<Locked> {
    let (mut id, mut moved) = (id.clone(), false);
    loop {
        s.check()?;
        match s.store().lock(s, rel, &id, lock, wait)? {
            WriteOutcome::Done(at) => {
                let row = s.store().fetch_latest(s, rel, &at)?;
                return Ok(row.map_or(Locked::Deleted, |row| Locked::Row(row, moved)));
            }
            WriteOutcome::Updated(_) if one_snapshot(s) => return Err(concurrent("update")),
            WriteOutcome::Updated(to) => (id, moved) = (to, true),
            WriteOutcome::Deleted if one_snapshot(s) => return Err(concurrent("delete")),
            WriteOutcome::Deleted => return Ok(Locked::Deleted),
            WriteOutcome::MovedAway if one_snapshot(s) => return Err(concurrent("update")),
            WriteOutcome::MovedAway => return Ok(Locked::MovedAway),
            WriteOutcome::SelfModified => return Ok(Locked::SelfModified),
            WriteOutcome::WouldBlock if wait == WaitPolicy::Error => {
                let message = format!("could not obtain lock on row in relation \"{}\"", rel.name);
                return Err(SqlError::new(states::LOCK_NOT_AVAILABLE, message));
            }
            WriteOutcome::WouldBlock => return Ok(Locked::WouldBlock),
            WriteOutcome::Duplicate { .. } => {
                return Err(SqlError::internal("a lock found a repeated key"));
            }
        }
    }
}
