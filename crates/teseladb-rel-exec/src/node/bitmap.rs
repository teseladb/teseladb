//! The rows of a table that several indexes find, in the order of the table. Translated from
//! executor/nodeBitmapIndexscan.c, executor/nodeBitmapAnd.c, executor/nodeBitmapOr.c and executor/nodeBitmapHeapscan.c of
//! the reference (see NOTICE).

use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_rel_core::services::{Direction, RowId, RowPlace, ScanSpec};
use teseladb_rel_core::{Oid, Relation, Session, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts, NodeReport};
use teseladb_rel_nodes::{BitmapHeapScan, Bitmapset, Node};

use super::index_keys::{IndexKeys, check_serves};
use super::scan::{Rows, ScanNode, place_of, wanted_columns};
use super::table_scan::TableRows;
use super::{ExecNode, Place, unrecognized};
use crate::exchange::Share;
use crate::expr::{Context, Env, Program, passes};
use crate::instrument::Stats;
use crate::rows::work_mem;
use crate::state::{EState, Slot};
use crate::typing::need;

/// How many rows are read at once from the table.
const BATCH: usize = 256;
/// About how many bytes a place of a row takes besides its own.
const PLACE_BYTES: usize = 48;

/// The places some indexes found.
struct Found {
    /// Each row once, whatever the write its entries say. `None` is the whole table, when they were too many to keep.
    places: Option<BTreeSet<RowPlace>>,
    /// Whether some may not meet the conditions.
    loose: bool,
}

/// What gives the places.
struct Source {
    /// Its number in the plan.
    id: i32,
    stats: Option<Box<Stats>>,
    searches: u64,
    from: From,
}

enum From {
    Index { rel: Rc<Relation>, index: Rc<Relation>, keys: IndexKeys },
    And(Vec<Source>),
    Or(Vec<Source>),
}

impl Source {
    fn new(s: &mut Session, es: &Rc<EState>, node: &Node) -> SqlResult<Source> {
        s.check_stack()?;
        let mut all = |plans: &[Node]| {
            plans.iter().map(|p| Source::new(s, es, p)).collect::<SqlResult<Vec<_>>>()
        };
        let from = match node {
            Node::BitmapAnd(n) => From::And(all(&n.bitmapplans)?),
            Node::BitmapOr(n) => From::Or(all(&n.bitmapplans)?),
            Node::BitmapIndexScan(n) => {
                let index = s.relation(n.indexid)?;
                let keys = IndexKeys::new(s, es, &index, &n.indexqual)?;
                let rel = es.relation(s, n.scan.scanrelid)?;
                From::Index { rel, index, keys }
            }
            other => return Err(unrecognized(other.tag())),
        };
        let id = node.plan().map_or(0, |p| p.plan_node_id);
        Ok(Source { id, stats: Stats::new(es.measure), searches: 0, from })
    }

    /// Adds the places to those found.
    fn add(&mut self, s: &mut Session, es: &Rc<EState>, found: &mut Found) -> SqlResult<()> {
        // An `And` measures itself when it looks for its own.
        let mut stats = self.stats.take_if(|_| !matches!(self.from, From::And(_)));
        if let Some(stats) = &mut stats {
            stats.start(s);
        }
        let mut rows = 0;
        let done = self.add_rows(s, es, found, &mut rows);
        if let Some(mut stats) = stats {
            stats.stop(s, rows);
            self.stats = Some(stats);
        }
        done
    }

    fn add_rows(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        found: &mut Found,
        rows: &mut u64,
    ) -> SqlResult<()> {
        match &mut self.from {
            From::Index { rel, index, keys } => {
                check_serves(s, index)?;
                let most = work_mem(s);
                for keys_of_search in keys.searches(s, es)? {
                    self.searches += 1;
                    found.loose |= keys.loose;
                    let Some(places) = &mut found.places else { return Ok(()) };
                    let spec = ScanSpec {
                        index: Some(index.oid),
                        keys: keys_of_search,
                        columns: Some(Vec::new()),
                        index_only: true,
                        ..ScanSpec::default()
                    };
                    let mut scan = s.store().scan(s, rel, spec)?;
                    while let Some(row) = scan.next(s, Direction::Forward)? {
                        s.check()?;
                        *rows += 1;
                        let size = row.id.0.len() + PLACE_BYTES;
                        places.insert(RowPlace(row.id));
                        if places.len() * size > most {
                            *found = Found { places: None, loose: true };
                            return Ok(());
                        }
                    }
                }
                Ok(())
            }
            From::And(_) => {
                let more = self.find(s, es)?;
                found.loose |= more.loose;
                match (&mut found.places, more.places) {
                    (Some(places), Some(more)) => places.extend(more),
                    _ => *found = Found { places: None, loose: true },
                }
                Ok(())
            }
            From::Or(sources) => sources.iter_mut().try_for_each(|c| c.add(s, es, found)),
        }
    }

