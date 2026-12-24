//! The queries of `WITH`: their rows, the ones a recursive query works on, and those a statement gave to a trigger.
//! Translated from executor/nodeCtescan.c, executor/nodeWorktablescan.c, executor/nodeRecursiveunion.c and
//! executor/nodeNamedtuplestorescan.c of the reference (see NOTICE).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::trigger::TransitionTables;
use teseladb_rel_core::{Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts, Space};
use teseladb_rel_nodes::{
    Bitmapset, CteScan, NamedTuplestoreScan, RecursiveUnion, Scan, WorkTableScan,
};

use super::scan::{Rows, ScanNode};
use super::{ExecNode, PlanNode, build};
use crate::hash::TupleTable;
use crate::rows::RowStore;
use crate::rows::step;
use crate::state::{EState, Slot};
use crate::typing::need;

/// The rows of a query of `WITH`, which all its readers share.
#[derive(Default)]
struct CteRows {
    rows: RefCell<RowStore>,
    /// Whether the query gave all of its rows.
    ended: Cell<bool>,
}

struct Cte {
    plan: Rc<RefCell<PlanNode>>,
    shared: Rc<CteRows>,
    at: usize,
}

impl Rows for Cte {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let kept = self.shared.rows.borrow().len();
        if direction == Direction::Forward && self.at >= kept && !self.shared.ended.get() {
            let row = self.plan.borrow_mut().next(s, es, Direction::Forward)?;
            match &row {
                Some(row) => {
                    // The query may have run another reader of this one in the meantime.
                    self.shared.rows.borrow_mut().push(s, row.clone())?;
                    if self.at == kept {
                        self.at += 1;
                        return Ok(Some(row.clone()));
                    }
                }
                None => self.shared.ended.set(true),
            }
        }
        let mut rows = self.shared.rows.borrow_mut();
        match step(&mut self.at, rows.len(), direction) {
            Some(at) => rows.get(s, at),
            None => Ok(None),
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        self.at = 0;
        let mut plan = self.plan.borrow_mut();
        if plan.is_stale(es) {
            // The first reader that starts again empties it for all of them.
            plan.refresh(s, es, &Bitmapset::new())?;
            self.shared.rows.borrow_mut().clear();
            self.shared.ended.set(false);
        }
        Ok(())
    }

    fn facts(&self) -> Facts {
        Facts { detail: Detail::Storage(self.shared.rows.borrow().space()), ..Facts::default() }
    }
}

pub(super) fn cte(s: &mut Session, es: &Rc<EState>, n: &CteScan) -> SqlResult<Box<dyn ExecNode>> {
    let plan = es.subplan(n.cte_plan_id)?;
    let desc = plan.borrow().desc.clone();
    let rows = Cte { plan, shared: es.shared(n.cte_param, CteRows::default)?, at: 0 };
    let plan = need(es.stmt.subplans.get((n.cte_plan_id - 1) as usize))?;
    Ok(Box::new(ScanNode::of_plan(s, es, &n.scan, (plan, desc), rows)?))
}

/// The rows the recursive part of a query works on.
#[derive(Default)]
struct WorkTable {
    rows: RefCell<RowStore>,
    desc: RefCell<Option<Rc<teseladb_rel_core::TupleDesc>>>,
}

struct Work {
    table: Rc<WorkTable>,
    at: usize,
}

impl Rows for Work {
    fn next(
        &mut self,
        s: &mut Session,
        _: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let mut rows = self.table.rows.borrow_mut();
        match step(&mut self.at, rows.len(), direction) {
            Some(at) => rows.get(s, at),
            None => Ok(None),
        }
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        self.at = 0;
        Ok(())
    }
}

pub(super) fn work_table(
    s: &mut Session,
    es: &Rc<EState>,
    n: &WorkTableScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let table: Rc<WorkTable> = es.shared(n.wt_param, WorkTable::default)?;
    let known = table.desc.borrow().is_some();
    let mut node = WorkScan { scan: n.scan.clone(), table, node: None };
    if known {
        node.ready(s, es)?;
    }
    Ok(Box::new(node))
}

/// A scan of the rows of the last step. A query of `WITH` inside the recursive part is prepared before the recursive query,
/// and does not know its columns until it runs.
struct WorkScan {
    scan: Scan,
    table: Rc<WorkTable>,
    node: Option<ScanNode<Work>>,
}

