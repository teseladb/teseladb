//! The rows of a subquery in `FROM`. Translated from executor/nodeSubqueryscan.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{Bitmapset, SubqueryScan};

use super::scan::{Rows, ScanNode};
use super::{ExecNode, Place, PlanNode, build};
use crate::state::{EState, Slot};
use crate::typing::need;

impl Rows for PlanNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        PlanNode::next(self, s, es, direction)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        PlanNode::rescan(self, s, es, changed)
    }

    fn bound(&mut self, rows: Option<u64>) {
        PlanNode::bound(self, rows);
    }

    fn place_in(&self, es: &EState, table: Oid, _: &Place) -> Option<Place> {
        PlanNode::place_in(self, es, table)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(self, Detail::None);
    }
}

pub(super) fn subquery(
    s: &mut Session,
    es: &Rc<EState>,
    n: &SubqueryScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let plan = need(n.subplan.as_ref())?;
    let child = build(s, es, plan)?;
    Ok(Box::new(ScanNode::of_plan(s, es, &n.scan, (plan, child.desc.clone()), child)?))
}
