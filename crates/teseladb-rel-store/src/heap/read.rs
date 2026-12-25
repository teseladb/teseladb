//! Reading rows by their key.

use std::rc::Rc;

use teseladb_keys::rel::row::RowView;
use teseladb_rel_core::services::{RowId, StoredRow, WriteOutcome};
use teseladb_rel_core::{Session, SqlResult};

use super::{KeptRows, ctid, row_id, split_id};
use crate::key::corrupted;
use crate::kv::{KvHandle, KvValue, ReadAt, See};
use crate::large;
use crate::scan::division::Division;
use crate::table::{MOVED, Table};

/// The moves of a row that are followed: more is a circle.
const MOST_MOVES: usize = 10_000;

/// What reads the rows of a table at a moment.
#[derive(Clone)]
pub struct Reader {
    /// The table.
    pub table: Rc<Table>,
    /// The ranges.
    pub kv: KvHandle,
    /// The moment.
    pub at: ReadAt,
    /// The columns read; `None` is all of them.
    pub columns: Option<Rc<[bool]>>,
    /// Which session reads each key, when several read the table and it was divided among them.
    pub division: Option<Rc<Division>>,
}

/// The key a row went to, when the value is what it left behind: an empty one when it went to another partition.
pub fn forwarded(value: &KvValue) -> Option<&[u8]> {
    value.bytes.split_first().filter(|(first, _)| **first == MOVED).map(|(_, key)| key)
}

/// A row from its key and its value; `None` when it went to another key.
pub fn decode(
    s: &mut Session,
    reader: &Reader,
    suffix: &[u8],
    value: &KvValue,
) -> SqlResult<Option<StoredRow>> {
    if forwarded(value).is_some() {
        return Ok(None);
    }
    let Reader { table, kv, at, columns, .. } = reader;
    let wanted = |i: usize| columns.as_ref().is_none_or(|c| c.get(i).copied().unwrap_or(false));
    let mut fetch = |_: &mut Session, value| large::read(kv, *at, table.space, value);
    let (head, mut row) = table.format.decode(s, &value.bytes, &wanted, &mut fetch)?;
    table.layout.decode(suffix, &mut row, &wanted)?;
    let id = row_id(value.version, suffix);
    Ok(Some(StoredRow { id, row, xmin: head.xid, ctid: ctid(head.number) }))
}

impl Reader {
    /// The same table, seeing other writes.
    #[must_use]
    pub fn seeing(&self, see: See) -> Reader {
        Reader { at: self.at.seeing(see), ..self.clone() }
    }

    /// The value at the key of a row, whatever it is.
    pub fn value(&self, suffix: &[u8]) -> SqlResult<Option<KvValue>> {
        self.kv.borrow_mut().get(&self.table.row_key(suffix), self.at)
    }

    /// The row at a key.
    pub fn row(&self, s: &mut Session, suffix: &[u8]) -> SqlResult<Option<StoredRow>> {
        match self.value(suffix)? {
            Some(value) => decode(s, self, suffix, &value),
            None => Ok(None),
        }
    }

    /// The rows at several keys, each in its place.
    pub fn rows(&self, s: &mut Session, suffixes: &[Vec<u8>]) -> SqlResult<Vec<Option<StoredRow>>> {
        let keys: Vec<_> = suffixes.iter().map(|k| self.table.row_key(k)).collect();
        let values = self.kv.borrow_mut().get_many(&keys, self.at)?;
        if let Some(kept) = KeptRows::of(s, self.table.rel.oid) {
            let found = keys.iter().zip(&values).filter_map(|(k, v)| Some((k, v.as_ref()?)));
            found.for_each(|(key, value)| kept.add(key, self.at, value));
        }
        let read = |(suffix, value): (&Vec<u8>, Option<KvValue>)| match value {
            Some(value) => decode(s, self, suffix, &value),
            None => Ok(None),
        };
        suffixes.iter().zip(values).map(read).collect()
    }

    /// The rows that some identifiers say, each in its place. Those that the statement read at this moment are not read again.
    pub fn placed(&self, s: &mut Session, ids: &[RowId]) -> SqlResult<Vec<Option<StoredRow>>> {
        let kept = KeptRows::of(s, self.table.rel.oid);
        let (mut out, mut missing, mut places) = (Vec::with_capacity(ids.len()), vec![], vec![]);
        for id in ids {
            let (version, suffix) = split_id(id)?;
            let key = self.table.row_key(suffix);
            let known = kept.as_ref().and_then(|kept| kept.read_at(&key, version, self.at));
            if known.is_none() {
                places.push(out.len());
                missing.push(suffix.to_vec());
            }
            out.push(match known {
                Some(value) => decode(s, self, suffix, &value)?,
                None => None,
            });
        }
        if !missing.is_empty() {
            let read = self.rows(s, &missing)?;
            places.into_iter().zip(read).for_each(|(at, row)| out[at] = row);
        }
        Ok(out)
    }

    /// The rows at several keys with their hidden numbers, each in its place.
    pub fn numbered(
        &self,
        s: &mut Session,
        suffixes: &[Vec<u8>],
    ) -> SqlResult<Vec<Option<(u64, StoredRow)>>> {
        let keys: Vec<_> = suffixes.iter().map(|k| self.table.row_key(k)).collect();
        let values = self.kv.borrow_mut().get_many(&keys, self.at)?;
        let mut out = Vec::with_capacity(values.len());
        for (suffix, value) in suffixes.iter().zip(values) {
            let Some(value) = value else {
                out.push(None);
                continue;
            };
            let number = RowView::open(&value.bytes).map_or(0, |v| v.head.number);
            out.push(decode(s, self, suffix, &value)?.map(|row| (number, row)));
        }
        Ok(out)
    }

    /// What happened to a row, from the value another transaction left at its key.
    pub fn follow(&self, suffix: &[u8], value: Option<KvValue>) -> SqlResult<WriteOutcome> {
        let latest = self.seeing(See::Latest);
        let (mut suffix, mut value) = (suffix.to_vec(), value);
        for _ in 0..MOST_MOVES {
            let Some(found) = value else { return Ok(WriteOutcome::Deleted) };
            match forwarded(&found) {
                None => return Ok(WriteOutcome::Updated(row_id(found.version, &suffix))),
                Some([]) => return Ok(WriteOutcome::MovedAway),
                Some(key) => suffix = key.to_vec(),
            }
            value = latest.value(&suffix)?;
        }
        Err(corrupted("the trail of a row that moved"))
    }
}