    fn find(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Found> {
        let nothing = || Found { places: Some(BTreeSet::new()), loose: false };
        let From::And(sources) = &mut self.from else {
            let mut found = nothing();
            self.add(s, es, &mut found)?;
            return Ok(found);
        };
        if let Some(stats) = &mut self.stats {
            stats.start(s);
        }
        let mut both: Option<Found> = None;
        for source in sources {
            let next = source.find(s, es)?;
            let found = match both.take() {
                None => next,
                Some(found) => Found {
                    loose: found.loose | next.loose,
                    places: match (found.places, next.places) {
                        (Some(mut a), Some(b)) => {
                            a.retain(|place| b.contains(place));
                            Some(a)
                        }
                        (a, b) => a.or(b),
                    },
                },
            };
            let none = found.places.as_ref().is_some_and(BTreeSet::is_empty);
            both = Some(found);
            // Nothing the other indexes find is in all of them.
            if none {
                break;
            }
        }
        if let Some(stats) = &mut self.stats {
            stats.stop(s, 0);
        }
        Ok(both.unwrap_or_else(nothing))
    }

    fn end_loop(&mut self) {
        if let Some(stats) = &mut self.stats {
            stats.end_loop();
        }
        if let From::And(sources) | From::Or(sources) = &mut self.from {
            sources.iter_mut().for_each(Source::end_loop);
        }
    }

    fn report(&self, see: &mut dyn FnMut(i32, NodeReport)) {
        let own = self.stats.as_ref().map_or_else(NodeReport::default, |stats| stats.report());
        let facts = Facts { searches: self.searches, ..Facts::default() };
        see(self.id, NodeReport { facts, ..own });
        if let From::And(sources) | From::Or(sources) = &self.from {
            sources.iter().for_each(|source| source.report(see));
        }
    }
}

/// The rows at the places.
struct AtBitmap {
    source: Source,
    /// The conditions of the indexes on the columns of the table.
    original: Option<Program>,
    /// For when all the table has to be read.
    table: TableRows,
    rel: Rc<Relation>,
    columns: Option<Vec<i16>>,
    /// Whether the places were looked for.
    ready: bool,
    whole: bool,
    loose: bool,
    places: std::vec::IntoIter<RowId>,
    batch: std::vec::IntoIter<Slot>,
    /// The block of the last row, and how many blocks were read knowing their rows and whole.
    block: Option<u32>,
    blocks: [u64; 2],
    left_out: u64,
    share: Share,
}

impl AtBitmap {
    fn row(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if self.whole {
            return self.table.next(s, es, Direction::Forward);
        }
        loop {
            if let Some(row) = self.batch.next() {
                return Ok(Some(row));
            }
            let ids: Vec<_> = self.places.by_ref().take(BATCH).collect();
            if ids.is_empty() {
                return Ok(None);
            }
            s.check()?;
            let rows = s.store().fetch_many(s, &self.rel, &ids, self.columns.as_deref())?;
            let rows: Vec<_> =
                rows.into_iter().flatten().map(|r| Slot::stored(r, self.rel.oid)).collect();
            self.batch = rows.into_iter();
        }
    }
}

impl Rows for AtBitmap {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        if !self.ready {
            let found = self.source.find(s, es)?;
            (self.ready, self.whole, self.loose) = (true, found.places.is_none(), found.loose);
            // All the sessions find the same places.
            let part = self.share.part();
            let places = found.places.unwrap_or_default().into_iter().enumerate();
            let own: Vec<_> =
                places.filter(|(i, _)| part.has(*i as u64)).map(|(_, place)| place.0).collect();
            self.places = own.into_iter();
        }
        while let Some(row) = self.row(s, es)? {
            s.check()?;
            let block = row.system.as_ref().map(|system| system.ctid.0);
            if std::mem::replace(&mut self.block, block) != block {
                self.blocks[usize::from(self.whole)] += 1;
            }
            if !self.loose || self.recheck(s, es, &row)? {
                return Ok(Some(row));
            }
            self.left_out += 1;
        }
        Ok(None)
    }

    fn recheck(&mut self, s: &mut Session, es: &Rc<EState>, row: &Slot) -> SqlResult<bool> {
        passes(&mut self.original, s, &Context::new(es).scan(row))
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.ready = false;
        self.block = None;
        self.source.end_loop();
        self.batch = Vec::new().into_iter();
        self.table.rescan(s, es, changed)
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        place_of(self.rel.oid, table, last)
    }

    fn facts(&self) -> Facts {
        let detail = Detail::Blocks(self.blocks[0], self.blocks[1]);
        Facts { filtered: [0, self.left_out], detail, ..Facts::default() }
    }

    fn others(&self, see: &mut dyn FnMut(i32, NodeReport)) {
        self.source.report(see);
    }
}

pub(super) fn at_bitmap(
    s: &mut Session,
    es: &Rc<EState>,
    n: &BitmapHeapScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let rel = es.scanned(s, n.scan.scanrelid)?;
    let columns = wanted_columns(&n.scan, &n.bitmapqualorig);
    let env = Env { scan: Some(rel.desc.clone()), ..Env::new(es) };
    let aware = n.scan.plan.parallel_aware;
    let rows = AtBitmap {
        source: Source::new(s, es, need(n.scan.plan.lefttree.as_ref())?)?,
        original: Program::qual(s, &env, &n.bitmapqualorig)?,
        table: TableRows::new(rel.clone(), columns.clone(), Share::new(es, aware, Some(&rel))),
        rel: rel.clone(),
        columns,
        ready: false,
        whole: false,
        loose: false,
        places: Vec::new().into_iter(),
        batch: Vec::new().into_iter(),
        block: None,
        blocks: [0; 2],
        left_out: 0,
        share: Share::new(es, aware, None),
    };
    Ok(Box::new(ScanNode::new(s, es, &n.scan, rel.desc.clone(), rows)?))
}
