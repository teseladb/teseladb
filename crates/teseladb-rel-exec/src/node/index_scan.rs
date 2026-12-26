//! The rows of a table by an index of it. Translated from executor/nodeIndexscan.c and executor/nodeIndexonlyscan.c of the
//! reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::{Direction, RowScan, ScanSpec, StoredRow};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::Facts;
use teseladb_rel_nodes::{
    Bitmapset, INDEX_VAR, IndexOnlyScan, IndexScan, Node, Scan, ScanDirection,
};

use super::index_keys::{IndexKeys, check_serves};
use super::lookup_join::Together;
use super::scan::{Rows, ScanNode, Wanted, place_of, wanted_columns};
use super::{ExecNode, Place};
use crate::exchange::Share;
use crate::expr::{Context, Env, Program, Projection, passes};
use crate::state::{EState, Slot};
use crate::typing::{need, target, target_desc};

/// A scan by an index.
struct ByIndex {
    rel: Rc<Relation>,
    index: Rc<Relation>,
    /// Whether the index is known to have what the snapshot sees.
    serves: bool,
    keys: IndexKeys,
    order: IndexKeys,
    /// Whether the plan reads the index from its end.
    backward: bool,
    columns: Option<Vec<i16>>,
    index_only: bool,
    /// Whether the distances of the index have to be exact.
    exact_order: bool,
    limit: u64,
    scan: Option<Box<dyn RowScan>>,
    /// The only row, when it was found with others.
    one: Option<Option<StoredRow>>,
    /// Whether the conditions have to be worked out before the next row.
    stale: bool,
    /// Whether no row can meet the conditions.
    empty: bool,
    /// How many times the index was searched, and how many rows did not meet the conditions once read.
    searches: u64,
    left_out: u64,
    /// The rows read from the table by a scan that only wanted the index.
    fetched: u64,
    share: Share,
    together: Together,
}

impl ByIndex {
    fn new(
        s: &mut Session,
        es: &Rc<EState>,
        scan: &Scan,
        (index, quals, order): (Oid, &[Node], &[Node]),
        direction: ScanDirection,
    ) -> SqlResult<ByIndex> {
        let rel = es.scanned(s, scan.scanrelid)?;
        let of = s.relation(index)?;
        let together = Together::new(s, &rel, &of)?;
        Ok(ByIndex {
            rel,
            keys: IndexKeys::new(s, es, &of, quals)?,
            order: IndexKeys::ordering(s, es, &of, order)?,
            index: of,
            serves: false,
            backward: direction == ScanDirection::BackwardScanDirection,
            columns: None,
            index_only: false,
            exact_order: false,
            limit: 0,
            scan: None,
            one: None,
            stale: true,
            empty: false,
            searches: 0,
            left_out: 0,
            fetched: 0,
            share: Share::new(es, scan.plan.parallel_aware, None),
            together,
        })
    }

    fn start(&mut self, s: &mut Session, es: &Rc<EState>, direction: Direction) -> SqlResult<()> {
        self.stale = false;
        let keys = self.keys.values(s, es)?;
        self.empty = keys.is_none();
        let Some(keys) = keys else { return Ok(()) };
        if !self.serves {
            check_serves(s, &self.index)?;
            self.serves = true;
        }
        self.searches += 1;
        self.one = self.together.take(s, &self.rel, &keys, self.columns.as_deref())?;
        if self.one.is_some() {
            return Ok(());
        }
        let same = !self.order.moves() && !self.share.moved();
        if let Some(scan) = self.scan.as_mut().filter(|_| same) {
            self.share.again();
            return scan.rescan(s, Some(keys));
        }
        let spec = ScanSpec {
            index: Some(self.index.oid),
            keys,
            order_by: self.order.order(s, es)?,
            direction,
            columns: self.columns.clone(),
            index_only: self.index_only,
            exact_order: self.exact_order,
            limit: self.limit,
            counts_as_table: false,
        };
        self.scan = Some(self.share.open(s, &self.rel, spec)?);
        Ok(())
    }

    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let direction = match (self.backward, direction) {
            (false, direction) => direction,
            (true, Direction::Forward) => Direction::Backward,
            (true, Direction::Backward) => Direction::Forward,
        };
        if self.stale {
            self.start(s, es, direction)?;
        }
        if let Some(one) = self.one.as_mut().filter(|_| !self.empty) {
            return Ok(one.take().map(|row| Slot::stored(row, self.rel.oid)));
        }
        let Some(scan) = self.scan.as_mut().filter(|_| !self.empty) else { return Ok(None) };
        while let Some(row) = scan.next(s, direction)? {
            if self.share.takes() {
                return Ok(Some(Slot::stored(row, self.rel.oid)));
            }
            s.check()?;
        }
        Ok(None)
    }

    fn rescan(&mut self) {
        self.stale = true;
    }

    fn ahead(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<bool> {
        if !self.together.can {
            return Ok(false);
        }
        // Without values there are no rows to find.
        let Some(keys) = self.keys.values(s, es)? else { return Ok(true) };
        Ok(self.together.ask(&keys))
    }

    fn facts(&self) -> Facts {
        let (filtered, second) = ([0, self.left_out], self.fetched);
        Facts { filtered, second, searches: self.searches, ..Facts::default() }
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.limit = rows.filter(|_| !self.keys.loose).unwrap_or(0);
    }
}

