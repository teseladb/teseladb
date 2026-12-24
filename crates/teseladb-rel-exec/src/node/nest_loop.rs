//! The join that reads the inner side once for each row of the outer side. Translated from executor/nodeNestloop.c of the
//! reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{Bitmapset, JoinType, NestLoop, Node};

use super::join::{Pairs, right, unrecognized_join};
use super::lookup_join::Outers;
use super::{ExecNode, PlanNode, build};
use crate::state::{EState, ParamExec, Slot};
use crate::typing::need;

pub(super) struct NestLoopNode {
    outer: PlanNode,
    inner: PlanNode,
    pairs: Pairs,
    /// The parameters of the inner side, with the column of the outer row each one is.
    given: Vec<(i32, i16)>,
    params: Bitmapset,
    /// The parameters that changed and the inner side does not know yet.
    changed: Bitmapset,
    /// The row of the outer side, with whether it had a match.
    current: Option<(Slot, bool)>,
    outers: Outers,
}

impl NestLoopNode {
    /// With `together` above one, that many rows of the outer side look for their pairs at a time.
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        n: &NestLoop,
        together: i32,
    ) -> SqlResult<NestLoopNode> {
        use JoinType::{JoinAnti, JoinInner, JoinLeft, JoinSemi};
        let outer = build(s, es, need(n.join.plan.lefttree.as_ref())?)?;
        let inner = build(s, es, right(&n.join.plan)?)?;
        let pairs = Pairs::new(s, es, &n.join, &outer, &inner)?;
        if !matches!(pairs.kind, JoinInner | JoinSemi | JoinLeft | JoinAnti) {
            return Err(unrecognized_join(pairs.kind));
        }
        let mut given = Vec::with_capacity(n.nest_params.len());
        for param in &n.nest_params {
            let var = match param {
                Node::NestLoopParam(param) => param.paramval.as_ref().map(|v| (param.paramno, v)),
                _ => None,
            };
            let (paramno, var) =
                var.ok_or_else(|| SqlError::internal("a parameter of a join is not a column"))?;
            given.push((paramno, var.varattno));
        }
        let params = given.iter().filter_map(|(id, _)| usize::try_from(*id).ok()).collect();
        let changed = Bitmapset::new();
        let outers = Outers::new(together);
        Ok(NestLoopNode { outer, inner, pairs, given, params, changed, current: None, outers })
    }
}

impl NestLoopNode {
    /// Sets the parameters of the inner side.
    fn give(&self, es: &Rc<EState>, outer: &Slot) -> SqlResult<()> {
        for (id, column) in &self.given {
            es.set_param(*id, ParamExec::Value(outer.get(*column).cloned()))?;
        }
        Ok(())
    }

    /// The next row of the outer side. When the inner side finds the pairs of many at once, some more are read.
    fn next_outer(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if let Some(row) = self.outers.ready.pop_front() {
            return Ok(Some(row));
        }
        if self.outers.ended {
            return Ok(None);
        }
        for _ in 0..self.outers.next_size() {
            s.check()?;
            let Some(row) = self.outer.next(s, es, Direction::Forward)? else {
                self.outers.ended = true;
                break;
            };
            self.give(es, &row)?;
            self.outers.ready.push_back(row);
            if !self.inner.kind.ahead(s, es)? {
                self.outers.stop();
                break;
            }
        }
        if self.outers.ready.is_empty() && !self.outers.ended {
            return self.outer.next(s, es, Direction::Forward);
        }
        Ok(self.outers.ready.pop_front())
    }
}

impl ExecNode for NestLoopNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        loop {
            s.check()?;
            let (outer, matched) = match self.current.take() {
                Some(current) => current,
                None => {
                    let Some(outer) = self.next_outer(s, es)? else { return Ok(None) };
                    self.give(es, &outer)?;
                    let changed = std::mem::take(&mut self.changed).union(&self.params);
                    self.inner.rescan(s, es, &changed)?;
                    (outer, false)
                }
            };
            let Some(inner) = self.inner.next(s, es, Direction::Forward)? else {
                if !matched
                    && self.pairs.fills_outer()
                    && let Some(row) = self.pairs.outer_alone(s, es, &outer)?
                {
                    return Ok(Some(row));
                }
                continue;
            };
            if !self.pairs.joins(s, es, &outer, &inner)? {
                self.current = Some((outer, matched));
                continue;
            }
            if self.pairs.kind == JoinType::JoinAnti {
                continue;
            }
            let row = self.pairs.row(s, es, &outer, &inner)?;
            if !self.pairs.single {
                self.current = Some((outer, true));
            }
            if row.is_some() {
                return Ok(row);
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.current = None;
        self.outers.restart();
        // The inner side starts again with each row of the outer one.
        self.changed = self.changed.union(changed);
        self.outer.rescan(s, es, changed)
    }

    fn facts(&self) -> Facts {
        self.pairs.facts()
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.outer, Detail::None);
        see(&self.inner, Detail::None);
    }
}
