//! `INTERSECT` and `EXCEPT`. Translated from executor/nodeSetOp.c of the reference (see NOTICE).

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Row, Session, SqlResult};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{Bitmapset, SetOp, SetOpCmd, SetOpStrategy};

use super::{ExecNode, PlanNode, build};
use crate::hash::{TupleTable, Walk};
use crate::sort::SortKeys;
use crate::state::{EState, Slot};
use crate::typing::need;

/// The bytes the counts of a group take in the reference.
const COUNTS_BYTES: usize = 16;

/// A side whose rows come in order.
struct Input {
    child: PlanNode,
    /// The first row of the group, and how many it has.
    first: Slot,
    count: u64,
    /// The row after the group.
    next: Option<Slot>,
    needs_group: bool,
}

impl Input {
    fn load(&mut self, s: &mut Session, es: &Rc<EState>, keys: &mut SortKeys) -> SqlResult<()> {
        self.needs_group = false;
        self.count = 0;
        let Some(first) = self.next.take() else { return Ok(()) };
        self.first = first;
        self.count = 1;
        loop {
            self.next = self.child.next(s, es, Direction::Forward)?;
            match &self.next {
                Some(next) if keys.compare(s, &self.first.row, &next.row)?.is_eq() => {
                    self.count += 1;
                }
                _ => return Ok(()),
            }
        }
    }
}

enum Method {
    Sorted {
        keys: SortKeys,
        started: bool,
    },
    Hashed {
        table: Box<TupleTable>,
        /// How many rows each side has of each group.
        counts: Vec<(u64, u64)>,
        walk: Walk,
        filled: bool,
    },
}

pub(super) struct SetOpNode {
    left: Input,
    right: Input,
    kind: SetOpCmd,
    columns: Vec<i16>,
    method: Method,
    /// The row that is being given, and how many times it is left.
    row: Slot,
    times: u64,
    done: bool,
}

impl SetOpNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &SetOp) -> SqlResult<SetOpNode> {
        let (columns, operators) = (&n.cmp_col_idx, &n.cmp_operators);
        let input = |child| Input {
            child,
            first: Slot::default(),
            count: 0,
            next: None,
            needs_group: true,
        };
        let left = build(s, es, need(n.plan.lefttree.as_ref())?).map(input)?;
        let right = build(s, es, need(n.plan.righttree.as_ref())?).map(input)?;
        let method = if n.strategy == SetOpStrategy::SetopHashed {
            let groups = n.num_groups;
            let table =
                TupleTable::new(s, columns, operators, &n.cmp_collations, groups, COUNTS_BYTES)?;
            let walk = Walk::default();
            Method::Hashed { table: Box::new(table), counts: Vec::new(), walk, filled: false }
        } else {
            let keys = SortKeys::new(s, columns, operators, &n.cmp_collations, &n.cmp_nulls_first)?;
            Method::Sorted { keys, started: false }
        };
        Ok(SetOpNode {
            left,
            right,
            kind: n.cmd,
            columns: columns.clone(),
            method,
            row: Slot::default(),
            times: 0,
            done: false,
        })
    }

    /// How many times a group with these rows on each side is given.
    fn times(&self, left: u64, right: u64) -> u64 {
        match self.kind {
            SetOpCmd::SetopcmdIntersect => u64::from(left > 0 && right > 0),
            SetOpCmd::SetopcmdIntersectAll => left.min(right),
            SetOpCmd::SetopcmdExcept => u64::from(left > 0 && right == 0),
            SetOpCmd::SetopcmdExceptAll => left.saturating_sub(right),
        }
    }

    /// The next group of the rows in order.
    fn next_sorted(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let Method::Sorted { keys, started } = &mut self.method else { return Ok(()) };
        if !*started {
            *started = true;
            self.left.next = self.left.child.next(s, es, Direction::Forward)?;
            if self.left.next.is_none() {
                self.done = true;
                return Ok(());
            }
            self.right.next = self.right.child.next(s, es, Direction::Forward)?;
            (self.left.needs_group, self.right.needs_group) = (true, true);
        }
        if self.left.needs_group {
            self.left.load(s, es, keys)?;
        }
        if self.left.count == 0 {
            self.done = true;
            return Ok(());
        }
        if self.right.needs_group {
            self.right.load(s, es, keys)?;
        }
        let order = match self.right.count {
            0 => Ordering::Less,
            _ => keys.compare(s, &self.left.first.row, &self.right.first.row)?,
        };
        self.left.needs_group = order.is_le();
        self.right.needs_group = order.is_ge();
        if order.is_le() {
            let right = if order.is_eq() { self.right.count } else { 0 };
            self.times = self.times(self.left.count, right);
            self.row = self.left.first.clone();
        }
        Ok(())
    }

    fn fill(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let Method::Hashed { table, counts, walk, filled } = &mut self.method else {
            return Ok(());
        };
        while let Some(row) = self.left.child.next(s, es, Direction::Forward)? {
            let (place, new) = table.insert(s, &row.row)?;
            if new {
                counts.push((0, 0));
            }
            counts[place].0 += 1;
        }
        if !table.is_empty() {
            while let Some(row) = self.right.child.next(s, es, Direction::Forward)? {
                let hash = table.hash_of(s, &row.row, &self.columns)?;
                let key = (&row.row, &self.columns[..]);
                if let Some((place, _)) = table.enter(s, hash, key, None::<fn() -> Row>)? {
                    counts[place].1 += 1;
                }
            }
        }
        *filled = true;
        *walk = table.walk();
        Ok(())
    }
}

impl ExecNode for SetOpNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        if matches!(self.method, Method::Hashed { filled: false, .. }) && !self.done {
            self.fill(s, es)?;
        }
        while self.times == 0 && !self.done {
            s.check()?;
            let Method::Hashed { table, counts, walk, .. } = &mut self.method else {
                self.next_sorted(s, es)?;
                continue;
            };
            let Some(place) = table.next(walk) else {
                self.done = true;
                break;
            };
            let (left, right) = counts[place];
            let row = &table.rows()[place];
            self.row = Slot::new(row.clone());
            self.times = self.times(left, right);
        }
        if self.times == 0 {
            return Ok(None);
        }
        self.times -= 1;
        Ok(Some(self.row.clone()))
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        (self.done, self.times) = (false, 0);
        match &mut self.method {
            Method::Hashed { filled: false, .. } => {}
            Method::Hashed { table, walk, .. }
                if !self.left.child.reads(changed) && !self.right.child.reads(changed) =>
            {
                *walk = table.walk();
                return Ok(());
            }
            Method::Hashed { table, counts, filled, .. } => {
                table.clear();
                counts.clear();
                *filled = false;
            }
            Method::Sorted { started, .. } => *started = false,
        }
        self.left.child.rescan(s, es, changed)?;
        self.right.child.rescan(s, es, changed)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.left.child, Detail::None);
        see(&self.right.child, Detail::None);
    }
}
