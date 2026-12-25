//! The indexes of the searches of an extension (038 FR-001, FR-003): the method says what it keeps of a row and which of the
//! rows of the snapshot meet a search.

use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::index_method::{
    Match, Search, SearchColumn, SearchIndex, SearchMethod, Searches, by_name,
};
use teseladb_rel_core::services::{Direction, RowScan, ScanKey, ScanSpec, StoredRow};
use teseladb_rel_core::{Relation, Row, Session, SqlError, SqlResult};

use super::class::written;
use super::derived::{Made, Rows, looking};
use super::ranked::{Ranked, RankedRows, row_entry};
use crate::heap::Reader;
use crate::table::{Entry, Index};

/// How many rows a scan looks for at first; each time it needs more it looks for `MORE` times as many.
const FIRST: usize = 64;
const MORE: usize = 4;

/// What an index of a search does.
#[derive(Clone, Debug)]
pub struct Searching {
    /// Its method.
    pub method: SearchMethod,
    /// What the method makes of it.
    pub index: Rc<dyn SearchIndex>,
    /// What it was made with.
    pub made: Rc<Made>,
}

/// What the index `rel` does.
pub fn open(s: &mut Session, method: SearchMethod, rel: &Relation) -> SqlResult<Searching> {
    let column = |a: &teseladb_rel_core::Attribute| SearchColumn {
        name: a.name.to_string(),
        type_oid: a.type_oid,
    };
    let columns: Vec<_> = rel.desc.attributes.iter().map(column).collect();
    let options = written(rel.row.get(pg_class::RELOPTIONS))?;
    let index = (method.open)(s, &columns, &options)?;
    Ok(Searching { method, index, made: Rc::new(Made { columns, options }) })
}

fn search_of(index: &Index) -> SqlResult<&Searching> {
    index
        .search
        .as_ref()
        .ok_or_else(|| SqlError::internal(format!("index \"{}\" has no search", index.rel.name)))
}

/// What an index keeps of a row.
fn kept(s: &mut Session, index: &Index, row: &Row) -> SqlResult<Option<Vec<u8>>> {
    let values = index.values(s, row, index.info.columns.len())?;
    search_of(index)?.index.entry(s, &values)
}

/// The entry of a row, if it has one.
pub fn entries(
    s: &mut Session,
    index: &Index,
    space: TableSpace,
    row_key: &[u8],
    row: &Row,
) -> SqlResult<Vec<Entry>> {
    let kept = kept(s, index, row)?;
    Ok(kept.iter().map(|kept| row_entry(index, space, row_key, kept)).collect())
}

/// Whether the entries of an index are only made when the name of a row is new ([`SearchIndex::asks`]).
pub fn asks(index: &Index) -> bool {
    index.search.as_ref().is_some_and(|search| search.index.asks())
}

/// The entry of a row with its name in the place of what the index keeps of it.
pub fn named(
    s: &mut Session,
    index: &Index,
    space: TableSpace,
    row_key: &[u8],
    row: &Row,
) -> SqlResult<Vec<Entry>> {
    let values = index.values(s, row, index.info.columns.len())?;
    let name = search_of(index)?.index.name_of(s, &values)?;
    Ok(name.iter().map(|name| row_entry(index, space, row_key, name)).collect())
}

/// A scan of the rows that meet a search, the best first.
pub struct FoundRows {
    rows: RankedRows,
    keys: Vec<ScanKey>,
    /// The conditions that are not a search, which the rows found may not meet.
    filters: Vec<ScanKey>,
}

/// The conditions of a scan that are not a search.
fn filters(index: &Index, keys: &[ScanKey]) -> SqlResult<Vec<ScanKey>> {
    let searches = search_of(index)?.method.searches;
    Ok(keys.iter().filter(|k| !searches.contains(&k.strategy)).cloned().collect())
}

impl FoundRows {
    /// Starts a scan.
    pub fn new(reader: Reader, index: Rc<Index>, spec: ScanSpec) -> SqlResult<FoundRows> {
        if spec.keys.is_empty() || !spec.order_by.is_empty() {
            let text = format!("index {} is only read by its searches", index.rel.name);
            return Err(SqlError::internal(text));
        }
        let filters = filters(&index, &spec.keys)?;
        Ok(FoundRows { rows: RankedRows::new(reader, index), keys: spec.keys, filters })
    }
}

/// The keys of the rows of the snapshot that meet the search after the first ones, the best first. The session remembers their
/// scores.
fn find(
    s: &mut Session,
    (reader, index): (&Reader, &Rc<Index>),
    keys: &[ScanKey],
    so_far: usize,
) -> SqlResult<Ranked> {
    // Nothing meets a null.
    if keys.iter().any(|k| k.argument.is_none()) {
        return Ok(Ranked { keys: Vec::new(), is_all: true });
    }
    let searching = search_of(index)?;
    let most = (so_far * MORE).max(FIRST);
    let prepared = searching.index.prepare(s, keys)?;
    let what = Rows {
        made: &searching.made,
        empty: &|| Ok(searching.index.rows()),
        read: &|_, entry| Ok(entry.to_vec()),
    };
    let found = looking(s, reader, index, what, |rows| rows.find(&prepared, Some(most)))?;
    if keys.iter().any(|k| searching.method.searches.contains(&k.strategy)) {
        remember(s, reader, index, (keys, prepared), &found)?;
    }
    let is_all = found.len() < most;
    Ok(Ranked { keys: found.into_iter().skip(so_far).map(|m| m.key).collect(), is_all })
}

fn remember(
    s: &mut Session,
    reader: &Reader,
    index: &Rc<Index>,
    (keys, prepared): (&[ScanKey], Vec<ScanKey>),
    found: &[Match],
) -> SqlResult<()> {
    if s.slot::<Searches>().is_empty() {
        let forget = |s: &mut Session, _| {
            s.slot::<Searches>().clear();
            Ok(())
        };
        s.txn().at_end(s, Box::new(forget));
    }
    let of_row = index.clone();
    let method = search_of(index)?.index.clone();
    let found = by_name(&*method, found)?;
    s.slot::<Searches>().remember(Search {
        relation: reader.table.rel.oid,
        index_oid: index.oid,
        index: method,
        name_of: Rc::new(move |s, row| {
            let values = of_row.values(s, row, of_row.info.columns.len())?;
            search_of(&of_row)?.index.name_of(s, &values)
        }),
        keys: keys.to_vec(),
        prepared,
        found,
    });
    Ok(())
}

impl RowScan for FoundRows {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        let keys = &self.keys;
        self.rows.next(s, (direction, &self.filters), |s, reader, index, so_far| {
            find(s, (reader, index), keys, so_far)
        })
    }

    fn rescan(&mut self, _: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        if let Some(keys) = keys {
            self.filters = filters(&self.rows.index, &keys)?;
            self.keys = keys;
        }
        self.rows.restart();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
