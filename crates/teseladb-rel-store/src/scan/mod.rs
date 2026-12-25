//! The scans of a table: its rows in order, or those an index gives (FR-007).

pub mod bounds;
pub mod columns;
#[cfg(test)]
mod columns_tests;
pub mod condition;
pub mod division;
pub mod found;
mod part;
pub mod pushed;
#[cfg(test)]
mod pushed_tests;
pub mod sample;
#[cfg(test)]
mod tests;
pub mod walk;

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_keys::rel::PART_LEN;
use teseladb_rel_core::services::{Direction, RowScan, ScanKey, ScanSpec, StoredRow};
use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult};

use crate::heap::{KeptRows, Reader, decode, row_id};
use crate::index::brin::scan::BrinScan;
use crate::index::distance::NearestRows;
use crate::index::search::FoundRows;
use crate::index::{hash, order};
use crate::key::KeyColumn;
use crate::kv::account;
use crate::table::{Index, Method, entry_row, payload_row};
use bounds::bounds;
use pushed::Pushed;
use walk::{Place, Walk};

/// The entries read at a time: a scan starts with few and goes on with more.
const FIRST_BATCH: usize = 8;
const LARGEST_BATCH: usize = 256;

/// Where the rows of a scan come from.
enum Source {
    /// The rows of the table, by their key.
    Rows,
    /// The entries of an index, whose rows are read by batches.
    Entries(Rc<Index>),
    /// The entries of an index, which have all that was asked for.
    Covered(Rc<Index>),
}

/// A scan of the rows of a table by their key or by an index of ordered keys.
pub struct OrderedScan {
    reader: Reader,
    source: Source,
    spec: ScanSpec,
    /// Which part of the rows it gives, of how many.
    part: Option<(u32, u32)>,
    /// The conditions the keys do not answer.
    rest: Vec<ScanKey>,
    walk: Walk,
    /// The rows read and not given yet, each with its place, in the direction they were read in.
    ahead: VecDeque<(Place, StoredRow)>,
    /// The direction `ahead` was read in and how many are read next.
    reading: (Direction, usize),
    /// The place of the last row given.
    given: Place,
    /// The rows of an index whose keys do not have its order, and the place of the last one given, from 1.
    sorted: Option<(Vec<StoredRow>, usize)>,
    /// What is asked of the ranges besides the rows, when the scan is of these.
    pushed: Option<Pushed>,
}

/// Starts a scan of a table, by its rows or by one of its indexes.
pub fn open(s: &mut Session, reader: Reader, spec: ScanSpec) -> SqlResult<Box<dyn RowScan>> {
    let index = spec.index.and_then(|i| reader.table.indexes.iter().find(|t| t.oid == i));
    match index.cloned() {
        Some(index) if !matches!(index.method, Method::Btree | Method::Hash) => {
            index.check_order()?;
            if index.method == Method::Distance {
                return Ok(Box::new(NearestRows::new(reader, index, spec)?));
            }
            if index.method == Method::Search {
                return Ok(Box::new(FoundRows::new(reader, index, spec)?));
            }
            if !spec.order_by.is_empty() {
                return found::nearest(s, reader, index, spec);
            }
            if index.method == Method::Brin {
                return Ok(Box::new(BrinScan::new(s, reader, index, spec)?));
            }
            Ok(Box::new(found::FoundScan::new(s, reader, index, spec)?))
        }
        _ => Ok(Box::new(OrderedScan::new(s, reader, spec, None)?)),
    }
}

/// Starts a scan that gives only a part of the rows; `None` when it is of an index whose keys are not in the order of its
/// rows.
pub fn open_part(
    s: &mut Session,
    reader: Reader,
    spec: ScanSpec,
    part: (u32, u32),
) -> SqlResult<Option<Box<dyn RowScan>>> {
    let index = spec.index.and_then(|i| reader.table.indexes.iter().find(|t| t.oid == i));
    let ordered =
        |i: &Rc<Index>| matches!(i.method, Method::Btree | Method::Hash) && !i.sorted_apart();
    if part.0 >= part.1 || !spec.order_by.is_empty() || !index.is_none_or(ordered) {
        return Ok(None);
    }
    Ok(Some(Box::new(OrderedScan::new(s, reader, spec, Some(part))?)))
}

fn no_column() -> SqlError {
    SqlError::internal("a condition on no column of an index")
}

