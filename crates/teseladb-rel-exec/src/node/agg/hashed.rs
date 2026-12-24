//! The groups of an aggregation in tables by their hash. Translated from executor/nodeAgg.c of the reference (see NOTICE).

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Row, Session, SqlResult};
use teseladb_rel_nodes::instrument::AggReport;
use teseladb_rel_nodes::{Agg, Bitmapset, Flow, Node, Visitor};

use super::calls::States;
use super::value::Value;
use crate::hash::{Batch, ENTRY_BYTES, GroupSpill, Limits, TupleTable, Walk};
use crate::state::Slot;

/// The bytes of a state and of the header of a piece of memory in the reference.
const STATE_BYTES: usize = 16;
const HEADER_BYTES: usize = 8;

/// The groups by some columns.
struct Table {
    /// The columns of a row it keeps, those of the group first, and how many of them are of the group.
    columns: Vec<i16>,
    keys: usize,
    groups: f64,
    table: TupleTable,
    /// The states of each row of the table, one after another.
    states: Vec<Value>,
    walk: Walk,
    /// The group of the row that is being added.
    place: Option<usize>,
    spill: Option<GroupSpill>,
}

/// The tables of an aggregation, and the rows that did not fit.
pub(super) struct Hashed {
    tables: Vec<Table>,
    /// How many states a group has.
    count: usize,
    /// The columns the node reads; the others are not written to the files.
    needed: Bitmapset,
    width: usize,
    /// About how many bytes a group takes, and the bytes of the states that are not of SQL.
    entry: f64,
    own_bytes: usize,
    limits: Limits,
    /// How many groups there are, and the bytes of their states.
    groups: u64,
    state_bytes: usize,
    /// Whether new groups go to files.
    spilling: bool,
    pub ever_spilled: bool,
    batches: Vec<Batch>,
    /// The table whose groups are being given.
    current: usize,
    stats: AggReport,
}

/// The columns the expressions of a node read, inside and outside of its aggregates.
#[derive(Default)]
struct Columns {
    inside: bool,
    aggregated: Bitmapset,
    plain: Bitmapset,
    own: bool,
}

impl Visitor for Columns {
    fn node(&mut self, node: &Node) -> Flow {
        match node {
            Node::Var(var) => {
                let set = if self.inside { &mut self.aggregated } else { &mut self.plain };
                if let Ok(column) = usize::try_from(var.varattno) {
                    set.insert(column);
                }
                Flow::Continue(())
            }
            Node::Aggref(n) => {
                self.own |= n.aggtranstype == pg_type::INTERNALOID;
                self.inside = true;
                let flow = node.visit_children(self);
                self.inside = false;
                flow
            }
            node => node.visit_children(self),
        }
    }
}

/// The columns a set groups by.
pub(super) fn grouped(columns: &[i16]) -> Bitmapset {
    columns.iter().map(|c| *c as usize).collect()
}

impl Hashed {
    /// The tables of `sets`, the parts of the node `n` that group by hash; `all` are the columns of every set and `count`
    /// how many states a group has.
    pub fn new(
        s: &mut Session,
        n: &Agg,
        sets: &[&Agg],
        all: &Bitmapset,
        count: usize,
        width: usize,
    ) -> SqlResult<Hashed> {
        let mut read = Columns::default();
        for node in n.plan.targetlist.iter().chain(&n.plan.qual) {
            let _ = read.node(node);
        }
        let base = read.plain.union(&grouped(&n.grp_col_idx));
        let child = n.plan.lefttree.as_ref().and_then(Node::plan);
        let row = (16 + child.map_or(0, |p| p.plan_width.max(0)) as usize).next_multiple_of(8);
        let own_bytes = match n.transition_space as usize {
            0 => 0,
            bytes => HEADER_BYTES + bytes.next_power_of_two(),
        };
        let entry = (ENTRY_BYTES + row + count * STATE_BYTES + own_bytes) as f64;
        let groups: f64 = sets.iter().map(|n| n.num_groups).sum();
        let limits = Limits::new(s, entry, groups, 0);
        let stats = AggReport { planned: limits.partitions, batches: 1, ..AggReport::default() };
        let memory = limits.memory as f64 / sets.len().max(1) as f64;
        let mut tables = Vec::with_capacity(sets.len());
        for set in sets {
            let own = grouped(&set.grp_col_idx);
            let others = base.difference(&all.difference(&own)).difference(&own);
            let mut columns = set.grp_col_idx.clone();
            columns.extend(others.iter().map(|c| c as i16));
            let keys = set.grp_col_idx.len();
            let numbers: Vec<i16> = (1..=keys as i16).collect();
            tables.push(Table {
                table: TupleTable::new(
                    s,
                    &numbers,
                    &set.grp_operators,
                    &set.grp_collations,
                    set.num_groups.min(memory / entry / 2.0),
                    count * STATE_BYTES,
                )?,
                columns,
                keys,
                groups: set.num_groups,
                states: Vec::new(),
                walk: Walk::default(),
                place: None,
                spill: None,
            });
        }
        Ok(Hashed {
            tables,
            count,
            needed: base.union(&read.aggregated),
            width,
            entry,
            own_bytes: if read.own { own_bytes } else { 0 },
            limits,
            groups: 0,
            state_bytes: 0,
            spilling: false,
            ever_spilled: false,
            batches: Vec::new(),
            current: 0,
            stats,
        })
    }

