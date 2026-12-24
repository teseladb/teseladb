//! Aggregation: in one group, by the order of the rows, by a hash, or by several sets of columns at once. Translated from
//! executor/nodeAgg.c of the reference (see NOTICE).

pub(crate) mod calls;
mod hashed;
#[cfg(test)]
pub(super) mod tests;
pub(crate) mod value;

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{Agg, AggStrategy, Bitmapset, Node};

use self::calls::Calls;
use self::hashed::{Hashed, NoTables, grouped};
use self::value::Value;
use super::build::over;
use super::{ExecNode, PlanNode, build};
use crate::expr::{Context, Env, Parent, Program, Projection, passes};
use crate::hash::SameGroup;
use crate::sort::{SortKeys, Sorter};
use crate::state::{EState, Slot};
use crate::typing::need;

/// The sets of columns that are grouped by in one pass over the rows in an order.
struct Phase {
    /// How many of the columns each set has and which, from the longest one; empty without sets.
    lengths: Vec<usize>,
    sets: Vec<Bitmapset>,
    /// Whether the rows come in one group.
    plain: bool,
    columns: usize,
    same: SameGroup,
    /// The sort that gives the rows, for all but the first one.
    sort: Option<Sorter>,
}

impl Phase {
    fn new(s: &mut Session, n: &Agg, first: bool) -> SqlResult<Phase> {
        let mut lengths = Vec::with_capacity(n.grouping_sets.len());
        for set in &n.grouping_sets {
            let Node::List(set) = set else {
                return Err(SqlError::internal("a grouping set is not a list"));
            };
            lengths.push(set.len());
        }
        let sort = match n.plan.lefttree.as_ref() {
            Some(Node::Sort(sort)) if !first => {
                let (columns, operators) = (&sort.sort_col_idx, &sort.sort_operators);
                let keys =
                    SortKeys::new(s, columns, operators, &sort.collations, &sort.nulls_first)?;
                Some(Sorter::new(keys))
            }
            _ if !first => return Err(SqlError::internal("a pass of an aggregation has no sort")),
            _ => None,
        };
        Ok(Phase {
            sets: lengths.iter().map(|l| grouped(&n.grp_col_idx[..*l])).collect(),
            lengths,
            plain: n.aggstrategy == AggStrategy::AggPlain,
            columns: n.grp_col_idx.len(),
            same: SameGroup::new(s, &n.grp_col_idx, &n.grp_operators, &n.grp_collations)?,
            sort,
        })
    }

    /// How many groups are open at a time.
    fn count(&self) -> usize {
        self.sets.len().max(1)
    }
}

pub(super) struct AggNode {
    child: PlanNode,
    calls: Calls,
    qual: Option<Program>,
    projection: Projection,
    results: Vec<Option<Datum>>,
    phases: Vec<Phase>,
    phase: usize,
    /// The states of each set of the phase.
    groups: Vec<Vec<Value>>,
    hashed: Option<Hashed>,
    /// The columns of each table.
    table_sets: Vec<Bitmapset>,
    /// Whether the tables have every row, and whether their groups are being given.
    filled: bool,
    from_tables: bool,
    /// The first row of the group, and that of the next one.
    first: Option<Slot>,
    next_first: Option<Slot>,
    /// The last set that was given for the group.
    projected: Option<usize>,
    input_done: bool,
    done: bool,
    /// The columns of every set.
    all: Bitmapset,
    params: Bitmapset,
    /// How many groups did not meet the condition.
    filtered: u64,
}

