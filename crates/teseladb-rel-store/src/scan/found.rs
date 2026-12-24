//! The scans of the indexes that find rows in no useful order: GIN and the trees whose scan is not asked for one.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_core::services::{Direction, RowScan, ScanKey, ScanSpec, StoredRow};
use teseladb_rel_core::{Session, SqlError, SqlResult};

use super::condition;
use crate::heap::{Reader, ctid};
use crate::index::gin::query::GinFinder;
use crate::index::gist::scan::GistSearch;
use crate::index::spgist::scan::SpgSearch;
use crate::index::tree::Trees;
use crate::index::tree::search::{Nearest, Search};
use crate::kv::account;
use crate::table::{Index, Method};

/// The rows read at a time.
const FIRST_BATCH: usize = 8;
const LARGEST_BATCH: usize = 256;

/// A row an index found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Its key in the table.
    pub suffix: Vec<u8>,
    /// Whether its values have to be looked at again.
    pub recheck: bool,
    /// The hidden number of the row it was written for, when the entry can be of a row that is no longer there.
    pub number: Option<u64>,
}

/// What finds rows, each once.
pub trait Finder {
    /// The next one.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Found>>;
}

/// A scan of the rows something finds.
pub struct FoundScan {
    reader: Reader,
    index: Rc<Index>,
    spec: ScanSpec,
    finder: Box<dyn Finder>,
    ahead: VecDeque<StoredRow>,
    batch: usize,
}

fn finder(
    s: &mut Session,
    reader: &Reader,
    index: &Rc<Index>,
    keys: &[ScanKey],
) -> SqlResult<Box<dyn Finder>> {
    let reader = Reader { columns: None, ..reader.clone() };
    match index.method {
        Method::Gin => Ok(Box::new(GinFinder::new(s, reader, index.clone(), keys)?)),
        Method::Gist => {
            let method = GistSearch::new(s, index, keys, &[])?;
            Ok(Box::new(Search::new(reader, index, method, None)?))
        }
        Method::Spgist => {
            let method = SpgSearch::new(s, index, keys, &[])?;
            Ok(Box::new(Search::new(reader, index, method, None)?))
        }
        method => Err(SqlError::unsupported(format!("reading an index of the method {method:?}"))),
    }
}

/// The rows of some trees of an index and those with a loose entry.
pub fn finder_of(
    s: &mut Session,
    reader: &Reader,
    index: &Rc<Index>,
    trees: Vec<Trees>,
) -> SqlResult<Box<dyn Finder>> {
    let (reader, trees) = (reader.clone(), Some(trees));
    if index.method == Method::Spgist {
        let method = SpgSearch::new(s, index, &[], &[])?;
        return Ok(Box::new(Search::new(reader, index, method, trees)?));
    }
    let method = GistSearch::new(s, index, &[], &[])?;
    Ok(Box::new(Search::new(reader, index, method, trees)?))
}

/// A scan of an index from the row nearest to something.
pub fn nearest(
    s: &mut Session,
    reader: Reader,
    index: Rc<Index>,
    spec: ScanSpec,
) -> SqlResult<Box<dyn RowScan>> {
    let reader = Reader { columns: None, ..reader };
    let keys = (spec.keys, spec.order_by);
    match index.method {
        Method::Gist => Ok(Box::new(Nearest::new(s, reader, index, keys, GistSearch::new)?)),
        Method::Spgist => Ok(Box::new(Nearest::new(s, reader, index, keys, SpgSearch::new)?)),
        _ => Err(SqlError::internal(format!("index {} gives no distances", index.rel.name))),
    }
}

/// Takes out of a row read whole the columns that were not asked for.
pub fn hide(row: &mut StoredRow, columns: &[bool]) {
    let hidden = row.row.0.iter_mut().zip(columns).filter(|(_, wanted)| !**wanted);
    hidden.for_each(|(value, _)| *value = None);
}

impl FoundScan {
    /// Starts a scan.
    pub fn new(
        s: &mut Session,
        reader: Reader,
        index: Rc<Index>,
        spec: ScanSpec,
    ) -> SqlResult<FoundScan> {
        let finder = finder(s, &reader, &index, &spec.keys)?;
        Ok(FoundScan { reader, index, spec, finder, ahead: VecDeque::new(), batch: FIRST_BATCH })
    }

    fn fill(&mut self, s: &mut Session) -> SqlResult<bool> {
        let mut found = Vec::with_capacity(self.batch);
        while found.len() < self.batch {
            match self.finder.next(s)? {
                Some(row) => found.push(row),
                None => break,
            }
        }
        if found.is_empty() {
            return Ok(false);
        }
        self.batch = (self.batch * 2).min(LARGEST_BATCH);
        let recheck = found.iter().any(|f| f.recheck);
        let columns = self.reader.columns.clone().filter(|_| !recheck);
        let reader = Reader { columns, ..self.reader.clone() };
        let suffixes: Vec<_> = found.iter().map(|f| f.suffix.clone()).collect();
        for (row, found) in reader.rows(s, &suffixes)?.into_iter().zip(found) {
            let Some(mut row) = row else { continue };
            if found.number.is_some_and(|n| ctid(n) != row.ctid)
                || found.recheck && !condition::all_hold(s, &self.index, &self.spec.keys, &row.row)?
            {
                continue;
            }
            if let Some(columns) = self.reader.columns.as_ref().filter(|_| recheck) {
                hide(&mut row, columns);
            }
            self.ahead.push_back(row);
        }
        Ok(true)
    }
}

impl RowScan for FoundScan {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        if direction == Direction::Backward {
            return Err(SqlError::internal(format!(
                "index {} is not read backward",
                self.index.rel.name
            )));
        }
        loop {
            if let Some(row) = self.ahead.pop_front() {
                return Ok(Some(row));
            }
            s.check()?;
            let more = self.fill(s);
            account(s, &self.reader.kv);
            if !more? {
                return Ok(None);
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        if let Some(keys) = keys {
            self.spec.keys = keys;
        }
        self.finder = finder(s, &self.reader, &self.index, &self.spec.keys)?;
        self.ahead.clear();
        self.batch = FIRST_BATCH;
        Ok(())
    }
}