    pub fn report(&self) -> AggReport {
        self.stats
    }

    /// The bytes the tables and their states take.
    fn bytes(&self) -> usize {
        let extra = self.count * STATE_BYTES + self.own_bytes;
        self.tables.iter().map(|t| t.table.bytes(extra)).sum::<usize>() + self.state_bytes
    }

    /// Finds the group of a row in every table, and writes the row for later where there is none and no more fit.
    pub fn enter(
        &mut self,
        s: &mut Session,
        row: &Slot,
        start: &mut dyn FnMut(&mut Vec<Value>),
    ) -> SqlResult<()> {
        for set in 0..self.tables.len() {
            let Table { table, columns, keys, .. } = &mut self.tables[set];
            let hash = table.hash_of(s, &row.row, &columns[..*keys])?;
            self.enter_set(s, set, hash, row, start)?;
            if self.tables[set].place.is_none() {
                let written = self.needed_of(row);
                let entry = self.entry;
                let t = &mut self.tables[set];
                if t.spill.is_none() {
                    t.spill = Some(GroupSpill::new(s, 0, t.groups, entry)?);
                }
                if let Some(spill) = &mut t.spill {
                    spill.push(s, hash, &written)?;
                }
            }
        }
        Ok(())
    }

    fn enter_set(
        &mut self,
        s: &mut Session,
        set: usize,
        hash: u32,
        row: &Slot,
        start: &mut dyn FnMut(&mut Vec<Value>),
    ) -> SqlResult<()> {
        let Table { table, columns, keys, .. } = &mut self.tables[set];
        let columns = &*columns;
        let kept = || Row(columns.iter().map(|c| row.get(*c).cloned()).collect());
        let add = (!self.spilling).then_some(kept);
        let found = table.enter(s, hash, (&row.row, &columns[..*keys]), add)?;
        self.tables[set].place = found.map(|(place, _)| place);
        if let Some((_, true)) = found {
            self.groups += 1;
            if self.bytes() > self.limits.memory || self.groups > self.limits.groups {
                (self.spilling, self.ever_spilled) = (true, true);
            }
            start(&mut self.tables[set].states);
        }
        Ok(())
    }

    /// A row with the columns the node reads.
    fn needed_of(&self, row: &Slot) -> Slot {
        if (1..=self.width).all(|c| self.needed.contains(c)) {
            return Slot::new(row.row.clone());
        }
        let of = |c| if self.needed.contains(c) { row.get(c as i16).cloned() } else { None };
        Slot::new(Row((1..=self.width).map(of).collect()))
    }