/// The rows of the table.
struct IndexRows {
    by: ByIndex,
    /// The conditions of the index on the columns of the table.
    original: Option<Program>,
}

impl Rows for IndexRows {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        loop {
            s.check()?;
            let Some(row) = self.by.next(s, es, direction)? else { return Ok(None) };
            if !self.by.keys.loose || self.recheck(s, es, &row)? {
                return Ok(Some(row));
            }
            self.by.left_out += 1;
        }
    }

    fn ahead(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<bool> {
        self.by.ahead(s, es)
    }

    fn recheck(&mut self, s: &mut Session, es: &Rc<EState>, row: &Slot) -> SqlResult<bool> {
        passes(&mut self.original, s, &Context::new(es).scan(row))
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        self.by.rescan();
        Ok(())
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.by.bound(rows);
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        place_of(self.by.rel.oid, table, last)
    }

    fn facts(&self) -> Facts {
        self.by.facts()
    }
}

pub(super) fn by_index(
    s: &mut Session,
    es: &Rc<EState>,
    n: &IndexScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let conditions = (n.indexid, &n.indexqual[..], &n.indexorderby[..]);
    let mut by = ByIndex::new(s, es, &n.scan, conditions, n.indexorderdir)?;
    by.columns = wanted_columns(&n.scan, &n.indexqualorig);
    let desc = by.rel.desc.clone();
    let env = Env { scan: Some(desc.clone()), ..Env::new(es) };
    let original = Program::qual(s, &env, &n.indexqualorig)?;
    Ok(Box::new(ScanNode::new(s, es, &n.scan, desc, IndexRows { by, original })?))
}

/// The columns of the index, without the rest of the table.
struct IndexColumns {
    by: ByIndex,
    /// The columns of the index from those of the table; the ones nobody reads are null.
    columns: Projection,
    /// The conditions on the columns of the index.
    recheck: Option<Program>,
}

impl Rows for IndexColumns {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        loop {
            s.check()?;
            let Some(row) = self.by.next(s, es, direction)? else { return Ok(None) };
            self.by.fetched += u64::from(!self.by.index_only);
            let cx = Context::new(es);
            let row = row.moved(self.columns.row(s, &cx.scan(&row))?);
            if !self.by.keys.loose || passes(&mut self.recheck, s, &cx.scan(&row))? {
                return Ok(Some(row));
            }
            self.by.left_out += 1;
        }
    }

    fn recheck(&mut self, _: &mut Session, _: &Rc<EState>, _: &Slot) -> SqlResult<bool> {
        Err(SqlError::internal("EvalPlanQual recheck is not supported in index-only scans"))
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        self.by.rescan();
        Ok(())
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.by.bound(rows);
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        place_of(self.by.rel.oid, table, last)
    }

    fn facts(&self) -> Facts {
        self.by.facts()
    }
}

pub(super) fn index_only(
    s: &mut Session,
    es: &Rc<EState>,
    n: &IndexOnlyScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let conditions = (n.indexid, &n.indexqual[..], &n.indexorderby[..]);
    let mut by = ByIndex::new(s, es, &n.scan, conditions, n.indexorderdir)?;
    let plan = &n.scan.plan;
    let wanted = Wanted::of(INDEX_VAR, &[&plan.targetlist, &plan.qual, &n.recheckqual]);
    let mut used = Vec::with_capacity(n.indextlist.len());
    for (i, entry) in n.indextlist.iter().enumerate() {
        let read = wanted.has(i as i16 + 1);
        used.push(if read { need(target(entry)?.expr.as_ref())?.clone() } else { Node::Null });
    }
    by.index_only = used.iter().all(|c| matches!(c, Node::Var(_) | Node::Null));
    by.columns = Wanted::of(n.scan.scanrelid as i32, &[&used]).columns();
    by.exact_order = !n.indexorderby.is_empty();
    let env = Env { scan: Some(by.rel.desc.clone()), ..Env::new(es) };
    let null = teseladb_rel_nodes::Const::default().into();
    let list: Vec<_> = used.iter().map(|c| if *c == Node::Null { &null } else { c }).collect();
    let columns = Projection::of(s, &env, &list)?;
    let desc = Rc::new(target_desc(s, &n.indextlist, false)?);
    let env = Env { scan: Some(desc.clone()), ..Env::new(es) };
    let recheck = Program::qual(s, &env, &n.recheckqual)?;
    Ok(Box::new(ScanNode::new(s, es, &n.scan, desc, IndexColumns { by, columns, recheck })?))
}