impl AggNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Agg) -> SqlResult<AggNode> {
        use AggStrategy::{AggHashed, AggMixed};
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let mut parts = vec![n];
        for part in &n.chain {
            let Node::Agg(part) = part else {
                return Err(SqlError::internal("a part of an aggregation is not one"));
            };
            parts.push(part);
        }
        let by_hash = |n: &&Agg| matches!(n.aggstrategy, AggHashed | AggMixed);
        let tables: Vec<&Agg> = parts.iter().copied().filter(by_hash).collect();
        let mut phases = Vec::new();
        for part in parts.iter().filter(|n| !by_hash(n)) {
            // The first pass reads the child, also when the node itself groups by hash.
            let first = phases.is_empty();
            phases.push(Phase::new(s, part, first)?);
        }
        let mut all = Bitmapset::new();
        let table_sets: Vec<_> = tables.iter().map(|n| grouped(&n.grp_col_idx)).collect();
        for set in &table_sets {
            all = all.union(set);
        }
        for set in phases.iter().filter_map(|p| p.sets.first()) {
            all = all.union(set);
        }
        let grouping_sets = !n.grouping_sets.is_empty();
        let env = Env { parent: Parent::Agg, grouping_sets, ..over(es, Some(&child)) };
        let projection = Projection::node(s, &env, &n.plan.targetlist)?;
        let qual = Program::qual(s, &env, &n.plan.qual)?;
        let sets = phases.iter().map(Phase::count).max().unwrap_or(0);
        let calls = Calls::new(s, &env, n.aggsplit, sets)?;
        let width = child.desc.len();
        let hashed = if tables.is_empty() {
            None
        } else {
            Some(Hashed::new(s, n, &tables, &all, calls.len(), width)?)
        };
        Ok(AggNode {
            child,
            calls,
            qual,
            projection,
            results: Vec::new(),
            from_tables: phases.is_empty(),
            phases,
            phase: 0,
            groups: std::iter::repeat_with(Vec::new).take(sets).collect(),
            hashed,
            table_sets,
            filled: false,
            first: None,
            next_first: None,
            projected: None,
            input_done: false,
            done: false,
            all,
            params: n.agg_params.clone(),
            filtered: 0,
        })
    }

    /// The next row of the phase, which is also kept for the sort of the next one.
    fn fetch(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        let row = match self.phases.get_mut(self.phase).and_then(|p| p.sort.as_mut()) {
            Some(sort) => {
                s.check()?;
                sort.next(s, Direction::Forward)?
            }
            None => self.child.next(s, es, Direction::Forward)?,
        };
        let next = self.phases.get_mut(self.phase + 1).and_then(|p| p.sort.as_mut());
        if let (Some(row), Some(sort)) = (&row, next) {
            sort.push(s, row.clone())?;
        }
        Ok(row)
    }

    /// Adds a row to its groups.
    fn add(&mut self, s: &mut Session, es: &Rc<EState>, row: &Slot) -> SqlResult<()> {
        let open = if self.from_tables { 0 } else { self.phases[self.phase].count() };
        let cx = Context::new(es).joined(Some(row), None);
        let groups = &mut self.groups[..open];
        match &mut self.hashed {
            // The tables take the rows of the first pass.
            Some(hashed) if self.phase == 0 => {
                let calls = &self.calls;
                hashed.enter(s, row, &mut |states| states.extend(calls.start()))?;
                self.calls.advance(s, &cx, groups, hashed)
            }
            _ => self.calls.advance(s, &cx, groups, &mut NoTables),
        }
    }

    /// The row of a group, when it passes the condition of the node.
    fn project(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        row: &Slot,
        set: Option<&Bitmapset>,
    ) -> SqlResult<Option<Slot>> {
        let cx = Context {
            results: &self.results,
            grouped: set,
            ..Context::new(es).joined(Some(row), None)
        };
        if !passes(&mut self.qual, s, &cx)? {
            self.filtered += 1;
            return Ok(None);
        }
        self.projection.slot(s, &cx, Some(row)).map(Some)
    }

    /// The next group of the rows in order.
    fn next_in_order(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        while !self.done {
            s.check()?;
            let mut count = self.phases[self.phase].count();
            let mut reset = match self.projected {
                Some(set) if set < count => set + 1,
                _ => count,
            };
            if self.input_done && self.projected.is_some_and(|set| set + 1 >= count) {
                if self.phase + 1 < self.phases.len() {
                    if let Some(sort) = &mut self.phases[self.phase].sort {
                        sort.restart(None);
                    }
                    self.phase += 1;
                    if let Some(sort) = &mut self.phases[self.phase].sort {
                        sort.finish(s)?;
                    }
                    (self.input_done, self.projected) = (false, None);
                    count = self.phases[self.phase].count();
                    reset = count;
                } else if let Some(hashed) = &mut self.hashed {
                    (self.filled, self.from_tables) = (true, true);
                    hashed.first_set();
                    return self.next_from_tables(s, es);
                } else {
                    self.done = true;
                    break;
                }
            }
            let next = self.projected.filter(|set| set + 1 < count).map(|set| set + 1);
            if self.input_done || self.set_ends(s, next)? {
                self.projected = Some(self.projected.map_or(0, |set| set + 1));
            } else {
                self.projected = Some(0);
                if self.next_first.is_none() {
                    self.next_first = self.fetch(s, es)?;
                    if self.next_first.is_none() && !self.no_rows() {
                        if self.done {
                            return Ok(None);
                        }
                        continue;
                    }
                }
                for set in 0..reset {
                    self.calls.restart(set);
                    self.groups[set].clear();
                    self.groups[set].extend(self.calls.start());
                }
                if let Some(row) = self.next_first.take() {
                    self.read_group(s, es, row)?;
                }
            }
            if let Some(row) = self.end_set(s, es)? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    /// Whether the next row is of another group of the set that is next, which is a part of the last one.
    fn set_ends(&mut self, s: &mut Session, next: Option<usize>) -> SqlResult<bool> {
        let phase = &mut self.phases[self.phase];
        let length = next.and_then(|set| phase.lengths.get(set)).copied().unwrap_or(0);
        if phase.plain || length == 0 {
            return Ok(false);
        }
        match (&self.next_first, &self.first) {
            (Some(row), Some(first)) => {
                Ok(!phase.same.test_first(s, length, &row.row, &first.row)?)
            }
            _ => Ok(false),
        }
    }

    /// Without rows, only the sets without columns have a group; `false` when there is none.
    fn no_rows(&mut self) -> bool {
        let phase = &self.phases[self.phase];
        if phase.lengths.is_empty() {
            self.done = true;
            return phase.plain;
        }
        self.input_done = true;
        let empty = phase.lengths.iter().position(|length| *length == 0);
        self.projected = Some(empty.unwrap_or(phase.lengths.len()));
        empty.is_some()
    }

    /// Reads the rows of a group, from its first one.
    fn read_group(&mut self, s: &mut Session, es: &Rc<EState>, first: Slot) -> SqlResult<()> {
        self.first = Some(first.clone());
        let mut row = first.clone();
        loop {
            self.add(s, es, &row)?;
            let Some(next) = self.fetch(s, es)? else {
                if let Some(hashed) = self.hashed.as_mut().filter(|_| self.phase == 0) {
                    hashed.finish(s)?;
                }
                if self.phases[self.phase].lengths.is_empty() {
                    self.done = true;
                } else {
                    self.input_done = true;
                }
                return Ok(());
            };
            let phase = &mut self.phases[self.phase];
            if !phase.plain && phase.columns > 0 && !phase.same.test(s, &first.row, &next.row)? {
                self.next_first = Some(next);
                return Ok(());
            }
            row = next;
        }
    }

    /// The row of the set that ends.
    fn end_set(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        let set = self.projected.unwrap_or(0);
        let columns = self.phases[self.phase].sets.get(set).cloned();
        let row = match (&self.first, &columns) {
            (None, _) => Slot::nulls(self.child.desc.len()),
            // The columns the set does not group by are null.
            (Some(first), Some(columns)) if !self.all.is_subset(columns) => {
                let mut row: Vec<_> = first.row.0.clone();
                for column in self.all.difference(columns).iter() {
                    row[column - 1] = None;
                }
                Slot::new(Row(row))
            }
            (Some(first), _) => first.clone(),
        };
        let cx = Context::new(es).joined(Some(&row), None);
        self.calls.end(s, &cx, set, &mut self.groups[set], &mut self.results)?;
        self.project(s, es, &row, columns.as_ref())
    }

    /// The next group of the tables.
    fn next_from_tables(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        while !self.done {
            s.check()?;
            let Some(hashed) = &mut self.hashed else { break };
            if let Some((set, row, states)) = hashed.next() {
                let cx = Context::new(es).joined(Some(&row), None);
                self.calls.end(s, &cx, 0, states, &mut self.results)?;
                let columns = self.table_sets[set].clone();
                if let Some(row) = self.project(s, es, &row, Some(&columns))? {
                    return Ok(Some(row));
                }
                continue;
            }
            self.refill(s, es)?;
        }
        Ok(None)
    }

    /// Fills the tables with some of the rows that did not fit.
    fn refill(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let Some(hashed) = &mut self.hashed else { return Ok(()) };
        let Some(mut refill) = hashed.next_batch(s) else {
            self.done = true;
            return Ok(());
        };
        while let Some((hash, row)) = refill.batch.next(s)? {
            s.check()?;
            let calls = &self.calls;
            let mut start = |states: &mut Vec<Value>| states.extend(calls.start());
            if hashed.enter_again(s, &mut refill, (hash, &row), &mut start)? {
                let cx = Context::new(es).joined(Some(&row), None);
                self.calls.advance(s, &cx, &mut [], hashed)?;
            }
        }
        hashed.finish_batch(s, refill)
    }
}

impl ExecNode for AggNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        s.check()?;
        if self.done {
            return Ok(None);
        }
        if !self.from_tables {
            return self.next_in_order(s, es);
        }
        if !self.filled {
            while let Some(row) = self.fetch(s, es)? {
                self.add(s, es, &row)?;
            }
            if let Some(hashed) = &mut self.hashed {
                hashed.finish(s)?;
            }
            self.filled = true;
        }
        self.next_from_tables(s, es)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.done = false;
        if let Some(hashed) = &mut self.hashed {
            // The same groups are given again when nothing they come from changed.
            if self.phases.is_empty()
                && self.filled
                && !hashed.ever_spilled
                && !self.child.reads(changed)
                && !changed.overlaps(&self.params)
            {
                hashed.first_set();
                return Ok(());
            }
            hashed.restart();
        }
        self.filled = false;
        self.from_tables = self.phases.is_empty();
        self.phase = 0;
        for sort in self.phases.iter_mut().filter_map(|p| p.sort.as_mut()) {
            sort.restart(None);
        }
        (0..self.groups.len()).for_each(|set| self.calls.restart(set));
        (self.first, self.next_first, self.projected) = (None, None, None);
        self.input_done = false;
        self.child.rescan(s, es, changed)
    }

    fn facts(&self) -> Facts {
        let detail = self.hashed.as_ref().map_or(Detail::None, |h| Detail::Agg(h.report()));
        Facts { filtered: [self.filtered, 0], detail, ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}
