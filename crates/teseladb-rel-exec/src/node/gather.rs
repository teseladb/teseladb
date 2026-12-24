//! The rows of a part of the plan that other sessions run too: as they come, or in one order. Translated from
//! executor/nodeGather.c and executor/nodeGatherMerge.c of the reference (see NOTICE).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{Bitmapset, Gather, GatherMerge, Plan};

use super::build::over;
use super::{ExecNode, PlanNode, build};
use crate::exchange::{Flow, Order, Part, Workers};
use crate::expr::{Context, Projection};
use crate::sort::{Merged, SortKeys};
use crate::state::{EState, Slot};
use crate::typing::need;

/// The part of the plan in this session and in the others.
struct Everyone {
    child: PlanNode,
    flow: Rc<Flow>,
    workers: Rc<RefCell<Workers>>,
    wanted: i32,
    init_param: Bitmapset,
    single_copy: bool,
    rescan_param: i32,
    bound: Option<u64>,
    projection: Projection,
    started: bool,
    /// Whether this session has rows to give.
    local: bool,
}

impl Everyone {
    fn new(
        s: &mut Session,
        es: &Rc<EState>,
        plan: &Plan,
        (wanted, init_param, rescan_param): (i32, &Bitmapset, i32),
        single_copy: bool,
    ) -> SqlResult<Everyone> {
        let tree = need(plan.lefttree.as_ref())?;
        let flow = Flow::new(Part::WHOLE, Vec::new());
        let child = es.within(Some(flow.clone()), || build(s, es, tree))?;
        let workers = Rc::new(RefCell::new(Workers::new(s, es, tree)));
        es.workers.borrow_mut().push(workers.clone());
        let projection = Projection::node(s, &over(es, Some(&child)), &plan.targetlist)?;
        Ok(Everyone {
            child,
            flow,
            workers,
            wanted,
            init_param: init_param.clone(),
            single_copy,
            rescan_param,
            bound: None,
            projection,
            started: false,
            local: false,
        })
    }

    /// Starts the workers, the first time a row is asked for.
    fn start(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        if self.started {
            return Ok(());
        }
        let order = Order {
            workers: self.wanted,
            init_param: &self.init_param,
            bound: self.bound,
            single_copy: self.single_copy,
        };
        self.local = self.workers.borrow_mut().launch(s, es, &self.flow, &order)?;
        self.started = true;
        Ok(())
    }

    /// The next row of this session.
    fn own(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if !self.local {
            return Ok(None);
        }
        let row = self.child.next(s, es, Direction::Forward)?;
        self.local = row.is_some();
        Ok(row)
    }

    fn project(&mut self, s: &mut Session, es: &Rc<EState>, row: &Slot) -> SqlResult<Slot> {
        self.projection.slot(s, &Context::new(es).joined(Some(row), None), Some(row))
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.workers.borrow_mut().stop(s)?;
        self.started = false;
        // The rows of this session can be others, though those of all are the same.
        let again = usize::try_from(self.rescan_param).ok();
        self.child.rescan(s, es, &changed.union(&again.into_iter().collect()))
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.bound = rows;
        self.child.bound(rows);
    }

    fn facts(&self) -> Facts {
        Facts { detail: Detail::Launched(self.workers.borrow().launched), ..Facts::default() }
    }
}

/// The rows as they come.
pub(super) struct GatherNode(Everyone);

impl GatherNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Gather) -> SqlResult<GatherNode> {
        let how = (n.num_workers, &n.init_param, n.rescan_param);
        Everyone::new(s, es, &n.plan, how, n.single_copy).map(GatherNode)
    }
}

impl ExecNode for GatherNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        self.0.start(s, es)?;
        loop {
            s.check()?;
            // While this session has rows, it does not wait for those of the others.
            let wait = !self.0.local;
            let mut row = self.0.workers.borrow_mut().next(s, wait)?;
            if row.is_none() {
                row = self.0.own(s, es)?;
            }
            match row {
                Some(row) => return self.0.project(s, es, &row).map(Some),
                None if wait => return Ok(None),
                None => {}
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.0.rescan(s, es, changed)
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.0.bound(rows);
    }

    fn facts(&self) -> Facts {
        self.0.facts()
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.0.child, Detail::None);
    }
}

/// The rows of every session in order, with all of them in that order.
pub(super) struct GatherMergeNode {
    all: Everyone,
    merged: Merged,
}

impl GatherMergeNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &GatherMerge) -> SqlResult<GatherMergeNode> {
        let how = (n.num_workers, &n.init_param, n.rescan_param);
        let all = Everyone::new(s, es, &n.plan, how, false)?;
        let keys =
            SortKeys::new(s, &n.sort_col_idx, &n.sort_operators, &n.collations, &n.nulls_first)?;
        Ok(GatherMergeNode { all, merged: Merged::new(keys) })
    }
}

impl ExecNode for GatherMergeNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        s.check()?;
        self.all.start(s, es)?;
        let GatherMergeNode { all, merged } = self;
        let workers = all.workers.clone();
        let count = workers.borrow().count();
        // The first source is this session.
        let row = merged.next(s, 0..=count, |s, at| match at.checked_sub(1) {
            None => all.own(s, es),
            Some(worker) => workers.borrow_mut().next_of(s, worker),
        })?;
        row.map(|row| all.project(s, es, &row)).transpose()
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.merged.restart();
        self.all.rescan(s, es, changed)
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.all.bound(rows);
    }

    fn facts(&self) -> Facts {
        self.all.facts()
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.all.child, Detail::None);
    }
}
