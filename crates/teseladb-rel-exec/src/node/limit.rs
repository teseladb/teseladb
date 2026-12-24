//! `LIMIT`, `OFFSET` and `FETCH`. Translated from executor/nodeLimit.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{Bitmapset, Limit, LimitOption};

use super::{ExecNode, PlanNode, build};
use crate::expr::{Context, Env, Program};
use crate::hash::same_columns;
use crate::lookup::{Site, operator_function};
use crate::state::{EState, Slot};
use crate::typing::need;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// The limits have to be worked out.
    Start,
    /// They are, and no row was read.
    Ready,
    /// There is no row in the window.
    Empty,
    Inside,
    /// Past the count, where there may be rows equal to the last one.
    Ties,
    /// The child gave its last row before the end of the window.
    ChildEnd,
    After,
    Before,
}

pub(super) struct LimitNode {
    child: PlanNode,
    offset: Option<Program>,
    count: Option<Program>,
    /// The columns that make a row equal to the last one, for `WITH TIES`.
    ties: Option<(Vec<i16>, Vec<Site>)>,
    skip: i64,
    most: Option<i64>,
    /// How many rows the child gave.
    position: i64,
    place: Place,
    /// The row given last.
    current: Option<Slot>,
    last: Option<Slot>,
}

impl LimitNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Limit) -> SqlResult<LimitNode> {
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let env = Env::new(es);
        let ties = match n.limit_option {
            LimitOption::LimitOptionCount => None,
            LimitOption::LimitOptionWithTies => {
                let mut equal = Vec::with_capacity(n.uniq_operators.len());
                for (operator, collation) in n.uniq_operators.iter().zip(&n.uniq_collations) {
                    let function = operator_function(s, *operator)?;
                    equal.push(Site::new(s, function, *collation)?);
                }
                Some((n.uniq_col_idx.clone(), equal))
            }
        };
        Ok(LimitNode {
            child,
            offset: Program::option(s, &env, n.limit_offset.as_ref())?,
            count: Program::option(s, &env, n.limit_count.as_ref())?,
            ties,
            skip: 0,
            most: None,
            position: 0,
            place: Place::Start,
            current: None,
            last: None,
        })
    }

    fn limits(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let cx = Context::new(es);
        let mut value = |program: &mut Option<Program>, state, text: &str| {
            let Some(program) = program else { return Ok(None) };
            let value = program.eval(s, &cx)?.map(|v| v.as_i64()).transpose()?;
            match value {
                Some(n) if n < 0 => Err(SqlError::new(state, text)),
                n => Ok(n),
            }
        };
        self.skip = value(
            &mut self.offset,
            states::INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE,
            "OFFSET must not be negative",
        )?
        .unwrap_or(0);
        self.most = value(
            &mut self.count,
            states::INVALID_ROW_COUNT_IN_LIMIT_CLAUSE,
            "LIMIT must not be negative",
        )?;
        (self.position, self.current, self.place) = (0, None, Place::Ready);
        let needed = self.most.filter(|_| self.ties.is_none());
        self.child.bound(needed.and_then(|n| n.checked_add(self.skip)).map(|n| n as u64));
        Ok(())
    }

    /// Whether the window ends with the row that is about to be read.
    fn is_last(&self) -> bool {
        self.most.is_some_and(|most| self.position - self.skip == most - 1)
    }

    fn keep_last(&mut self, row: &Slot) {
        if self.ties.is_some() && self.is_last() {
            self.last = Some(row.clone());
        }
    }

    fn first(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if self.most.is_some_and(|most| most <= 0) {
            self.place = Place::Empty;
            return Ok(None);
        }
        loop {
            let Some(row) = self.child.next(s, es, Direction::Forward)? else {
                self.place = Place::Empty;
                return Ok(None);
            };
            self.keep_last(&row);
            self.position += 1;
            if self.position > self.skip {
                self.place = Place::Inside;
                return Ok(Some(row));
            }
        }
    }

    fn forward(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if self.place == Place::Inside
            && self.most.is_some_and(|most| self.position - self.skip >= most)
        {
            if self.ties.is_none() {
                self.place = Place::After;
                return Ok(None);
            }
            self.place = Place::Ties;
        }
        let Some(row) = self.child.next(s, es, Direction::Forward)? else {
            self.place = Place::ChildEnd;
            return Ok(None);
        };
        if self.place == Place::Ties {
            if let (Some((columns, equal)), Some(last)) = (&mut self.ties, &self.last)
                && !same_columns(s, (&last.row, columns), (&row.row, columns), equal)?
            {
                self.place = Place::After;
                return Ok(None);
            }
        } else {
            self.keep_last(&row);
        }
        self.position += 1;
        Ok(Some(row))
    }

    fn back(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Slot> {
        let row = self.child.next(s, es, Direction::Backward)?;
        self.place = Place::Inside;
        row.ok_or_else(|| SqlError::internal("LIMIT subplan failed to run backwards"))
    }
}

impl ExecNode for LimitNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        s.check()?;
        if self.place == Place::Start {
            self.limits(s, es)?;
        }
        let forward = direction == Direction::Forward;
        let row = match self.place {
            Place::Ready if forward => self.first(s, es)?,
            Place::Start | Place::Ready | Place::Empty => None,
            Place::Inside | Place::Ties if forward => self.forward(s, es)?,
            Place::Inside | Place::Ties if self.position <= self.skip + 1 => {
                self.place = Place::Before;
                None
            }
            Place::Inside | Place::Ties => {
                let row = self.back(s, es)?;
                self.position -= 1;
                Some(row)
            }
            Place::ChildEnd | Place::After if forward => None,
            Place::ChildEnd => Some(self.back(s, es)?),
            Place::After if self.ties.is_some() => Some(self.back(s, es)?),
            Place::Before if !forward => None,
            // The child did not move when the window ended: its row is still the one given last.
            Place::After | Place::Before => {
                self.place = Place::Inside;
                return Ok(self.current.clone());
            }
        };
        if row.is_some() {
            self.current.clone_from(&row);
        }
        Ok(row)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        // A sort below has to know how many rows are wanted before it starts again.
        self.limits(s, es)?;
        self.child.rescan(s, es, changed)
    }

    fn place_in(&self, es: &EState, table: Oid) -> Option<super::Place> {
        self.child.place_in(es, table)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}
