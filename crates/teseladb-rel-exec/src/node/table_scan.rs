//! The rows of a table: all of them, a sample, or those at some places. Translated from executor/nodeSeqscan.c,
//! executor/nodeSamplescan.c, executor/nodeTidscan.c and executor/nodeTidrangescan.c of the reference (see NOTICE).

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::{Direction, RowScan, SampleSpec, ScanSpec};
use teseladb_rel_core::{
    Oid, Relation, Session, SqlError, SqlResult, TupleDesc, functions, states,
};
use teseladb_rel_nodes::{
    Bitmapset, CurrentOfExpr, Node, SampleScan, Scan, SeqScan, TidRangeScan, TidScan,
};

use super::own_key::{OwnKey, own_key};
use super::scan::{Rows, ScanNode, place_of, wanted_columns};
use super::{ExecNode, Place};
use crate::current::current_of;
use crate::exchange::{Part, Share};
use crate::expr::{Context, Env, Program, place_of_tid};
use crate::rows::{Kept, step};
use crate::state::{EState, Slot};

/// A scan of a table without an index.
///
/// A repetition of it gives the same rows, because all of them are read at the same snapshot: only the parameters of the
/// condition change, which is of the node. The reference has its pages in memory; here to read a row again is to ask the
/// ranges for it and to decode it, so the rows are kept from the second time on, while they fit in `work_mem`.
pub(super) struct TableRows {
    rel: Rc<Relation>,
    columns: Option<Vec<i16>>,
    /// The key of the only row that can meet the condition, when it says one.
    key: Option<OwnKey>,
    scan: Option<Box<dyn RowScan>>,
    /// The direction the scan was opened in.
    opened: Direction,
    limit: u64,
    share: Share,
    kept: Option<Kept<Slot>>,
    /// Whether they did not fit.
    is_large: bool,
}

impl TableRows {
    pub fn new(rel: Rc<Relation>, columns: Option<Vec<i16>>, share: Share) -> TableRows {
        let opened = Direction::Forward;
        TableRows {
            rel,
            columns,
            key: None,
            scan: None,
            opened,
            limit: 0,
            share,
            kept: None,
            is_large: false,
        }
    }

    /// The next row of the store.
    fn read(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<Slot>> {
        let scan = match &mut self.scan {
            Some(scan) => scan,
            None => {
                let (columns, limit) = (self.columns.clone(), self.limit);
                let (index, keys) = match &self.key {
                    Some(key) => (Some(key.index), key.keys.clone()),
                    None => (None, Vec::new()),
                };
                let counts_as_table = index.is_some();
                let spec = ScanSpec {
                    index,
                    keys,
                    direction,
                    columns,
                    limit,
                    counts_as_table,
                    ..ScanSpec::default()
                };
                self.opened = direction;
                self.scan.insert(self.share.open(s, &self.rel, spec)?)
            }
        };
        while let Some(row) = scan.next(s, direction)? {
            if self.share.takes() {
                return Ok(Some(Slot::stored(row, self.rel.oid)));
            }
            s.check()?;
        }
        Ok(None)
    }
}

impl Rows for TableRows {
    fn next(
        &mut self,
        s: &mut Session,
        _: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        if let Some(row) = self.kept.as_mut().and_then(|kept| kept.next(direction)) {
            if let (Some(_), Some(scan)) = (row, &mut self.scan) {
                scan.given_again(0, 1);
            }
            return Ok(row.cloned());
        }
        let row = self.read(s, direction)?;
        if self.kept.as_mut().is_some_and(|kept| !kept.keep(row.as_ref(), Slot::size)) {
            (self.kept, self.is_large) = (None, true);
        }
        Ok(row)
    }

