//! What every scan does: the rows of a source, the condition and the columns. Translated from executor/execScan.c of the
//! reference (see NOTICE).

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Oid, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::instrument::{Detail, Facts, NodeReport};
use teseladb_rel_nodes::{Bitmapset, Flow, Node, Scan, Visitor};

use super::{ExecNode, Place, PlanNode};
use crate::expr::{Context, Env, Program, Projection, passes};
use crate::foreign::ScanThere;
use crate::state::{EState, Slot};

/// Where a scan takes its rows from.
pub(super) trait Rows {
    /// The next row in a direction.
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>>;
    /// Whether another version of a row is one this source looks for.
    fn recheck(&mut self, _: &mut Session, _: &Rc<EState>, _: &Slot) -> SqlResult<bool> {
        Ok(true)
    }
    /// Starts again, when some parameters changed.
    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()>;
    /// See [`ExecNode::ahead`].
    fn ahead(&mut self, _: &mut Session, _: &Rc<EState>) -> SqlResult<bool> {
        Ok(false)
    }
    /// No more rows than these will be asked for; `None` when it is not known.
    fn bound(&mut self, _: Option<u64>) {}
    /// Where the scan of a table is, when the last row this source gave was `last`.
    fn place_in(&self, _: &EState, _table: Oid, _last: &Place) -> Option<Place> {
        None
    }
    /// The rows of another place, for an addition that does not wait for them.
    fn asynchronous(&self) -> Option<ScanThere> {
        None
    }
    /// What it knows of what it did.
    fn facts(&self) -> Facts {
        Facts::default()
    }
    /// Shows the plan the rows come from.
    fn below(&self, _: &mut dyn FnMut(&PlanNode, Detail)) {}
    /// What the parts of the plan that are not nodes of their own did, with their numbers.
    fn others(&self, _: &mut dyn FnMut(i32, NodeReport)) {}
}

/// Where a scan of `rel` is, when it is asked about `table`.
pub(super) fn place_of(rel: Oid, table: Oid, last: &Place) -> Option<Place> {
    (rel == table).then(|| last.clone())
}

pub(super) struct ScanNode<T> {
    rows: T,
    /// The number of the table in the statement.
    table: u32,
    qual: Option<Program>,
    projection: Projection,
    /// Whether the row a second look puts in place of the table was given.
    done: bool,
    /// The last row read.
    last: Place,
    /// How many rows did not meet the condition.
    filtered: u64,
}

impl<T: Rows> ScanNode<T> {
    /// A scan over rows with these columns.
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        scan: &Scan,
        desc: Rc<TupleDesc>,
        rows: T,
    ) -> SqlResult<ScanNode<T>> {
        ScanNode::over(s, &Env { scan: Some(desc), ..Env::new(es) }, scan, rows)
    }

    /// A scan over the rows of another plan, which can have columns for the executor alone.
    pub fn of_plan(
        s: &mut Session,
        es: &Rc<EState>,
        scan: &Scan,
        (plan, desc): (&Node, Rc<TupleDesc>),
        rows: T,
    ) -> SqlResult<ScanNode<T>> {
        let list = plan.plan().map_or(&[][..], |p| &p.targetlist);
        let is_hidden = |entry: &&Node| matches!(entry, Node::TargetEntry(e) if e.resjunk);
        let hidden = list.iter().rev().take_while(is_hidden).count();
        ScanNode::over(s, &Env { scan: Some(desc), hidden, ..Env::new(es) }, scan, rows)
    }

    fn over(s: &mut Session, env: &Env<'_>, scan: &Scan, rows: T) -> SqlResult<ScanNode<T>> {
        Ok(ScanNode {
            rows,
            table: scan.scanrelid,
            qual: Program::qual(s, env, &scan.plan.qual)?,
            projection: Projection::node(s, env, &scan.plan.targetlist)?,
            done: false,
            last: None,
            filtered: 0,
        })
    }

    fn fetch(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let Some(instead) = es.instead_of(self.table) else {
            return self.rows.next(s, es, direction);
        };
        if std::mem::replace(&mut self.done, true) {
            return Ok(None);
        }
        match instead {
            Some(slot) if self.rows.recheck(s, es, &slot)? => Ok(Some(slot)),
            _ => Ok(None),
        }
    }
}

impl<T: Rows> ExecNode for ScanNode<T> {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        loop {
            s.check()?;
            self.last = self.fetch(s, es, direction)?;
            let Some(row) = &self.last else { return Ok(None) };
            let cx = Context::new(es);
            let cx = cx.scan(row);
            if passes(&mut self.qual, s, &cx)? {
                return self.projection.slot(s, &cx, Some(row)).map(Some);
            }
            self.filtered += 1;
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        (self.done, self.last) = (false, None);
        self.rows.rescan(s, es, changed)
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.rows.bound(rows.filter(|_| self.qual.is_none()));
    }

    fn asynchronous(&self) -> Option<ScanThere> {
        self.rows.asynchronous()
    }

    fn ahead(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<bool> {
        // A second look at a row does not read the table.
        if es.recheck.borrow().is_some() { Ok(false) } else { self.rows.ahead(s, es) }
    }

    fn place_in(&self, es: &EState, table: Oid) -> Option<Place> {
        self.rows.place_in(es, table, &self.last)
    }

    fn facts(&self) -> Facts {
        let facts = self.rows.facts();
        Facts { filtered: [self.filtered, facts.filtered[1]], ..facts }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        self.rows.below(see);
    }

    fn others(&self, see: &mut dyn FnMut(i32, NodeReport)) {
        self.rows.others(see);
    }
}

/// The columns some expressions read of a table.
pub(super) struct Wanted {
    table: i32,
    columns: BTreeSet<i16>,
    /// Whether they read the row as a value.
    whole: bool,
}

impl Visitor for Wanted {
    fn node(&mut self, node: &Node) -> Flow {
        match node {
            Node::Var(var) if var.varno == self.table && var.varlevelsup == 0 => {
                match var.varattno {
                    0 => self.whole = true,
                    n if n > 0 => {
                        self.columns.insert(n);
                    }
                    _ => {}
                }
                ControlFlow::Continue(())
            }
            other => other.visit_children(self),
        }
    }
}

impl Wanted {
    pub fn of(table: i32, lists: &[&[Node]]) -> Wanted {
        let mut wanted = Wanted { table, columns: BTreeSet::new(), whole: false };
        for node in lists.iter().copied().flatten() {
            // This visitor never stops.
            let _ = wanted.node(node);
        }
        wanted
    }

    pub fn has(&self, column: i16) -> bool {
        self.whole || self.columns.contains(&column)
    }

    /// What to ask the store for.
    pub fn columns(self) -> Option<Vec<i16>> {
        (!self.whole).then(|| self.columns.into_iter().collect())
    }
}

/// The columns a scan of a table reads.
pub(super) fn wanted_columns(scan: &Scan, more: &[Node]) -> Option<Vec<i16>> {
    Wanted::of(scan.scanrelid as i32, &[&scan.plan.targetlist, &scan.plan.qual, more]).columns()
}
