//! The records of a stored graph kept in one file of the store the search segments use (026 FR-097, T347): a table
//! of keys with the place of each value, then the values, so that a search reads the table once and then only the
//! records of the nodes its walk reaches, each with one read of its range.
//!
//! Layout (little-endian): `u32` records, `u64` bytes of the table, then per record in key order the `u32` length
//! of its key, the key, the `u64` position of its value from the start of the values and its `u32` length; then the
//! values.

use std::borrow::Cow;
use std::cell::Cell;

use super::GraphStore;

/// Bytes of the head of a file: the records and the bytes of the table.
const HEAD: usize = 12;

/// Reads a range of a file of records.
pub trait RangeRead {
    /// `len` bytes from position `offset`, all of them or an error.
    fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, String>;
}

impl RangeRead for [u8] {
    fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        let start = usize::try_from(offset).map_err(|e| e.to_string())?;
        start
            .checked_add(len)
            .and_then(|end| self.get(start..end))
            .map(<[u8]>::to_vec)
            .ok_or_else(|| format!("{len} bytes at {offset} past the end of {} bytes", self.len()))
    }
}

impl RangeRead for Vec<u8> {
    fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        self.as_slice().read_range(offset, len)
    }
}

/// The file of `records`, in key order.
pub fn records_file(records: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut sorted: Vec<&(Vec<u8>, Vec<u8>)> = records.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut table = Vec::new();
    let mut at = 0u64;
    for (key, value) in &sorted {
        table.extend_from_slice(&(key.len() as u32).to_le_bytes());
        table.extend_from_slice(key);
        table.extend_from_slice(&at.to_le_bytes());
        table.extend_from_slice(&(value.len() as u32).to_le_bytes());
        at += value.len() as u64;
    }
    let mut out = Vec::with_capacity(HEAD + table.len() + at as usize);
    out.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
    out.extend_from_slice(&(table.len() as u64).to_le_bytes());
    out.extend_from_slice(&table);
    sorted.iter().for_each(|(_, v)| out.extend_from_slice(v));
    out
}

/// A record's place in the file.
#[derive(Clone, Debug)]
struct Place {
    key: Vec<u8>,
    offset: u64,
    len: u32,
}

/// A file of records read by ranges: its table in memory, each value read when asked for.
#[derive(Debug)]
pub struct RecordFile<R> {
    reader: R,
    places: Vec<Place>,
    /// Where the values begin.
    values: u64,
    reads: Cell<usize>,
}

/// Takes `n` bytes of `table` from `at`.
fn take<'t>(table: &'t [u8], at: &mut usize, n: usize) -> Result<&'t [u8], String> {
    let end =
        at.checked_add(n).filter(|&e| e <= table.len()).ok_or("a damaged table of records")?;
    let s = &table[*at..end];
    *at = end;
    Ok(s)
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le_u64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

impl<R: RangeRead> RecordFile<R> {
    /// The file `reader` reads: its head and its table are read now.
    pub fn open(reader: R) -> Result<RecordFile<R>, String> {
        let head = reader.read_range(0, HEAD)?;
        let (count, table_len) = (le_u32(&head[..4]) as usize, le_u64(&head[4..]));
        let table_len = usize::try_from(table_len).map_err(|e| e.to_string())?;
        let table = reader.read_range(HEAD as u64, table_len)?;
        let mut at = 0;
        let mut places: Vec<Place> = Vec::with_capacity(count.min(table_len / 16));
        for _ in 0..count {
            let key_len = le_u32(take(&table, &mut at, 4)?) as usize;
            let key = take(&table, &mut at, key_len)?.to_vec();
            let offset = le_u64(take(&table, &mut at, 8)?);
            let len = le_u32(take(&table, &mut at, 4)?);
            if places.last().is_some_and(|p| p.key >= key) {
                return Err("a table of records out of key order".to_owned());
            }
            places.push(Place { key, offset, len });
        }
        if at != table.len() {
            return Err("a damaged table of records".to_owned());
        }
        let values = (HEAD + table_len) as u64;
        Ok(RecordFile { reader, places, values, reads: Cell::new(0) })
    }

    /// The values read since it was opened.
    pub fn reads(&self) -> usize {
        self.reads.get()
    }
}

impl<R: RangeRead> GraphStore for RecordFile<R> {
    fn get(&self, key: &[u8]) -> Result<Option<Cow<'_, [u8]>>, String> {
        let Ok(i) = self.places.binary_search_by(|p| p.key.as_slice().cmp(key)) else {
            return Ok(None);
        };
        let place = &self.places[i];
        let offset = self.values.checked_add(place.offset).ok_or("a damaged table of records")?;
        self.reads.set(self.reads.get() + 1);
        let value = self.reader.read_range(offset, place.len as usize)?;
        Ok(Some(Cow::Owned(value)))
    }
}