    fn rescan(&mut self, s: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        if self.share.moved() {
            (self.scan, self.kept) = (None, None);
        }
        self.share.again();
        let Some(scan) = &mut self.scan else { return Ok(()) };
        if let Some(kept) = &mut self.kept {
            kept.restart();
            scan.given_again(1, 0);
            return Ok(());
        }
        // The rows of a part are told apart by their number, and those of a scan backward start at its end.
        let is_plain = self.share.part() == Part::WHOLE && self.opened == Direction::Forward;
        if is_plain && !self.is_large {
            self.kept = Some(Kept::new(s));
        }
        scan.rescan(s, None)
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.limit = rows.unwrap_or(0);
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        place_of(self.rel.oid, table, last)
    }
}

pub(super) fn sequential(
    s: &mut Session,
    es: &Rc<EState>,
    n: &SeqScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let rel = es.scanned(s, n.scan.scanrelid)?;
    let columns = wanted_columns(&n.scan, &[]);
    let share = Share::new(es, n.scan.plan.parallel_aware, Some(&rel));
    let key = own_key(s, es, &rel, &n.scan)?;
    let rows = TableRows { key, ..TableRows::new(rel.clone(), columns, share) };
    Ok(Box::new(ScanNode::new(s, es, &n.scan, rel.desc.clone(), rows)?))
}

/// The rows a method of `TABLESAMPLE` chooses.
struct Sampled {
    rel: Rc<Relation>,
    columns: Option<Vec<i16>>,
    method: Oid,
    args: Vec<Program>,
    repeatable: Option<Program>,
    /// The seed without `REPEATABLE`: every scan of the statement uses it.
    seed: u32,
    scan: Option<Box<dyn RowScan>>,
}

impl Sampled {
    fn start(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Box<dyn RowScan>> {
        let cx = Context::new(es);
        let mut args = Vec::with_capacity(self.args.len());
        for arg in &mut self.args {
            let value = arg.eval(s, &cx)?;
            if value.is_none() {
                return Err(SqlError::new(
                    states::INVALID_TABLESAMPLE_ARGUMENT,
                    "TABLESAMPLE parameter cannot be null",
                ));
            }
            args.push(value);
        }
        let seed = match &mut self.repeatable {
            None => self.seed,
            Some(program) => {
                let value = program.eval(s, &cx)?;
                if value.is_none() {
                    return Err(SqlError::new(
                        states::INVALID_TABLESAMPLE_REPEAT,
                        "TABLESAMPLE REPEATABLE parameter cannot be null",
                    ));
                }
                let hash = s.call(functions::F_HASHFLOAT8, Oid::INVALID, &[value])?;
                hash.map_or(Ok(0), |h| h.as_i32())? as u32
            }
        };
        let spec = SampleSpec { args, seed, columns: self.columns.clone() };
        s.store().sample(s, &self.rel, self.method, &spec)
    }
}

impl Rows for Sampled {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        if self.scan.is_none() {
            self.scan = Some(self.start(s, es)?);
        }
        let row = self.scan.as_mut().map(|scan| scan.next(s, direction)).transpose()?;
        Ok(row.flatten().map(|row| Slot::stored(row, self.rel.oid)))
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        self.scan = None;
        Ok(())
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        place_of(self.rel.oid, table, last)
    }
}

pub(super) fn sample(
    s: &mut Session,
    es: &Rc<EState>,
    n: &SampleScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let clause = n
        .tablesample
        .as_ref()
        .ok_or_else(|| SqlError::internal("a scan of a sample does not say its method"))?;
    let rel = es.scanned(s, n.scan.scanrelid)?;
    let env = Env::new(es);
    let args = clause.args.iter().map(|a| Program::new(s, &env, a)).collect::<SqlResult<_>>()?;
    let rows = Sampled {
        rel: rel.clone(),
        columns: wanted_columns(&n.scan, &[]),
        method: clause.tsmhandler,
        args,
        repeatable: Program::option(s, &env, clause.repeatable.as_ref())?,
        seed: s.env().random() as u32,
        scan: None,
    };
    Ok(Box::new(ScanNode::new(s, es, &n.scan, rel.desc.clone(), rows)?))
}

/// A place in a table: a block and an item in it.
type Tid = (u32, u16);

fn is_ctid(node: Option<&Node>) -> bool {
    matches!(node, Some(Node::Var(var)) if var.varattno == -1 && var.varlevelsup == 0)
}

/// The other side of a comparison with `ctid`, and whether it is the left one.
fn other_side(args: &[Node]) -> Option<(&Node, bool)> {
    match args {
        [a, b] if is_ctid(Some(a)) => Some((b, false)),
        [a, b] if is_ctid(Some(b)) => Some((a, true)),
        _ => None,
    }
}

/// The rows at the places some expressions give, in the order of the places. The store finds a place reading the table, so
/// all of them are looked for in one pass.
struct AtPlaces {
    table: TableRows,
    /// The expressions, and whether each one is an array.
    places: Vec<(Program, bool)>,
    /// The cursor whose row it is, in place of the expressions.
    cursor: Option<Box<CurrentOfExpr>>,
    found: Option<Vec<Slot>>,
    /// The number of rows before the next one.
    at: usize,
}

impl AtPlaces {
    /// The places, without the null ones and without repetitions.
    fn wanted(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
    ) -> SqlResult<BTreeMap<Tid, Option<Slot>>> {
        let layout = ElementLayout::builtin(pg_type::TIDOID)
            .ok_or_else(|| SqlError::internal("the type tid has no layout"))?;
        let cx = Context::new(es);
        let mut wanted = BTreeMap::new();
        for (program, is_array) in &mut self.places {
            let Some(value) = program.eval(s, &cx)? else { continue };
            if *is_array {
                for value in Array::from_datum(&value, layout)?.values.iter().flatten() {
                    wanted.insert(place_of_tid(value)?, None);
                }
            } else {
                wanted.insert(place_of_tid(&value)?, None);
            }
        }
        Ok(wanted)
    }

