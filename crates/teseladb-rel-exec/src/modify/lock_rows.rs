//! `SELECT … FOR UPDATE` and its kin. Translated from executor/nodeLockRows.c and from `CheckValidRowMarkRel` of
//! executor/execMain.c of the reference (see NOTICE).

use std::any::Any;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{HashMap, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{Bitmapset, LockRows, Node, RTEKind, RowMarkType};

use super::recheck::{Locked, Mark, Recheck, lock_row, moved_away};
use crate::node::{ExecNode, PlanNode, build};
use crate::state::{EState, Slot};

pub(crate) struct LockRowsNode {
    child: PlanNode,
    locks: Vec<Mark>,
    recheck: Recheck,
    /// The rows that are read of the tables until they are locked.
    kept: Vec<Rc<dyn Any>>,
}

impl LockRowsNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &LockRows) -> SqlResult<LockRowsNode> {
        let below = crate::typing::need(n.plan.lefttree.as_ref())?;
        let list = below.plan().map_or(&[][..], |p| &p.targetlist);
        let marks = Mark::all(s, es, &n.row_marks, list)?;
        let (locks, others) = marks.into_iter().partition(|m| m.lock().is_some());
        let child = build(s, es, below)?;
        let (recheck, kept) = (Recheck::new(below.clone(), others), Vec::new());
        Ok(LockRowsNode { child, locks, recheck, kept })
    }

    /// The row once all its locks are taken; `None` when it is left out.
    fn lock(&mut self, s: &mut Session, es: &Rc<EState>, row: Slot) -> SqlResult<Option<Slot>> {
        let mut instead = HashMap::default();
        let mut changed = false;
        for mark in &self.locks {
            let (Some(lock), Some(rel)) = (mark.lock(), &mark.rel) else {
                return Err(SqlError::internal("unsupported rowmark type"));
            };
            let Some(id) = mark.locked(&row)? else {
                es.locked.borrow_mut().insert(mark.rti, None);
                instead.insert(mark.rti, None);
                continue;
            };
            match lock_row(s, rel, &id, lock, mark.wait)? {
                Locked::Row(found, moved) => {
                    changed |= moved;
                    es.locked.borrow_mut().insert(mark.rti, Some(found.id.clone()));
                    instead.insert(mark.rti, Some(Slot::stored(found, rel.oid)));
                }
                Locked::MovedAway => return Err(moved_away(s)),
                // The command itself changed it: seeing it again would be to change it again.
                Locked::Deleted | Locked::SelfModified | Locked::WouldBlock => return Ok(None),
            }
        }
        if changed { self.recheck.run(s, es, &row, instead) } else { Ok(Some(row)) }
    }
}

impl ExecNode for LockRowsNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        if self.kept.is_empty() {
            let store = s.store();
            let tables = self.locks.iter().filter_map(|m| m.rel.as_ref());
            self.kept = tables.filter_map(|rel| store.keep_rows(s, rel)).collect();
        }
        loop {
            s.check()?;
            let Some(row) = self.child.next(s, es, direction)? else { return Ok(None) };
            if let Some(row) = self.lock(s, es, row)? {
                return Ok(Some(row));
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.child.rescan(s, es, changed)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}

/// Fails when the statement has to find again the rows of a relation whose rows cannot be locked.
pub(crate) fn check_marks(s: &mut Session, es: &EState) -> SqlResult<()> {
    for mark in &es.stmt.row_marks {
        let Node::PlanRowMark(mark) = mark else { continue };
        let is_table = es.range_table(mark.rti)?.rtekind == RTEKind::RteRelation;
        let read = !es.left_out.borrow().contains(mark.rti as usize);
        if !mark.is_parent && is_table && read && mark.mark_type != RowMarkType::RowMarkCopy {
            check_relation(&*es.relation(s, mark.rti)?, mark.mark_type)?;
        }
    }
    Ok(())
}

/// Fails for a relation whose rows cannot be locked.
fn check_relation(rel: &Relation, kind: RowMarkType) -> SqlResult<()> {
    let what = match rel.kind {
        pg_class::RELKIND_RELATION | pg_class::RELKIND_PARTITIONED_TABLE => return Ok(()),
        pg_class::RELKIND_MATVIEW if kind == RowMarkType::RowMarkReference => return Ok(()),
        pg_class::RELKIND_SEQUENCE => "sequence",
        pg_class::RELKIND_TOASTVALUE => "TOAST relation",
        pg_class::RELKIND_VIEW => "view",
        pg_class::RELKIND_MATVIEW => "materialized view",
        pg_class::RELKIND_FOREIGN_TABLE => {
            let message = format!("cannot lock rows in foreign table \"{}\"", rel.name);
            return Err(SqlError::unsupported(message));
        }
        _ => "relation",
    };
    let message = format!("cannot lock rows in {what} \"{}\"", rel.name);
    Err(SqlError::new(states::WRONG_OBJECT_TYPE, message))
}
