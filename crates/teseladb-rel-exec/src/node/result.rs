//! Rows made of expressions alone, or of those of a child under a condition that does not change. Translated from
//! executor/nodeResult.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{Bitmapset, Node, ResultPlan};

use super::build::{left, over};
use super::{ExecNode, Place, PlanNode};
use crate::expr::{Context, Program, Projection, passes};
use crate::state::{EState, Slot};

pub(super) struct ResultNode {
    child: Option<PlanNode>,
    constant: Option<Program>,
    projection: Projection,
    check: bool,
    done: bool,
}

impl ResultNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &ResultPlan) -> SqlResult<ResultNode> {
        let child = left(s, es, &n.plan)?;
        let env = over(es, child.as_ref());
        // The condition is a list of them.
        let constant = match &n.resconstantqual {
            Some(Node::List(quals)) => Program::qual(s, &env, quals)?,
            other => Program::option(s, &env, other.as_ref())?,
        };
        let projection = Projection::node(s, &env, &n.plan.targetlist)?;
        Ok(ResultNode { child, check: constant.is_some(), constant, projection, done: false })
    }
}

impl ExecNode for ResultNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        s.check()?;
        let cx = Context::new(es);
        if std::mem::take(&mut self.check) && !passes(&mut self.constant, s, &cx)? {
            self.done = true;
        }
        if self.done {
            return Ok(None);
        }
        let Some(child) = &mut self.child else {
            self.done = true;
            return self.projection.slot(s, &cx, None).map(Some);
        };
        let Some(row) = child.next(s, es, direction)? else { return Ok(None) };
        self.projection.slot(s, &cx.joined(Some(&row), None), Some(&row)).map(Some)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        (self.done, self.check) = (false, self.constant.is_some());
        match &mut self.child {
            Some(child) => child.rescan(s, es, changed),
            None => Ok(()),
        }
    }

    fn bound(&mut self, rows: Option<u64>) {
        if let Some(child) = &mut self.child {
            child.bound(rows);
        }
    }

    fn place_in(&self, es: &EState, table: Oid) -> Option<Place> {
        self.child.as_ref()?.place_in(es, table)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        if let Some(child) = &self.child {
            see(child, Detail::None);
        }
    }
}
