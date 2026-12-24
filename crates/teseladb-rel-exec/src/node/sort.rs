//! Rows in order, and rows kept to be read again. Translated from executor/nodeSort.c, executor/nodeIncrementalSort.c and
//! executor/nodeMaterial.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts, SortGroups};
use teseladb_rel_nodes::{Bitmapset, IncrementalSort, Material, Sort};

use super::{ExecNode, PlanNode, build};
use crate::hash::same_columns;
use crate::lookup::{Site, equality_of};
use crate::rows::{RowStore, step};
use crate::sort::{SortKeys, Sorter};
use crate::state::{EState, Slot};
use crate::typing::need;

fn keys(s: &mut Session, n: &Sort, from: usize) -> SqlResult<SortKeys> {
    SortKeys::new(
        s,
        &n.sort_col_idx[from..],
        &n.sort_operators[from..],
        &n.collations[from..],
        &n.nulls_first[from..],
    )
}

pub(super) struct SortNode {
    child: PlanNode,
    sorter: Sorter,
    /// How many rows are wanted, and how many were when the rows were sorted.
    bound: Option<u64>,
    bound_done: Option<u64>,
    done: bool,
}

impl SortNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Sort) -> SqlResult<SortNode> {
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let sorter = Sorter::new(keys(s, n, 0)?);
        Ok(SortNode { child, sorter, bound: None, bound_done: None, done: false })
    }
}

impl ExecNode for SortNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        s.check()?;
        if !self.done {
            self.sorter.restart(self.bound);
            while let Some(row) = self.child.next(s, es, Direction::Forward)? {
                self.sorter.push(s, row)?;
            }
            self.sorter.finish(s)?;
            (self.done, self.bound_done) = (true, self.bound);
        }
        self.sorter.next(s, direction)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        if self.done && !self.child.reads(changed) && self.bound == self.bound_done {
            return self.sorter.rewind(s);
        }
        self.done = false;
        self.sorter.restart(None);
        self.child.rescan(s, es, changed)
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.bound = rows;
    }

    fn facts(&self) -> Facts {
        let sort = self.done.then(|| self.sorter.report());
        Facts { detail: sort.map_or(Detail::None, Detail::Sort), ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}

/// Keeps the rows of its child as they are asked for.
pub(super) struct MaterialNode {
    child: PlanNode,
    rows: RowStore,
    at: usize,
    ended: bool,
}

impl MaterialNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Material) -> SqlResult<MaterialNode> {
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        Ok(MaterialNode { child, rows: RowStore::default(), at: 0, ended: false })
    }
}

impl ExecNode for MaterialNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        s.check()?;
        if direction == Direction::Forward && self.at >= self.rows.len() && !self.ended {
            match self.child.next(s, es, Direction::Forward)? {
                Some(row) => self.rows.push(s, row)?,
                None => self.ended = true,
            }
        }
        match step(&mut self.at, self.rows.len(), direction) {
            Some(at) => self.rows.get(s, at),
            None => Ok(None),
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.at = 0;
        if !self.child.reads(changed) {
            return Ok(());
        }
        self.rows.clear();
        self.ended = false;
        self.child.rescan(s, es, changed)
    }

    fn facts(&self) -> Facts {
        Facts { detail: Detail::Storage(self.rows.space()), ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}

/// The rows are sorted together until a group has at least this many.
const FEWEST_ROWS: u64 = 32;
/// With more rows of a group than these, it is sorted by the columns that are not in order alone.
const MOST_ROWS: u64 = 2 * FEWEST_ROWS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    LoadFull,
    LoadPrefix,
    ReadFull,
    ReadPrefix,
}

/// Rows that come in order by some columns, put in order by more.
pub(super) struct IncrementalNode {
    child: PlanNode,
    /// The columns that are in order, and the functions of their equality.
    presorted: Vec<i16>,
    equal: Vec<Site>,
    /// It sorts by all the columns, several groups at a time.
    full: Sorter,
    /// It sorts by the other columns, one group at a time.
    prefix: Sorter,
    /// What the sorts of each of them were.
    sorts: [SortGroups; 2],
    phase: Phase,
    bound: Option<u64>,
    bound_done: u64,
    /// The rows of `full` that have to go to `prefix`.
    remaining: u64,
    /// A row of the group in course.
    pivot: Option<Slot>,
    /// A row taken from `full` that is of the next group.
    transfer: Option<Slot>,
    child_ended: bool,
}

