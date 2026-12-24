//! The join of two sides in the same order. Translated from executor/nodeMergejoin.c of the reference (see NOTICE).

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{Bitmapset, JoinType, MergeJoin, Node};

use super::join::{Pairs, env, right, unrecognized_join};
use super::{ExecNode, PlanNode, build};
use crate::expr::{Context, Env, Program};
use crate::lookup::{EQUAL, family_compare};
use crate::rows::RowStore;
use crate::sort::SortKeys;
use crate::state::{EState, Slot};
use crate::typing::need;

/// What the values a row is joined by say of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    Matchable,
    /// It has a null, so it joins with none.
    Nonmatchable,
    /// There are no more rows that can join.
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    InitializeOuter,
    InitializeInner,
    JoinTuples,
    NextOuter,
    TestOuter,
    NextInner,
    SkipTest,
    SkipOuterAdvance,
    SkipInnerAdvance,
    EndOuter,
    EndInner,
}

/// The inner side, which goes back to a mark to join its rows with another outer row of the same values.
struct Inner {
    child: PlanNode,
    /// Whether it ever goes back.
    marks: bool,
    /// The rows since the mark, and which one is next.
    rows: RowStore,
    at: usize,
    mark: usize,
    ended: bool,
}

impl Inner {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if self.at < self.rows.len() {
            self.at += 1;
            return self.rows.get(s, self.at - 1);
        }
        if self.ended {
            return Ok(None);
        }
        let row = self.child.next(s, es, Direction::Forward)?;
        match &row {
            Some(row) if self.marks => {
                self.rows.push(s, row.clone())?;
                self.at += 1;
            }
            Some(_) => {}
            None => self.ended = true,
        }
        Ok(row)
    }

    fn mark(&mut self) {
        if self.at == self.rows.len() {
            self.rows.clear();
            self.at = 0;
        }
        self.mark = self.at;
    }

    fn restore(&mut self) {
        self.at = self.mark;
    }
}

/// The expressions a side is joined by, and their values for its row.
struct Side {
    keys: Vec<Program>,
    values: Vec<Option<Datum>>,
    /// Whether the nulls of the first one are the last rows and those rows are of no use.
    null_ends: bool,
}

impl Side {
    fn new(
        s: &mut Session,
        env: &Env<'_>,
        clauses: &[Node],
        argument: usize,
        null_ends: bool,
    ) -> SqlResult<Side> {
        let mut keys = Vec::with_capacity(clauses.len());
        for clause in clauses {
            let Node::OpExpr(clause) = clause else {
                return Err(SqlError::internal("mergejoin clause is not an OpExpr"));
            };
            keys.push(Program::new(s, env, need(clause.args.get(argument))?)?);
        }
        Ok(Side { values: vec![None; keys.len()], keys, null_ends })
    }