impl OrderedScan {
    /// Starts a scan.
    pub fn new(
        s: &mut Session,
        reader: Reader,
        spec: ScanSpec,
        part: Option<(u32, u32)>,
    ) -> SqlResult<OrderedScan> {
        let table = &reader.table;
        let source = match spec.index.filter(|i| *i != table.layout.owner) {
            None => Source::Rows,
            Some(oid) => {
                let index = table.indexes.iter().find(|i| i.oid == oid).ok_or_else(|| {
                    SqlError::internal(format!("{oid} is not an index of {}", table.rel.name))
                })?;
                index.check_order()?;
                let covers = |c: &Vec<i16>| spec.index_only && index.covers(c);
                if !index.sorted_apart() && spec.columns.as_ref().is_some_and(covers) {
                    Source::Covered(index.clone())
                } else {
                    Source::Entries(index.clone())
                }
            }
        };
        let walk = Walk::new(reader.kv.clone(), reader.at, Vec::new(), spec.direction, 0);
        let mut scan = OrderedScan {
            reader,
            source,
            part,
            rest: Vec::new(),
            walk,
            ahead: VecDeque::new(),
            reading: (spec.direction, FIRST_BATCH),
            given: Place::Start,
            sorted: None,
            pushed: None,
            spec,
        };
        scan.start(s)?;
        Ok(scan)
    }

    fn start(&mut self, s: &mut Session) -> SqlResult<()> {
        let table = self.reader.table.clone();
        let keys = &self.spec.keys;
        let found = match &self.source {
            Source::Rows => {
                if self.spec.index.is_some() || !keys.is_empty() {
                    table.check_order()?;
                }
                let columns: Vec<KeyColumn> =
                    table.layout.key.iter().map(|k| k.column.clone()).collect();
                bounds(s, table.row_key(&[]), &columns, keys)?
            }
            Source::Entries(index) | Source::Covered(index) => {
                let prefix = table.space.part(index.part);
                match index.method {
                    Method::Hash => hash::bounds(s, index, &prefix, keys)?,
                    _ => bounds(s, prefix, &index.keys, keys)?,
                }
            }
        };
        self.rest = found.rest.iter().map(|i| keys[*i].clone()).collect();
        let given = |index: &Index| self.rest.iter().all(|key| index.gives(key.column));
        if let Source::Covered(index) = &self.source
            && !given(index)
        {
            self.source = Source::Entries(index.clone());
        }
        let (direction, limit) = (self.spec.direction, self.spec.limit);
        let kv = self.reader.kv.clone();
        let spans = match self.part {
            None => found.spans,
            Some(part) => part::of(&self.reader, found.spans, part)?,
        };
        self.walk = Walk::new(kv, self.reader.at, spans, direction, limit);
        self.given = self.walk.place().clone();
        self.ahead.clear();
        self.reading = (direction, self.first_batch());
        self.sorted = None;
        self.pushed.iter_mut().for_each(Pushed::restart);
        match &self.source {
            Source::Entries(index) if index.sorted_apart() => self.sort(s, index.clone()),
            _ => Ok(()),
        }
    }

    /// Whether a row is read whole, for a condition or an order that needs a column nobody asked for.
    fn whole(&self) -> bool {
        !self.rest.is_empty()
            || self.pushed.is_some()
            || matches!(&self.source, Source::Entries(i) if i.sorted_apart())
    }

    /// Reads every row of the index and puts them in its order.
    fn sort(&mut self, s: &mut Session, index: Rc<Index>) -> SqlResult<()> {
        let direction = self.spec.direction;
        while self.fill(s, direction)? {
            s.check()?;
        }
        let mut rows: Vec<(Vec<Option<Datum>>, StoredRow)> = Vec::with_capacity(self.ahead.len());
        for (_, row) in std::mem::take(&mut self.ahead) {
            rows.push((index.values(s, &row.row, index.keys.len())?, row));
        }
        let rows = order::sort(rows, &mut |a, b| order::compare_keys(s, &index.keys, &a.0, &b.0))?;
        let rows: Vec<StoredRow> = rows.into_iter().map(|(_, row)| row).collect();
        let before = if direction == Direction::Forward { 0 } else { rows.len() + 1 };
        self.sorted = Some((rows, before));
        Ok(())
    }

    /// Leaves in a row the columns that were asked for.
    fn hide(&self, mut row: StoredRow) -> StoredRow {
        if let Some(columns) = self.reader.columns.as_ref().filter(|_| self.whole()) {
            let hidden = row.row.0.iter_mut().zip(columns.iter()).filter(|(_, wanted)| !**wanted);
            hidden.for_each(|(value, _)| *value = None);
        }
        row
    }

    fn first_batch(&self) -> usize {
        match usize::try_from(self.spec.limit) {
            Ok(0) | Err(_) => FIRST_BATCH,
            Ok(limit) => limit.min(LARGEST_BATCH),
        }
    }

