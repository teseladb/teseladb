//! One row of each group of equal rows that come together. Translated from executor/nodeGroup.c and executor/nodeUnique.c
//! of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{Bitmapset, Group, Unique};

use super::build::over;
use super::{ExecNode, PlanNode, build};
use crate::expr::{Context, Program, Projection, passes};
use crate::hash::SameGroup;
use crate::state::{EState, Slot};
use crate::typing::need;

/// The first row of each group, seen as they come.
struct Firsts {
    child: PlanNode,
    same: SameGroup,
    last: Option<Slot>,
    done: bool,
}

impl Firsts {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        while !self.done {
            s.check()?;
            let Some(row) = self.child.next(s, es, Direction::Forward)? else {
                self.done = true;
                break;
            };
            if let Some(last) = &self.last
                && self.same.test(s, &last.row, &row.row)?
            {
                continue;
            }
            self.last = Some(row.clone());
            return Ok(Some(row));
        }
        Ok(None)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        (self.last, self.done) = (None, false);
        self.child.rescan(s, es, changed)
    }
}

pub(super) struct UniqueNode(Firsts);

impl UniqueNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Unique) -> SqlResult<UniqueNode> {
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let same = SameGroup::new(s, &n.uniq_col_idx, &n.uniq_operators, &n.uniq_collations)?;
        Ok(UniqueNode(Firsts { child, same, last: None, done: false }))
    }
}

impl ExecNode for UniqueNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        self.0.next(s, es)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.0.rescan(s, es, changed)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.0.child, Detail::None);
    }
}

pub(super) struct GroupNode {
    firsts: Firsts,
    qual: Option<Program>,
    projection: Projection,
    filtered: u64,
}

impl GroupNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Group) -> SqlResult<GroupNode> {
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let same = SameGroup::new(s, &n.grp_col_idx, &n.grp_operators, &n.grp_collations)?;
        let env = over(es, Some(&child));
        Ok(GroupNode {
            qual: Program::qual(s, &env, &n.plan.qual)?,
            projection: Projection::node(s, &env, &n.plan.targetlist)?,
            firsts: Firsts { child, same, last: None, done: false },
            filtered: 0,
        })
    }
}

impl ExecNode for GroupNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        while let Some(row) = self.firsts.next(s, es)? {
            let cx = Context::new(es).joined(Some(&row), None);
            if passes(&mut self.qual, s, &cx)? {
                return self.projection.slot(s, &cx, None).map(Some);
            }
            self.filtered += 1;
        }
        Ok(None)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.firsts.rescan(s, es, changed)
    }

    fn facts(&self) -> Facts {
        Facts { filtered: [self.filtered, 0], ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.firsts.child, Detail::None);
    }
}
