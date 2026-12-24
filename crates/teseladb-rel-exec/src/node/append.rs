//! The rows of several plans, one plan after another or all in one order. Translated from executor/nodeAppend.c and
//! executor/nodeMergeAppend.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{Append, Bitmapset, MergeAppend, Node};

use super::append_async::{Asynchronous, is_asynchronous};
use super::{ExecNode, Place, PlanNode, build};
use crate::exchange::{Flow, Part};
use crate::prune::Pruner;
use crate::sort::{Merged, SortKeys};
use crate::state::{EState, Slot};

/// The plans of an addition and which of them can have rows.
struct Children {
    /// The plans; without those that were left out when the statement started.
    plans: Vec<Option<PlanNode>>,
    pruner: Option<Pruner>,
    /// The ones to run, once it is known.
    valid: Option<Bitmapset>,
    /// The ones that were not left out at the start.
    initial: Bitmapset,
}

impl Children {
    fn new(
        s: &mut Session,
        es: &Rc<EState>,
        plans: &[Node],
        prune: i32,
        relids: &Bitmapset,
    ) -> SqlResult<Children> {
        let (pruner, initial) = match usize::try_from(prune) {
            Ok(at) => Pruner::of(s, es, at, relids, plans.len())?,
            Err(_) => (None, (0..plans.len()).collect::<Bitmapset>()),
        };
        let mut children = Vec::with_capacity(plans.len());
        for (i, plan) in plans.iter().enumerate() {
            children.push(if initial.contains(i) { Some(build(s, es, plan)?) } else { None });
        }
        Ok(Children { plans: children, pruner, valid: None, initial })
    }

    fn valid(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Bitmapset> {
        if let Some(valid) = &self.valid {
            return Ok(valid.clone());
        }
        let valid = match &mut self.pruner {
            Some(pruner) => pruner.matching(s, es)?.intersect(&self.initial),
            None => self.initial.clone(),
        };
        Ok(self.valid.insert(valid).clone())
    }

    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        match &mut self.plans[at] {
            Some(plan) => plan.next(s, es, direction),
            None => Ok(None),
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        if self.pruner.as_ref().is_some_and(|p| p.params.overlaps(changed)) {
            self.valid = None;
        }
        self.plans.iter_mut().flatten().try_for_each(|p| p.rescan(s, es, changed))
    }

    fn facts(&self) -> Facts {
        Facts { kept: Some(self.initial.iter().collect()), ..Facts::default() }
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.plans.iter_mut().flatten().for_each(|p| p.bound(rows));
    }
}

/// One plan after another.
pub(super) struct AppendNode {
    children: Children,
    at: Option<usize>,
    /// The sessions that share the plans, and the first plan whose rows they divide among them.
    flow: Option<Rc<Flow>>,
    first_partial: usize,
    /// The plans that ask for their rows without waiting for them.
    far: Option<Asynchronous>,
}

impl AppendNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Append) -> SqlResult<AppendNode> {
        let children = Children::new(s, es, &n.appendplans, n.part_prune_index, &n.apprelids)?;
        let flow = es.flow.borrow().clone().filter(|_| n.plan.parallel_aware);
        let first_partial = usize::try_from(n.first_partial_plan).unwrap_or(0);
        let is_far = |at: &usize| n.appendplans[*at].plan().is_some_and(|p| is_asynchronous(es, p));
        let far = Asynchronous::new(s, children.initial.iter().filter(is_far).collect());
        Ok(AppendNode { children, at: None, flow, first_partial, far })
    }

    /// Goes to the next plan that waits for its rows (`choose_next_subplan_locally`).
    fn go_near(&mut self, valid: &Bitmapset, far: &mut Asynchronous) {
        if far.others_done {
            return;
        }
        let near = far.without(valid);
        let next = near.iter().find(|i| self.at.is_none_or(|at| *i > at));
        far.others_done = next.is_none();
        self.at = next.or(self.at);
    }

    /// The next row when some plans are asynchronous.
    fn next_with(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        far: &mut Asynchronous,
    ) -> SqlResult<Option<Slot>> {
        let valid = self.children.valid(s, es)?;
        if !far.begun {
            far.begin(s, es, &mut self.children.plans, &valid)?;
            self.go_near(&valid, far);
            if far.others_done && far.is_over() {
                return Ok(None);
            }
            far.begun = true;
        }
        loop {
            s.check()?;
            if far.is_first()
                && let Some(found) = far.next(s, es, &mut self.children.plans)?
            {
                return Ok(found);
            }
            if let Some(at) = self.at
                && let Some(row) = self.children.next(s, es, at, Direction::Forward)?
            {
                return Ok(Some(row));
            }
            // This may end the asynchronous plans, so it goes before looking for the end.
            if !far.is_over() {
                far.wait(s, es, &mut self.children.plans)?;
            }
            self.go_near(&valid, far);
            if far.others_done && far.is_over() {
                return Ok(None);
            }
        }
    }

    /// Goes to the next plan in a direction, if there is one.
    fn go(&mut self, s: &mut Session, es: &Rc<EState>, direction: Direction) -> SqlResult<bool> {
        let mut valid = self.children.valid(s, es)?;
        if let Some(flow) = &self.flow {
            // Each of the plans before that one is run by a single session.
            let (part, first): (Part, usize) = (flow.part.get(), self.first_partial);
            valid = valid.iter().filter(|i| *i >= first || part.has(*i as u64)).collect();
        }
        let next = match (direction, self.at) {
            (Direction::Forward, None) => valid.iter().next(),
            (Direction::Forward, Some(at)) => valid.iter().find(|i| *i > at),
            (Direction::Backward, None) => valid.iter().last(),
            (Direction::Backward, Some(at)) => valid.iter().take_while(|i| *i < at).last(),
        };
        self.at = next.or(self.at);
        Ok(next.is_some())
    }
}

