//! What the joins of all kinds do with a pair of rows. Translated from the common part of executor/nodeNestloop.c,
//! executor/nodeMergejoin.c and executor/nodeHashjoin.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::Facts;
use teseladb_rel_nodes::{Join, JoinType, Node};

use super::PlanNode;
use crate::expr::{Context, Env, Program, Projection, passes};
use crate::state::{EState, Slot};

pub(super) struct Pairs {
    pub kind: JoinType,
    /// Whether a row of the outer side needs no more than one of the inner side.
    pub single: bool,
    joined: Option<Program>,
    qual: Option<Program>,
    projection: Projection,
    /// Rows of nulls that stand for the one a side does not have.
    pub no_outer: Slot,
    pub no_inner: Slot,
    /// How many pairs did not meet the condition of the join, and how many rows those of the node.
    filtered: [u64; 2],
}

/// What the expressions of a join read.
pub(super) fn env<'a>(es: &'a Rc<EState>, outer: &PlanNode, inner: &PlanNode) -> Env<'a> {
    Env::joined(es, outer.desc.clone(), Some(inner.desc.clone()))
}

impl Pairs {
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        n: &Join,
        outer: &PlanNode,
        inner: &PlanNode,
    ) -> SqlResult<Pairs> {
        let env = env(es, outer, inner);
        Ok(Pairs {
            kind: n.jointype,
            single: n.inner_unique || n.jointype == JoinType::JoinSemi,
            joined: Program::qual(s, &env, &n.joinqual)?,
            qual: Program::qual(s, &env, &n.plan.qual)?,
            projection: Projection::node(s, &env, &n.plan.targetlist)?,
            no_outer: Slot::nulls(outer.desc.len()),
            no_inner: Slot::nulls(inner.desc.len()),
            filtered: [0; 2],
        })
    }

    pub fn facts(&self) -> Facts {
        Facts { filtered: self.filtered, ..Facts::default() }
    }

    /// Whether it gives the rows of the outer side that have no match.
    pub fn fills_outer(&self) -> bool {
        matches!(self.kind, JoinType::JoinLeft | JoinType::JoinAnti | JoinType::JoinFull)
    }

    /// Whether it gives the rows of the inner side that have no match.
    pub fn fills_inner(&self) -> bool {
        matches!(self.kind, JoinType::JoinRight | JoinType::JoinRightAnti | JoinType::JoinFull)
    }

    /// Whether two rows meet the conditions of the join.
    pub fn joins(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        outer: &Slot,
        inner: &Slot,
    ) -> SqlResult<bool> {
        let cx = Context::new(es).joined(Some(outer), Some(inner));
        let joins = passes(&mut self.joined, s, &cx)?;
        self.filtered[0] += u64::from(!joins);
        Ok(joins)
    }

    /// The row of a pair, when it meets the conditions of the node.
    pub fn row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        outer: &Slot,
        inner: &Slot,
    ) -> SqlResult<Option<Slot>> {
        let cx = Context::new(es).joined(Some(outer), Some(inner));
        if !passes(&mut self.qual, s, &cx)? {
            self.filtered[1] += 1;
            return Ok(None);
        }
        self.projection.slot(s, &cx, None).map(Some)
    }

    /// The row of one of the outer side without a match.
    pub fn outer_alone(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        outer: &Slot,
    ) -> SqlResult<Option<Slot>> {
        let inner = self.no_inner.clone();
        self.row(s, es, outer, &inner)
    }

    /// The row of one of the inner side without a match.
    pub fn inner_alone(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        inner: &Slot,
    ) -> SqlResult<Option<Slot>> {
        let outer = self.no_outer.clone();
        self.row(s, es, &outer, inner)
    }
}

/// The child of a node on its right.
pub(super) fn right(n: &teseladb_rel_nodes::Plan) -> SqlResult<&Node> {
    crate::typing::need(n.righttree.as_ref())
}

/// The error of a kind of join a node does not do.
#[cold]
pub(super) fn unrecognized_join(kind: JoinType) -> SqlError {
    SqlError::internal(format!("unrecognized join type: {}", kind as i32))
}