    fn find(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Vec<Slot>> {
        if let Some(cursor) = &self.cursor {
            let rel = &self.table.rel;
            let Some(id) = current_of(s, es, cursor, rel.oid)? else { return Ok(Vec::new()) };
            let row = s.store().fetch(s, rel, &id)?;
            return Ok(row.map(|row| Slot::stored(row, rel.oid)).into_iter().collect());
        }
        let mut wanted = self.wanted(s, es)?;
        let mut missing = wanted.len();
        self.table.rescan(s, es, &Bitmapset::new())?;
        while missing > 0 {
            s.check()?;
            let Some(row) = self.table.next(s, es, Direction::Forward)? else { break };
            let place = row.system.as_ref().and_then(|system| wanted.get_mut(&system.ctid));
            if let Some(place) = place {
                *place = Some(row.clone());
                missing -= 1;
            }
        }
        Ok(wanted.into_values().flatten().collect())
    }
}

impl Rows for AtPlaces {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let found = match self.found.take() {
            Some(found) => found,
            None => self.find(s, es)?,
        };
        let row = step(&mut self.at, found.len(), direction).map(|i| found[i].clone());
        self.found = Some(found);
        Ok(row)
    }

    fn recheck(&mut self, s: &mut Session, es: &Rc<EState>, row: &Slot) -> SqlResult<bool> {
        // The row of a cursor is always the latest one.
        if self.cursor.is_some() {
            return Ok(true);
        }
        let wanted = self.wanted(s, es)?;
        Ok(row.system.as_ref().is_some_and(|system| wanted.contains_key(&system.ctid)))
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        (self.found, self.at) = (None, 0);
        Ok(())
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        place_of(self.table.rel.oid, table, last)
    }
}

pub(super) fn at_places(
    s: &mut Session,
    es: &Rc<EState>,
    n: &TidScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let env = Env::new(es);
    let mut places = Vec::with_capacity(n.tidquals.len());
    let mut cursor = None;
    for qual in &n.tidquals {
        places.push(match qual {
            Node::OpExpr(op) => {
                let (other, _) = other_side(&op.args)
                    .ok_or_else(|| SqlError::internal("could not identify CTID variable"))?;
                (Program::new(s, &env, other)?, false)
            }
            Node::ScalarArrayOpExpr(op) if is_ctid(op.args.first()) => {
                (Program::option(s, &env, op.args.get(1))?.unwrap_or_default(), true)
            }
            Node::CurrentOfExpr(of) => {
                cursor = Some(of.clone());
                continue;
            }
            _ => return Err(SqlError::internal("could not identify CTID expression")),
        });
    }
    let (rel, table) = table_of(s, es, &n.scan)?;
    let rows = AtPlaces { table, places, cursor, found: None, at: 0 };
    Ok(Box::new(ScanNode::new(s, es, &n.scan, rel, rows)?))
}

fn table_of(
    s: &mut Session,
    es: &Rc<EState>,
    scan: &Scan,
) -> SqlResult<(Rc<TupleDesc>, TableRows)> {
    let rel = es.scanned(s, scan.scanrelid)?;
    let share = Share::new(es, scan.plan.parallel_aware, Some(&rel));
    Ok((rel.desc.clone(), TableRows::new(rel, wanted_columns(scan, &[]), share)))
}

/// The end of a range of places.
struct Bound {
    program: Program,
    lower: bool,
    inclusive: bool,
}

/// The rows between two places.
struct PlaceRange {
    table: TableRows,
    bounds: Vec<Bound>,
    /// The first place and the last one, when they were worked out; without them there is no row.
    range: Option<Option<(Tid, Tid)>>,
}

impl PlaceRange {
    fn range(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<(Tid, Tid)>> {
        let cx = Context::new(es);
        let (mut first, mut last) = ((0, 0), (u32::MAX, u16::MAX));
        for bound in &mut self.bounds {
            let Some(value) = bound.program.eval(s, &cx)? else { return Ok(None) };
            let place = place_of_tid(&value)?;
            if bound.lower {
                first = first.max(if bound.inclusive { place } else { after(place) });
            } else {
                last = last.min(if bound.inclusive { place } else { before(place) });
            }
        }
        Ok(Some((first, last)))
    }
}

fn after((block, item): Tid) -> Tid {
    match (item.checked_add(1), block.checked_add(1)) {
        (Some(item), _) => (block, item),
        (None, Some(block)) => (block, 0),
        (None, None) => (block, item),
    }
}

fn before((block, item): Tid) -> Tid {
    match (item.checked_sub(1), block.checked_sub(1)) {
        (Some(item), _) => (block, item),
        (None, Some(block)) => (block, u16::MAX),
        (None, None) => (0, 0),
    }
}

impl Rows for PlaceRange {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let range = match self.range {
            Some(range) => range,
            None => {
                let range = self.range(s, es)?;
                self.range = Some(range);
                range
            }
        };
        let Some((first, last)) = range.filter(|(first, last)| first <= last) else {
            return Ok(None);
        };
        while let Some(row) = self.table.next(s, es, direction)? {
            s.check()?;
            if row.system.as_ref().is_some_and(|w| first <= w.ctid && w.ctid <= last) {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    fn recheck(&mut self, s: &mut Session, es: &Rc<EState>, row: &Slot) -> SqlResult<bool> {
        let range = self.range(s, es)?;
        Ok(match (range, &row.system) {
            (Some((first, last)), Some(w)) => first <= w.ctid && w.ctid <= last,
            _ => false,
        })
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.range = None;
        self.table.rescan(s, es, changed)
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        place_of(self.table.rel.oid, table, last)
    }
}

/// The operators of `tid` a range is made of.
const LESS: Oid = Oid(2799);
const GREATER: Oid = Oid(2800);
const LESS_OR_EQUAL: Oid = Oid(2801);
const GREATER_OR_EQUAL: Oid = Oid(2802);

pub(super) fn place_range(
    s: &mut Session,
    es: &Rc<EState>,
    n: &TidRangeScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let env = Env::new(es);
    let mut bounds = Vec::with_capacity(n.tidrangequals.len());
    for qual in &n.tidrangequals {
        let Node::OpExpr(op) = qual else {
            return Err(SqlError::internal("could not identify CTID expression"));
        };
        let (other, inverted) = other_side(&op.args)
            .ok_or_else(|| SqlError::internal("could not identify CTID variable"))?;
        let (lower, inclusive) = match op.opno {
            LESS => (false, false),
            LESS_OR_EQUAL => (false, true),
            GREATER => (true, false),
            GREATER_OR_EQUAL => (true, true),
            _ => return Err(SqlError::internal("could not identify CTID operator")),
        };
        let program = Program::new(s, &env, other)?;
        bounds.push(Bound { program, lower: lower != inverted, inclusive });
    }
    let (desc, table) = table_of(s, es, &n.scan)?;
    let rows = PlaceRange { table, bounds, range: None };
    Ok(Box::new(ScanNode::new(s, es, &n.scan, desc, rows)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_after_and_the_one_before() {
        assert_eq!((after((1, 2)), after((1, u16::MAX))), ((1, 3), (2, 0)));
        assert_eq!(after((u32::MAX, u16::MAX)), (u32::MAX, u16::MAX));
        assert_eq!(
            (before((1, 2)), before((1, 0)), before((0, 0))),
            ((1, 1), (0, u16::MAX), (0, 0))
        );
    }
}