    fn evaluate(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Found> {
        let mut found = Found::Matchable;
        for (i, key) in self.keys.iter_mut().enumerate() {
            self.values[i] = key.eval(s, cx)?;
            if self.values[i].is_none() {
                if i == 0 && self.null_ends {
                    found = Found::End;
                } else if found == Found::Matchable {
                    found = Found::Nonmatchable;
                }
            }
        }
        Ok(found)
    }
}

pub(super) struct MergeJoinNode {
    outer: PlanNode,
    inner: Inner,
    pairs: Pairs,
    outer_side: Side,
    inner_side: Side,
    keys: SortKeys,
    /// Whether the condition of the join is never met.
    never: bool,
    state: State,
    outer_row: Option<Slot>,
    inner_row: Option<Slot>,
    marked: Option<Slot>,
    matched_outer: bool,
    matched_inner: bool,
}

/// What a turn of the machine gives.
enum Turn {
    Again,
    Row(Slot),
    End,
}

fn given(row: Option<Slot>) -> Turn {
    row.map_or(Turn::Again, Turn::Row)
}

/// Whether some conditions are all constants, and whether one of them is not met.
fn constant(quals: &[Node]) -> Option<bool> {
    let mut never = false;
    for qual in quals {
        let Node::Const(value) = qual else { return None };
        never |= value.constvalue != Some(Datum::Bool(true));
    }
    Some(never)
}

#[cold]
fn not_mergeable(kind: &str) -> SqlError {
    SqlError::new(
        states::FEATURE_NOT_SUPPORTED,
        format!("{kind} JOIN is only supported with merge-joinable join conditions"),
    )
}

#[cold]
fn out_of_order() -> SqlError {
    SqlError::internal("mergejoin input data is out of order")
}

impl MergeJoinNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &MergeJoin) -> SqlResult<MergeJoinNode> {
        use JoinType::{
            JoinAnti, JoinFull, JoinInner, JoinLeft, JoinRight, JoinRightAnti, JoinSemi,
        };
        let outer = build(s, es, need(n.join.plan.lefttree.as_ref())?)?;
        let child = build(s, es, right(&n.join.plan)?)?;
        let pairs = Pairs::new(s, es, &n.join, &outer, &child)?;
        let never = match pairs.kind {
            JoinInner | JoinSemi | JoinLeft | JoinAnti => false,
            JoinRight | JoinRightAnti => {
                constant(&n.join.joinqual).ok_or_else(|| not_mergeable("RIGHT"))?
            }
            JoinFull => constant(&n.join.joinqual).ok_or_else(|| not_mergeable("FULL"))?,
            other => return Err(unrecognized_join(other)),
        };
        let nulls_last = n.merge_nulls_first.first() == Some(&false);
        let env = env(es, &outer, &child);
        let ends = nulls_last && !pairs.fills_outer();
        let outer_side = Side::new(s, &env, &n.mergeclauses, 0, ends)?;
        let ends = nulls_last && !pairs.fills_inner();
        let inner_side = Side::new(s, &env, &n.mergeclauses, 1, ends)?;
        let mut functions = Vec::with_capacity(n.mergeclauses.len());
        for (i, clause) in n.mergeclauses.iter().enumerate() {
            let Node::OpExpr(clause) = clause else { continue };
            let family = n.merge_families.get(i).copied().unwrap_or_default();
            let (function, strategy, ..) = family_compare(s, clause.opno, family)?;
            if strategy != EQUAL {
                return Err(SqlError::internal(format!(
                    "cannot merge using non-equality operator {}",
                    clause.opno
                )));
            }
            functions.push((
                function,
                n.merge_collations.get(i).copied().unwrap_or_default(),
                n.merge_reversals.get(i).copied().unwrap_or(false),
                n.merge_nulls_first.get(i).copied().unwrap_or(false),
            ));
        }
        Ok(MergeJoinNode {
            keys: SortKeys::of_functions(s, &functions)?,
            inner: Inner {
                child,
                marks: !n.skip_mark_restore,
                rows: RowStore::default(),
                at: 0,
                mark: 0,
                ended: false,
            },
            outer,
            pairs,
            outer_side,
            inner_side,
            never,
            state: State::InitializeOuter,
            outer_row: None,
            inner_row: None,
            marked: None,
            matched_outer: false,
            matched_inner: false,
        })
    }

    fn compare(&mut self, s: &mut Session) -> SqlResult<Ordering> {
        let mut both_null = false;
        for (i, (a, b)) in self.outer_side.values.iter().zip(&self.inner_side.values).enumerate() {
            if a.is_none() && b.is_none() {
                both_null = true;
                continue;
            }
            let order = self.keys.compare_values(s, i, a.as_ref(), b.as_ref())?;
            if order.is_ne() {
                return Ok(order);
            }
        }
        // Two nulls are not equal: the inner side goes on.
        Ok(if both_null || self.never { Ordering::Greater } else { Ordering::Equal })
    }

    fn next_outer(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Found> {
        self.outer_row = self.outer.next(s, es, Direction::Forward)?;
        self.matched_outer = false;
        let Some(row) = &self.outer_row else { return Ok(Found::End) };
        self.outer_side.evaluate(s, &Context::new(es).joined(Some(row), None))
    }

    fn next_inner(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Found> {
        self.inner_row = self.inner.next(s, es)?;
        self.matched_inner = false;
        self.see_inner(s, es)
    }

    fn see_inner(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Found> {
        let Some(row) = &self.inner_row else { return Ok(Found::End) };
        self.inner_side.evaluate(s, &Context::new(es).joined(None, Some(row)))
    }

    /// The row of the outer side, when it had no match and has to be given.
    fn unmatched_outer(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if !self.pairs.fills_outer() || self.matched_outer {
            return Ok(None);
        }
        self.matched_outer = true;
        match &self.outer_row {
            Some(row) => self.pairs.outer_alone(s, es, row),
            None => Ok(None),
        }
    }

    fn unmatched_inner(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if !self.pairs.fills_inner() || self.matched_inner {
            return Ok(None);
        }
        self.matched_inner = true;
        match &self.inner_row {
            Some(row) => self.pairs.inner_alone(s, es, row),
            None => Ok(None),
        }
    }

    /// Where to go when the outer side ends: the inner rows that are left may have to be given.
    fn outer_ended(&mut self) -> Turn {
        if self.pairs.fills_inner() && self.inner_row.is_some() {
            self.state = State::EndOuter;
            return Turn::Again;
        }
        Turn::End
    }

    fn turn(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Turn> {
        match self.state {
            State::InitializeOuter => match self.next_outer(s, es)? {
                Found::Matchable => self.state = State::InitializeInner,
                Found::Nonmatchable => return self.unmatched_outer(s, es).map(given),
                Found::End if self.pairs.fills_inner() => {
                    self.state = State::EndOuter;
                    self.matched_inner = true;
                }
                Found::End => return Ok(Turn::End),
            },
            State::InitializeInner => match self.next_inner(s, es)? {
                Found::Matchable => self.state = State::SkipTest,
                Found::Nonmatchable => return self.unmatched_inner(s, es).map(given),
                Found::End if self.pairs.fills_outer() => {
                    self.state = State::EndInner;
                    self.matched_outer = false;
                }
                Found::End => return Ok(Turn::End),
            },
            State::JoinTuples => return self.join_tuples(s, es).map(given),
            State::NextInner => {
                if let Some(row) = self.unmatched_inner(s, es)? {
                    return Ok(Turn::Row(row));
                }
                self.state = match self.next_inner(s, es)? {
                    Found::Matchable => match self.compare(s)? {
                        Ordering::Equal => State::JoinTuples,
                        Ordering::Less => State::NextOuter,
                        Ordering::Greater => return Err(out_of_order()),
                    },
                    Found::Nonmatchable => State::NextOuter,
                    Found::End => {
                        self.inner_row = None;
                        State::NextOuter
                    }
                };
            }
            State::NextOuter => {
                if let Some(row) = self.unmatched_outer(s, es)? {
                    return Ok(Turn::Row(row));
                }
                match self.next_outer(s, es)? {
                    Found::Matchable => self.state = State::TestOuter,
                    Found::Nonmatchable => {}
                    Found::End => return Ok(self.outer_ended()),
                }
            }
            State::TestOuter => return self.test_outer(s, es),
            State::SkipTest => {
                self.state = match self.compare(s)? {
                    Ordering::Equal => {
                        self.inner.mark();
                        self.marked = self.inner_row.clone();
                        State::JoinTuples
                    }
                    Ordering::Less => State::SkipOuterAdvance,
                    Ordering::Greater => State::SkipInnerAdvance,
                };
            }
            State::SkipOuterAdvance => {
                if let Some(row) = self.unmatched_outer(s, es)? {
                    return Ok(Turn::Row(row));
                }
                match self.next_outer(s, es)? {
                    Found::Matchable => self.state = State::SkipTest,
                    Found::Nonmatchable => {}
                    Found::End => return Ok(self.outer_ended()),
                }
            }
            State::SkipInnerAdvance => {
                if let Some(row) = self.unmatched_inner(s, es)? {
                    return Ok(Turn::Row(row));
                }
                self.inner.mark();
                match self.next_inner(s, es)? {
                    Found::Matchable => self.state = State::SkipTest,
                    Found::Nonmatchable => {}
                    Found::End if self.pairs.fills_outer() && self.outer_row.is_some() => {
                        self.state = State::EndInner;
                    }
                    Found::End => return Ok(Turn::End),
                }
            }
            State::EndOuter => {
                if let Some(row) = self.unmatched_inner(s, es)? {
                    return Ok(Turn::Row(row));
                }
                self.inner.mark();
                self.next_inner(s, es)?;
                if self.inner_row.is_none() {
                    return Ok(Turn::End);
                }
            }
            State::EndInner => {
                if let Some(row) = self.unmatched_outer(s, es)? {
                    return Ok(Turn::Row(row));
                }
                self.next_outer(s, es)?;
                if self.outer_row.is_none() {
                    return Ok(Turn::End);
                }
            }
        }
        Ok(Turn::Again)
    }

    fn join_tuples(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        self.state = State::NextInner;
        let (Some(outer), Some(inner)) = (&self.outer_row, &self.inner_row) else {
            return Err(SqlError::internal("a merge join has no pair to join"));
        };
        if !self.pairs.joins(s, es, outer, inner)? {
            return Ok(None);
        }
        (self.matched_outer, self.matched_inner) = (true, true);
        if self.pairs.kind == JoinType::JoinAnti || self.pairs.single {
            self.state = State::NextOuter;
        }
        if matches!(self.pairs.kind, JoinType::JoinAnti | JoinType::JoinRightAnti) {
            return Ok(None);
        }
        self.pairs.row(s, es, outer, inner)
    }

    /// Whether the new outer row has the same values as the last one, whose inner rows are after the mark.
    fn test_outer(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Turn> {
        let Some(marked) = &self.marked else {
            return Err(SqlError::internal("a merge join has no mark to go back to"));
        };
        self.inner_side.evaluate(s, &Context::new(es).joined(None, Some(marked)))?;
        match self.compare(s)? {
            Ordering::Equal => {
                if self.inner.marks {
                    self.inner.restore();
                    self.inner_row = self.marked.clone();
                }
                self.state = State::JoinTuples;
            }
            Ordering::Greater => match self.see_inner(s, es)? {
                Found::Matchable => self.state = State::SkipTest,
                Found::Nonmatchable => self.state = State::SkipInnerAdvance,
                Found::End if self.pairs.fills_outer() => self.state = State::EndInner,
                Found::End => return Ok(Turn::End),
            },
            Ordering::Less => return Err(out_of_order()),
        }
        Ok(Turn::Again)
    }
}

impl ExecNode for MergeJoinNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        loop {
            s.check()?;
            match self.turn(s, es)? {
                Turn::Again => {}
                Turn::Row(row) => return Ok(Some(row)),
                Turn::End => return Ok(None),
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.state = State::InitializeOuter;
        (self.matched_outer, self.matched_inner) = (false, false);
        (self.outer_row, self.inner_row, self.marked) = (None, None, None);
        self.outer.rescan(s, es, changed)?;
        self.inner.rows.clear();
        (self.inner.at, self.inner.mark, self.inner.ended) = (0, 0, false);
        self.inner.child.rescan(s, es, changed)
    }

    fn facts(&self) -> Facts {
        self.pairs.facts()
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.outer, Detail::None);
        see(&self.inner.child, Detail::None);
    }
}