impl ExecNode for AppendNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        if let Some(mut far) = self.far.take() {
            let found = match direction {
                Direction::Forward => self.next_with(s, es, &mut far),
                Direction::Backward => {
                    Err(SqlError::internal("an asynchronous append does not go backward"))
                }
            };
            self.far = Some(far);
            return found;
        }
        if self.at.is_none() && !self.go(s, es, direction)? {
            return Ok(None);
        }
        while let Some(at) = self.at {
            s.check()?;
            if let Some(row) = self.children.next(s, es, at, direction)? {
                return Ok(Some(row));
            }
            if !self.go(s, es, direction)? {
                break;
            }
        }
        Ok(None)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        if let Some(far) = &mut self.far {
            far.reset(s, es, &mut self.children.plans)?;
        }
        self.at = None;
        self.children.rescan(s, es, changed)
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.children.bound(rows);
    }

    fn place_in(&self, es: &EState, table: Oid) -> Option<Place> {
        let mut found = self.children.plans.iter().flatten().filter_map(|p| p.place_in(es, table));
        // The same table twice is that of a union.
        found.next().filter(|_| found.next().is_none())
    }

    fn facts(&self) -> Facts {
        self.children.facts()
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        self.children.plans.iter().flatten().for_each(|plan| see(plan, Detail::None));
    }
}

/// Plans whose rows are in order, with all their rows in that order.
pub(super) struct MergeAppendNode {
    children: Children,
    merged: Merged,
}

impl MergeAppendNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &MergeAppend) -> SqlResult<MergeAppendNode> {
        Ok(MergeAppendNode {
            children: Children::new(s, es, &n.mergeplans, n.part_prune_index, &n.apprelids)?,
            merged: Merged::new(SortKeys::new(
                s,
                &n.sort_col_idx,
                &n.sort_operators,
                &n.collations,
                &n.nulls_first,
            )?),
        })
    }
}

impl ExecNode for MergeAppendNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        s.check()?;
        let MergeAppendNode { children, merged } = self;
        let sources = if merged.is_started() { Bitmapset::new() } else { children.valid(s, es)? };
        merged.next(s, sources.iter(), |s, at| children.next(s, es, at, Direction::Forward))
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.merged.restart();
        self.children.rescan(s, es, changed)
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.children.bound(rows);
    }

    fn facts(&self) -> Facts {
        self.children.facts()
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        self.children.plans.iter().flatten().for_each(|plan| see(plan, Detail::None));
    }
}