    /// Ends the first reading of the rows.
    pub fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        for (set, table) in self.tables.iter_mut().enumerate() {
            table.place = None;
            if let Some(spill) = table.spill.take() {
                spill.finish(s, set, &mut self.batches)?;
            }
        }
        self.measure();
        self.first_set();
        Ok(())
    }

    /// The bytes a group took are the ones the next ones are expected to take.
    fn measure(&mut self) {
        self.stats.peak = self.stats.peak.max(self.bytes() as u64);
        let disk = self.batches.iter().map(Batch::bytes).sum();
        self.stats.disk = self.stats.disk.max(disk);
        if self.groups > 0 {
            let states = self.state_bytes + self.own_bytes * self.groups as usize;
            self.entry = ENTRY_BYTES as f64 + states as f64 / self.groups as f64;
        }
        self.spilling = false;
    }

    /// Starts to give the groups from the first table.
    pub fn first_set(&mut self) {
        self.select(0);
    }

    fn select(&mut self, set: usize) {
        self.current = set;
        self.tables[set].walk = self.tables[set].table.walk();
    }

    /// The next group in memory: its table, its row and its states.
    pub fn next(&mut self) -> Option<(usize, Slot, &mut [Value])> {
        loop {
            let t = &mut self.tables[self.current];
            if let Some(place) = t.table.next(&mut t.walk) {
                let mut row = vec![None; self.width];
                for (column, value) in t.columns.iter().zip(&t.table.rows()[place].0) {
                    row[*column as usize - 1].clone_from(value);
                }
                let states = place * self.count..(place + 1) * self.count;
                let set = self.current;
                return Some((set, Slot::new(Row(row)), &mut self.tables[set].states[states]));
            }
            if self.current + 1 == self.tables.len() {
                return None;
            }
            self.select(self.current + 1);
        }
    }

    fn clear(&mut self) {
        for t in &mut self.tables {
            t.table.clear();
            t.states.clear();
            t.place = None;
        }
        (self.groups, self.state_bytes) = (0, 0);
    }

    /// Takes the last rows that were left for later, with the tables empty for their groups.
    pub fn next_batch(&mut self, s: &Session) -> Option<Refill> {
        let batch = self.batches.pop()?;
        self.stats.batches += 1;
        self.limits = Limits::new(s, self.entry, batch.groups, batch.used_bits);
        self.clear();
        Some(Refill { batch, spill: None })
    }

    /// Finds the group of a row left for later; `false` when it is left again.
    pub fn enter_again(
        &mut self,
        s: &mut Session,
        refill: &mut Refill,
        (hash, row): (u32, &Slot),
        start: &mut dyn FnMut(&mut Vec<Value>),
    ) -> SqlResult<bool> {
        let set = refill.batch.set;
        self.enter_set(s, set, hash, row, start)?;
        if self.tables[set].place.is_some() {
            return Ok(true);
        }
        let spill = match &mut refill.spill {
            Some(spill) => spill,
            None => {
                let Batch { used_bits, groups, .. } = refill.batch;
                refill.spill.insert(GroupSpill::new(s, used_bits, groups, self.entry)?)
            }
        };
        spill.push(s, hash, row)?;
        Ok(false)
    }

    /// Ends the reading of some rows left for later, whose groups are next.
    pub fn finish_batch(&mut self, s: &mut Session, refill: Refill) -> SqlResult<()> {
        let set = refill.batch.set;
        self.tables[set].place = None;
        if let Some(spill) = refill.spill {
            spill.finish(s, set, &mut self.batches)?;
        }
        self.measure();
        self.select(set);
        Ok(())
    }

    /// Forgets everything, to start again.
    pub fn restart(&mut self) {
        self.clear();
        self.tables.iter_mut().for_each(|t| t.spill = None);
        self.batches.clear();
        (self.spilling, self.ever_spilled) = (false, false);
    }
}

/// Rows left for later that are being read, and those that are left again.
pub(super) struct Refill {
    pub batch: Batch,
    spill: Option<GroupSpill>,
}

impl States for Hashed {
    fn each(
        &mut self,
        trans: usize,
        add: &mut dyn FnMut(&mut Value) -> SqlResult<()>,
    ) -> SqlResult<()> {
        for t in &mut self.tables {
            let Some(place) = t.place else { continue };
            let state = &mut t.states[place * self.count + trans];
            let before = state.bytes();
            add(state)?;
            self.state_bytes = (self.state_bytes + state.bytes()).saturating_sub(before);
        }
        Ok(())
    }
}

/// No tables at all.
pub(super) struct NoTables;

impl States for NoTables {
    fn each(&mut self, _: usize, _: &mut dyn FnMut(&mut Value) -> SqlResult<()>) -> SqlResult<()> {
        Ok(())
    }
}