impl IncrementalNode {
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        n: &IncrementalSort,
    ) -> SqlResult<IncrementalNode> {
        let child = build(s, es, need(n.sort.plan.lefttree.as_ref())?)?;
        let count = n.n_presorted_cols as usize;
        let mut equal = Vec::with_capacity(count);
        for (operator, collation) in
            n.sort.sort_operators.iter().zip(&n.sort.collations).take(count)
        {
            let function = equality_of(s, *operator)?;
            equal.push(Site::new(s, function, *collation)?);
        }
        Ok(IncrementalNode {
            child,
            presorted: n.sort.sort_col_idx[..count].to_vec(),
            equal,
            full: Sorter::new(keys(s, &n.sort, 0)?),
            prefix: Sorter::new(keys(s, &n.sort, count)?),
            phase: Phase::LoadFull,
            bound: None,
            bound_done: 0,
            remaining: 0,
            pivot: None,
            sorts: [SortGroups::default(), SortGroups::default()],
            transfer: None,
            child_ended: false,
        })
    }

    /// Whether a row is of the group in course.
    fn in_group(&mut self, s: &mut Session, row: &Slot) -> SqlResult<bool> {
        let Some(pivot) = &self.pivot else { return Ok(false) };
        let columns = &self.presorted[..];
        same_columns(s, (&pivot.row, columns), (&row.row, columns), &mut self.equal)
    }

    /// How many rows are still wanted.
    fn wanted(&self) -> Option<u64> {
        self.bound.map(|b| b.saturating_sub(self.bound_done))
    }

    fn count(&mut self, rows: u64) {
        if let Some(bound) = self.bound {
            self.bound_done = bound.min(self.bound_done + rows);
        }
    }

    /// Moves the next group of `full` to `prefix`; the last one may go on in the child.
    fn move_group(&mut self, s: &mut Session) -> SqlResult<()> {
        self.prefix.restart(self.wanted());
        let mut moved = 0;
        while moved < self.remaining {
            let row = match self.transfer.take().filter(|_| moved == 0) {
                Some(row) => {
                    self.pivot = Some(row.clone());
                    row
                }
                None => {
                    let row = self.full.next(s, Direction::Forward)?;
                    let Some(row) = row else { break };
                    if self.pivot.is_none() {
                        self.pivot = Some(row.clone());
                    }
                    if !self.in_group(s, &row)? {
                        self.pivot = None;
                        self.transfer = Some(row);
                        break;
                    }
                    row
                }
            };
            self.prefix.push(s, row)?;
            moved += 1;
        }
        self.remaining -= moved;
        if self.remaining == 0 {
            self.phase = Phase::LoadPrefix;
            return Ok(());
        }
        self.sort_prefix(s)?;
        self.count(moved);
        self.phase = Phase::ReadPrefix;
        Ok(())
    }

    fn sort_full(&mut self, s: &mut Session) -> SqlResult<()> {
        self.full.finish(s)?;
        self.sorts[0].add(self.full.report());
        Ok(())
    }

    fn sort_prefix(&mut self, s: &mut Session) -> SqlResult<()> {
        self.prefix.finish(s)?;
        self.sorts[1].add(self.prefix.report());
        Ok(())
    }

    fn load_full(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let wanted = self.wanted();
        self.full.restart(wanted.filter(|w| *w < FEWEST_ROWS));
        let fewest = wanted.map_or(FEWEST_ROWS, |w| w.min(FEWEST_ROWS));
        let mut rows = 0;
        if let Some(pivot) = self.pivot.take() {
            self.full.push(s, pivot.clone())?;
            rows = 1;
            if rows == fewest {
                self.pivot = Some(pivot);
            }
        }
        loop {
            let Some(row) = self.child.next(s, es, Direction::Forward)? else {
                self.child_ended = true;
                self.phase = Phase::ReadFull;
                return self.sort_full(s);
            };
            if rows < fewest {
                self.full.push(s, row.clone())?;
                rows += 1;
                if rows == fewest {
                    self.pivot = Some(row);
                }
            } else if self.in_group(s, &row)? {
                self.full.push(s, row)?;
                rows += 1;
            } else {
                self.pivot = Some(row);
                self.count(rows);
                self.phase = Phase::ReadFull;
                return self.sort_full(s);
            }
            if rows > MOST_ROWS {
                // A group that long is likely to go on: it is sorted by itself.
                self.pivot = None;
                self.sort_full(s)?;
                if self.full.bound_used() {
                    rows = self.wanted().map_or(rows, |w| w.min(rows));
                }
                self.remaining = rows;
                return self.move_group(s);
            }
        }
    }

    fn load_prefix(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let mut rows = 0;
        loop {
            let Some(row) = self.child.next(s, es, Direction::Forward)? else {
                self.child_ended = true;
                break;
            };
            if !self.in_group(s, &row)? {
                self.pivot = Some(row);
                break;
            }
            self.prefix.push(s, row)?;
            rows += 1;
        }
        self.sort_prefix(s)?;
        self.phase = Phase::ReadPrefix;
        self.count(rows);
        Ok(())
    }
}

impl ExecNode for IncrementalNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        s.check()?;
        if let Phase::ReadFull | Phase::ReadPrefix = self.phase {
            let sorter =
                if self.phase == Phase::ReadFull { &mut self.full } else { &mut self.prefix };
            let row = sorter.next(s, Direction::Forward)?;
            if row.is_some() || self.child_ended && self.remaining == 0 {
                return Ok(row);
            }
            if self.remaining > 0 {
                self.move_group(s)?;
            } else {
                self.phase = Phase::LoadFull;
            }
        }
        if self.phase == Phase::LoadFull {
            self.load_full(s, es)?;
        }
        if self.phase == Phase::LoadPrefix {
            self.load_prefix(s, es)?;
        }
        let sorter = if self.phase == Phase::ReadFull { &mut self.full } else { &mut self.prefix };
        sorter.next(s, Direction::Forward)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        (self.pivot, self.transfer) = (None, None);
        self.child_ended = false;
        (self.remaining, self.bound_done) = (0, 0);
        self.phase = Phase::LoadFull;
        self.full.restart(None);
        self.prefix.restart(None);
        self.child.rescan(s, es, changed)
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.bound = rows;
    }

    fn facts(&self) -> Facts {
        let [full, prefix] = self.sorts.clone();
        Facts { detail: Detail::IncrementalSort(full, prefix), ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}
