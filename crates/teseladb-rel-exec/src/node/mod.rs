//! The nodes of a plan. Translated from executor/execProcnode.c and executor/execAmi.c of the reference (see NOTICE).

pub(crate) mod agg;
mod append;
mod append_async;
mod bitmap;
mod build;
mod cte;
mod exchange;
mod foreign_scan;
mod function;
mod gather;
mod group;
mod hash_join;
mod index_keys;
mod index_scan;
mod join;
mod limit;
mod lookup_join;
mod memoize;
mod merge_join;
mod nest_loop;
mod own_key;
mod remote_scan;
mod result;
mod scan;
mod set_op;
mod sort;
mod subquery;
mod table_func;
mod table_scan;
mod values;
mod window;

#[cfg(test)]
mod append_async_tests;
#[cfg(test)]
mod crew;
#[cfg(test)]
mod exchange_tests;
#[cfg(test)]
mod foreign_tests;
#[cfg(test)]
mod gather_tests;
#[cfg(test)]
mod join_tests;
#[cfg(test)]
mod near_tests;
#[cfg(test)]
mod own_key_tests;
#[cfg(test)]
mod remote_tests;
#[cfg(test)]
mod scan_tests;
#[cfg(test)]
mod set_tests;
#[cfg(test)]
pub(crate) mod sort_tests;
#[cfg(test)]
pub(crate) mod tests;

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::instrument::{Detail, Facts, NodeReport};
use teseladb_rel_nodes::{Bitmapset, SubPlan};

use crate::foreign::ScanThere;
use crate::instrument::Stats;
use crate::state::{EState, ParamExec, Slot};

pub(crate) use build::build;

/// What a kind of node does.
pub(crate) trait ExecNode {
    /// The next row in a direction.
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>>;
    /// Starts again, when some parameters changed.
    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()>;
    /// No more rows than these will be asked for; `None` when it is not known.
    fn bound(&mut self, _: Option<u64>) {}
    /// The rows for the parameters of now will be asked for later, after those of other calls like this one, so that all of them
    /// are found in one trip. `false` when this node does not do so.
    fn ahead(&mut self, _: &mut Session, _: &Rc<EState>) -> SqlResult<bool> {
        Ok(false)
    }
    /// Where the scan of a table below is, for `WHERE CURRENT OF`; `None` when there is no such scan, or it cannot be known
    /// which one gave the last row (`search_plan_tree`).
    fn place_in(&self, _: &EState, _table: Oid) -> Option<Place> {
        None
    }
    /// The rows of another place, once they are open, for an addition that does not wait for them.
    fn asynchronous(&self) -> Option<ScanThere> {
        None
    }
    /// What it knows of what it did.
    fn facts(&self) -> Facts {
        Facts::default()
    }
    /// Shows its children, with what it knows of what they did.
    fn below(&self, _: &mut dyn FnMut(&PlanNode, Detail)) {}
    /// What the parts of the plan that are not nodes of their own did, with their numbers.
    fn others(&self, _: &mut dyn FnMut(i32, NodeReport)) {}
}

/// Where a scan is: the last row it read, if it is on one.
pub(crate) type Place = Option<Slot>;

/// A node of a plan in execution.
pub(crate) struct PlanNode {
    pub kind: Box<dyn ExecNode>,
    /// Its number in the plan.
    pub id: i32,
    /// What it did, when it is measured.
    pub stats: Option<Box<Stats>>,
    /// Whether its parent takes all its rows at once and measures it.
    by_parent: bool,
    /// The columns of its rows.
    pub desc: Rc<TupleDesc>,
    /// The parameters it or its children read.
    all_param: Bitmapset,
    /// The subqueries that give a parameter to it or to its children.
    init_plans: Vec<Rc<SubPlan>>,
    started: bool,
    /// The count of the changes of the parameters when it last started.
    clock: u64,
}

impl PlanNode {
    pub fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        if !std::mem::replace(&mut self.started, true) {
            self.clock = es.clock();
        }
        let Some(stats) = self.stats.as_mut().filter(|_| !self.by_parent) else {
            return self.kind.next(s, es, direction);
        };
        stats.start(s);
        let row = self.kind.next(s, es, direction);
        stats.stop(s, u64::from(matches!(row, Ok(Some(_)))));
        row
    }

    /// Measures from here on, for the parent that takes all the rows at once.
    pub fn start_all(&mut self, s: &mut Session) {
        if let Some(stats) = &mut self.stats {
            stats.start(s);
        }
    }

    /// The parent has all the rows.
    pub fn stop_all(&mut self, s: &mut Session, rows: u64) {
        if let Some(stats) = &mut self.stats {
            stats.stop(s, rows);
        }
    }

    /// Starts again, when some parameters changed.
    pub fn rescan(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        changed: &Bitmapset,
    ) -> SqlResult<()> {
        let mut changed = changed.intersect(&self.all_param);
        for plan in &self.init_plans {
            let node = es.subplan(plan.plan_id)?;
            let reads = node.try_borrow().is_ok_and(|n| n.all_param.overlaps(&changed));
            if reads {
                mark_pending(es, plan)?;
                changed = changed.union(&crate::state::set_of(&plan.set_param));
            }
        }
        self.clock = es.clock();
        if let Some(stats) = &mut self.stats {
            stats.end_loop();
        }
        self.kind.rescan(s, es, &changed)
    }

    /// No more rows than these will be asked for; `None` when it is not known.
    pub fn bound(&mut self, rows: Option<u64>) {
        self.kind.bound(rows);
    }

    /// Where the scan of a table is.
    pub fn place_in(&self, es: &EState, table: Oid) -> Option<Place> {
        let place = self.kind.place_in(es, table)?;
        // One that will start again is not on a row.
        Some(place.filter(|_| !self.is_stale(es)))
    }

    /// Whether it reads some of these parameters.
    pub fn reads(&self, changed: &Bitmapset) -> bool {
        self.all_param.overlaps(changed)
    }

    /// Whether a parameter it reads changed after it started.
    pub fn is_stale(&self, es: &EState) -> bool {
        self.changed_after(es, self.clock)
    }

    /// Whether a parameter it reads changed after a moment.
    pub fn changed_after(&self, es: &EState, moment: u64) -> bool {
        !es.changed(moment, &self.all_param).is_empty()
    }

    /// Makes a subquery ready to run from its first row: `given` are the parameters set for this time.
    pub fn refresh(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        given: &Bitmapset,
    ) -> SqlResult<()> {
        if !self.started {
            self.clock = es.clock();
            return Ok(());
        }
        let changed = es.changed(self.clock, &self.all_param).union(given);
        self.rescan(s, es, &changed)
    }
}

/// Makes a subquery run when one of its parameters is read.
pub(crate) fn mark_pending(es: &EState, plan: &Rc<SubPlan>) -> SqlResult<()> {
    for id in crate::state::set_of(&plan.set_param).iter() {
        es.set_param(id as i32, ParamExec::Pending(plan.clone()))?;
    }
    Ok(())
}

/// The error of a kind of node that cannot go back to a mark.
#[cold]
pub(crate) fn unrecognized(tag: &str) -> SqlError {
    SqlError::internal(format!("unrecognized node type: {tag}"))
}