    /// Whether a row meets the conditions its key does not answer.
    fn wanted(&self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        for key in &self.rest {
            let at = usize::try_from(key.column).ok().and_then(|n| n.checked_sub(1));
            let at = at.ok_or_else(no_column)?;
            let met = match &self.source {
                Source::Rows => {
                    let part = self.reader.table.layout.key.get(at).ok_or_else(no_column)?;
                    condition::meets(s, &part.column, key, row.get(part.attnum))?
                }
                Source::Entries(index) | Source::Covered(index) => {
                    let column = index.keys.get(at).ok_or_else(no_column)?;
                    let value = index.values(s, row, at + 1)?.pop().flatten();
                    if index.method == Method::Hash {
                        hash::meets(s, column, key, value.as_ref())?
                    } else {
                        condition::meets(s, column, key, value.as_ref())?
                    }
                }
            };
            if !met {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Reads the next batch of entries; `false` when there was none.
    fn fill(&mut self, s: &mut Session, direction: Direction) -> SqlResult<bool> {
        if direction == Direction::Forward
            && let Some(pushed) = &mut self.pushed
            && let Some(more) = pushed.fill(s, &self.reader, &mut self.walk, &mut self.ahead)?
        {
            return Ok(more);
        }
        let found = self.walk.read(direction, self.reading.1)?;
        if found.is_empty() {
            return Ok(false);
        }
        self.reading.1 = (self.reading.1 * 2).min(LARGEST_BATCH);
        // A condition may need a column that was not asked for.
        let columns = match &self.pushed {
            Some(pushed) => pushed.needed(),
            None => self.reader.columns.clone().filter(|_| !self.whole()),
        };
        let reader = Reader { columns, ..self.reader.clone() };
        match &self.source {
            Source::Rows => {
                let kept = KeptRows::of(s, reader.table.rel.oid);
                for (span, key, value) in found {
                    if let Some(kept) = &kept {
                        kept.add(&key, reader.at, &value);
                    }
                    let row = decode(s, &reader, &key[PART_LEN..], &value)?;
                    self.keep(s, Place::At(span, key), row)?;
                }
            }
            Source::Entries(_) => {
                let mut suffixes = Vec::with_capacity(found.len());
                for (_, key, value) in &found {
                    suffixes.push(entry_row(&key[PART_LEN..], &value.bytes)?.0.to_vec());
                }
                let rows = reader.rows(s, &suffixes)?;
                for ((span, key, _), row) in found.into_iter().zip(rows) {
                    self.keep(s, Place::At(span, key), row)?;
                }
            }
            Source::Covered(index) => {
                let (index, width) = (index.clone(), reader.table.rel.desc.len());
                for (span, key, value) in found {
                    let (suffix, payload) = entry_row(&key[PART_LEN..], &value.bytes)?;
                    let row = payload_row(s, &index, &key[PART_LEN..], payload, width)?;
                    let id = row_id(value.version, suffix);
                    let row = StoredRow { id, row, xmin: 0, ctid: (0, 0) };
                    self.keep(s, Place::At(span, key), Some(row))?;
                }
            }
        }
        Ok(true)
    }

    fn keep(&mut self, s: &mut Session, place: Place, row: Option<StoredRow>) -> SqlResult<()> {
        let Some(row) = row else { return Ok(()) };
        let is_taken = self.pushed.as_ref().is_none_or(|p| p.takes(&row.row));
        if is_taken && self.wanted(s, &row.row)? {
            self.ahead.push_back((place, row));
        }
        Ok(())
    }
}

impl RowScan for OrderedScan {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        // The place is that of the last row given: 0 before them all, and one more than their number after.
        if let Some((rows, place)) = &mut self.sorted {
            *place = match direction {
                Direction::Forward => (*place + 1).min(rows.len() + 1),
                Direction::Backward => place.saturating_sub(1),
            };
            let row = place.checked_sub(1).and_then(|at| rows.get(at)).cloned();
            return Ok(row.map(|r| self.hide(r)));
        }
        if self.reading.0 != direction {
            self.ahead.clear();
            self.walk.go_to(self.given.clone());
            self.reading = (direction, self.first_batch());
            self.pushed.iter_mut().for_each(Pushed::restart);
        }
        loop {
            if let Some((place, row)) = self.ahead.pop_front() {
                self.given = place;
                return Ok(Some(self.hide(row)));
            }
            s.check()?;
            let more = self.fill(s, direction);
            account(s, &self.reader.kv);
            if !more? {
                self.given = self.walk.place().clone();
                return Ok(None);
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        if let Some(keys) = keys {
            self.spec.keys = keys;
        }
        self.start(s)
    }
}
