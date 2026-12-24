//! What the access methods of the extensions share (038): an entry per row, with its key, and scans that give the rows in an
//! order worked out from the entries of the snapshot.

use std::rc::Rc;

use teseladb_keys::rel::{PART_LEN, TableSpace, put_varint, tag};
use teseladb_rel_core::index_method::Entries;
use teseladb_rel_core::services::{Direction, ScanKey, StoredRow};
use teseladb_rel_core::{Session, SqlError, SqlResult};

use crate::heap::Reader;
use crate::kv::{ScanOpts, Span, account};
use crate::scan::condition::all_hold;
use crate::scan::found::hide;
use crate::table::{Entry, Index, ROW_IN_KEY, entry_row};

/// The rows read at a time.
const FIRST_BATCH: usize = 8;
const LARGEST_BATCH: usize = 256;

/// The entry of a row, with what the method keeps of it.
pub fn row_entry(index: &Index, space: TableSpace, row_key: &[u8], kept: &[u8]) -> Entry {
    let mut key = space.part(index.part);
    key.extend_from_slice(row_key);
    let mut value = vec![tag::ENTRY, ROW_IN_KEY];
    put_varint(row_key.len() as u64, &mut value);
    value.extend_from_slice(kept);
    Entry { key, value, unique: false, ordered: false }
}

/// The entries of the snapshot: the key of each row and what the method kept of it.
pub fn kept_rows(reader: &Reader, index: &Index) -> SqlResult<Box<Entries<'static>>> {
    let span = Span::prefix(reader.table.space.part(index.part));
    let kv = reader.kv.clone();
    let mut cursor = kv.borrow_mut().scan(span, reader.at, ScanOpts::default())?;
    Ok(Box::new(move |s| {
        s.check()?;
        let Some((key, value)) = cursor.next()? else {
            account(s, &kv);
            return Ok(None);
        };
        let (row, kept) = entry_row(&key[PART_LEN..], &value.bytes)?;
        Ok(Some((row.to_vec(), kept.to_vec())))
    }))
}

/// Some rows of a scan, in their order.
pub struct Ranked {
    /// Their keys.
    pub keys: Vec<Vec<u8>>,
    /// Whether there are no more.
    pub is_all: bool,
}

/// A scan whose first rows are known before it gives any.
pub struct RankedRows {
    reader: Reader,
    /// The index.
    pub index: Rc<Index>,
    /// The keys of the rows not given yet, the first at the end.
    found: Vec<Vec<u8>>,
    /// How many have been found; `None` when there are no more.
    so_far: Option<usize>,
    ahead: Vec<StoredRow>,
    batch: usize,
}

impl RankedRows {
    /// A scan that has not started.
    pub fn new(reader: Reader, index: Rc<Index>) -> RankedRows {
        let (found, ahead) = (Vec::new(), Vec::new());
        RankedRows { reader, index, found, so_far: Some(0), ahead, batch: FIRST_BATCH }
    }

    /// Starts again.
    pub fn restart(&mut self) {
        self.found.clear();
        self.so_far = Some(0);
        self.ahead.clear();
        self.batch = FIRST_BATCH;
    }

    /// The next row that meets some conditions, which the index may have let through. `find` gives the rows after so many.
    pub fn next(
        &mut self,
        s: &mut Session,
        (direction, again): (Direction, &[ScanKey]),
        find: impl Fn(&mut Session, &Reader, &Rc<Index>, usize) -> SqlResult<Ranked>,
    ) -> SqlResult<Option<StoredRow>> {
        if direction == Direction::Backward {
            let name = &self.index.rel.name;
            return Err(SqlError::internal(format!("index {name} is not read backward")));
        }
        while self.ahead.is_empty() {
            s.check()?;
            if self.found.is_empty() {
                let Some(so_far) = self.so_far else { return Ok(None) };
                let more = find(s, &self.reader, &self.index, so_far)?;
                self.so_far = (!more.is_all).then_some(so_far + more.keys.len());
                self.found = more.keys;
                self.found.reverse();
            }
            self.fill(s, again)?;
        }
        Ok(self.ahead.pop())
    }

    fn fill(&mut self, s: &mut Session, again: &[ScanKey]) -> SqlResult<()> {
        let mut keys = self.found.split_off(self.found.len().saturating_sub(self.batch));
        self.batch = (self.batch * 2).min(LARGEST_BATCH);
        keys.reverse();
        let columns = self.reader.columns.clone().filter(|_| again.is_empty());
        let reader = Reader { columns, ..self.reader.clone() };
        let rows = reader.rows(s, &keys);
        account(s, &self.reader.kv);
        for mut row in rows?.into_iter().flatten() {
            if !again.is_empty() {
                if !all_hold(s, &self.index, again, &row.row)? {
                    continue;
                }
                if let Some(columns) = &self.reader.columns {
                    hide(&mut row, columns);
                }
            }
            self.ahead.push(row);
        }
        self.ahead.reverse();
        Ok(())
    }
}