impl WorkScan {
    fn ready(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<&mut ScanNode<Work>> {
        let node = match self.node.take() {
            Some(node) => node,
            None => {
                let desc = self.table.desc.borrow().clone();
                let outside = "the rows of a recursive query are read outside of it";
                let desc = desc.ok_or_else(|| SqlError::internal(outside))?;
                let work = Work { table: self.table.clone(), at: 0 };
                ScanNode::new(s, es, &self.scan, desc, work)?
            }
        };
        Ok(self.node.insert(node))
    }
}

impl ExecNode for WorkScan {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        self.ready(s, es)?.next(s, es, direction)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        match &mut self.node {
            Some(node) => node.rescan(s, es, changed),
            None => Ok(()),
        }
    }

    fn facts(&self) -> Facts {
        self.node.as_ref().map(ExecNode::facts).unwrap_or_default()
    }
}

/// `UNION` of a query and one that reads what the last step gave.
pub(super) struct Recursive {
    first: PlanNode,
    step: PlanNode,
    param: i32,
    work: Rc<WorkTable>,
    /// What this step gives, for the next one.
    next: RowStore,
    /// The rows given, when they cannot repeat.
    seen: Option<TupleTable>,
    recursing: bool,
}

impl Recursive {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &RecursiveUnion) -> SqlResult<Recursive> {
        let first = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let work: Rc<WorkTable> = es.shared(n.wt_param, WorkTable::default)?;
        *work.desc.borrow_mut() = Some(first.desc.clone());
        let step = build(s, es, need(n.plan.righttree.as_ref())?)?;
        let seen = match n.num_cols {
            0 => None,
            _ => {
                let groups = n.num_groups;
                let (columns, operators) = (&n.dup_col_idx, &n.dup_operators);
                Some(TupleTable::new(s, columns, operators, &n.dup_collations, groups, 0)?)
            }
        };
        let next = RowStore::default();
        Ok(Recursive { first, step, param: n.wt_param, work, next, seen, recursing: false })
    }

    /// Whether a row has to be given.
    fn is_new(&mut self, s: &mut Session, row: &Slot) -> SqlResult<bool> {
        match &mut self.seen {
            Some(seen) => Ok(seen.insert(s, &row.row)?.1),
            None => Ok(true),
        }
    }

    fn again(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        es.touch(self.param)?;
        let work: Bitmapset = [self.param as usize].into_iter().collect();
        self.step.rescan(s, es, &changed.union(&work))
    }
}

impl ExecNode for Recursive {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        while !self.recursing {
            s.check()?;
            match self.first.next(s, es, Direction::Forward)? {
                Some(row) if self.is_new(s, &row)? => {
                    self.work.rows.borrow_mut().push(s, row.clone())?;
                    return Ok(Some(row));
                }
                Some(_) => {}
                None => self.recursing = true,
            }
        }
        loop {
            s.check()?;
            match self.step.next(s, es, Direction::Forward)? {
                Some(row) if self.is_new(s, &row)? => {
                    self.next.push(s, row.clone())?;
                    return Ok(Some(row));
                }
                Some(_) => {}
                None if self.next.len() == 0 => return Ok(None),
                None => {
                    std::mem::swap(&mut *self.work.rows.borrow_mut(), &mut self.next);
                    self.next.clear();
                    self.again(s, es, &Bitmapset::new())?;
                }
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.again(s, es, changed)?;
        self.first.rescan(s, es, changed)?;
        if let Some(seen) = &mut self.seen {
            seen.clear();
        }
        self.recursing = false;
        self.next.clear();
        self.work.rows.borrow_mut().clear();
        Ok(())
    }

    fn facts(&self) -> Facts {
        let (work, next) = (self.work.rows.borrow().space(), self.next.space());
        let on_disk = if next.bytes > work.bytes { next.on_disk } else { work.on_disk };
        let space = Space { on_disk, bytes: work.bytes + next.bytes };
        Facts { detail: Detail::Storage(space), ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.first, Detail::None);
        see(&self.step, Detail::None);
    }
}

/// The rows a statement changed, for the function of a trigger.
struct Transition {
    rows: Rc<Vec<Row>>,
    at: usize,
}

impl Rows for Transition {
    fn next(
        &mut self,
        _: &mut Session,
        _: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        Ok(step(&mut self.at, self.rows.len(), direction).map(|i| Slot::new(self.rows[i].clone())))
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        self.at = 0;
        Ok(())
    }
}

pub(super) fn transition(
    s: &mut Session,
    es: &Rc<EState>,
    n: &NamedTuplestoreScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let name = n.enrname.as_deref().unwrap_or("");
    let found = s.slot::<TransitionTables>().0.iter().find(|t| t.name == name).cloned();
    let table = found.ok_or_else(|| {
        SqlError::internal(format!("executor could not find named tuplestore \"{name}\""))
    })?;
    let desc = s.relation(table.relation)?.desc.clone();
    Ok(Box::new(ScanNode::new(s, es, &n.scan, desc, Transition { rows: table.rows, at: 0 })?))
}
