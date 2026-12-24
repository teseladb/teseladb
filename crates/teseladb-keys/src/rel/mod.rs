//! The relational tables (032): their keys, the bytes of their rows and the encodings that keep the order of a value.
//!
//! Every key of space `06` is `06 · database · table · part`, all in big-endian, so that a table with its indexes is one
//! contiguous interval and never meets the documents of space `01` (D-253):
//!
//! - part 0, the rows: `· primary key`, or `· row number` in a table without one;
//! - an index: `· values · primary key`, or `· values` when it is unique;
//! - [`FORWARDS`], [`COUNTERS`], [`DESCRIPTOR`] and [`LARGE`], what the table keeps besides.
//!
//! The first byte of a value under this space says what it is ([`tag`]) and is never one the store gives a meaning.

pub mod order;
pub mod row;

use crate::bounds::next_prefix;
use crate::space::RELATIONAL;

/// The part of the rows.
pub const ROWS: u32 = 0;
/// Where a row whose key changed went.
pub const FORWARDS: u32 = 0xFFFF_FFFC;
/// The numbers given to rows and to large values, outside any transaction.
pub const COUNTERS: u32 = 0xFFFF_FFFD;
/// How the rows are ordered.
pub const DESCRIPTOR: u32 = 0xFFFF_FFFE;
/// The large values: `· value(u64) · chunk(u32)`.
pub const LARGE: u32 = 0xFFFF_FFFF;

/// Bytes before the part: the space, the database and the table.
pub const TABLE_LEN: usize = 9;
/// Bytes before the rest of the key.
pub const PART_LEN: usize = TABLE_LEN + 4;

/// The first byte of a value. A row has its own, [`row::VERSION`] with its marks.
pub mod tag {
    /// An index entry.
    pub const ENTRY: u8 = 0x20;
    /// A chunk of a large value.
    pub const CHUNK: u8 = 0x21;
    /// A node of a tree.
    pub const NODE: u8 = 0x22;
    /// A record of the table.
    pub const RECORD: u8 = 0x23;
}

/// The keys of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TableSpace {
    /// The database, 0 for what all of them share.
    pub database: u32,
    /// The storage of the table.
    pub table: u32,
}

impl TableSpace {
    /// What every key of the table starts with.
    pub fn prefix(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        out.push(RELATIONAL);
        out.extend_from_slice(&self.database.to_be_bytes());
        out.extend_from_slice(&self.table.to_be_bytes());
        out
    }

    /// What every key of a part starts with.
    pub fn part(self, part: u32) -> Vec<u8> {
        let mut out = self.prefix();
        out.extend_from_slice(&part.to_be_bytes());
        out
    }

    /// The key of a row from its primary key.
    pub fn row(self, primary_key: &[u8]) -> Vec<u8> {
        let mut out = self.part(ROWS);
        out.extend_from_slice(primary_key);
        out
    }

    /// The key of a chunk of a large value.
    pub fn chunk(self, value: u64, chunk: u32) -> Vec<u8> {
        let mut out = self.part(LARGE);
        out.extend_from_slice(&value.to_be_bytes());
        out.extend_from_slice(&chunk.to_be_bytes());
        out
    }

    /// The interval of the table with its indexes, without the end.
    pub fn span(self) -> (Vec<u8>, Vec<u8>) {
        whole(self.prefix())
    }

    /// The interval of a part, without the end.
    pub fn part_span(self, part: u32) -> (Vec<u8>, Vec<u8>) {
        whole(self.part(part))
    }
}

/// The interval of the keys that start with `prefix`, without the end.
pub fn whole(prefix: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
    let end = next_prefix(&prefix).unwrap_or_else(|| vec![RELATIONAL + 1]);
    (prefix, end)
}

/// The table and the part of a key, and the rest of it; `None` for a key of another space or cut short.
pub fn split(key: &[u8]) -> Option<(TableSpace, u32, &[u8])> {
    let head = key.get(..PART_LEN).filter(|h| h[0] == RELATIONAL)?;
    let word = |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    Some((TableSpace { database: word(1), table: word(5) }, word(9), &key[PART_LEN..]))
}

/// Appends a number in base 128, the low bits first.
pub fn put_varint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Reads a number of [`put_varint`] and moves `bytes` past it.
pub fn take_varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut n = 0u64;
    for shift in (0..64).step_by(7) {
        let (first, rest) = bytes.split_first()?;
        *bytes = rest;
        n |= u64::from(first & 0x7F) << shift;
        if first & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_and_its_indexes_are_one_interval() {
        let table = TableSpace { database: 5, table: 16384 };
        let (start, end) = table.span();
        for key in [table.row(b"a"), table.part(7), table.chunk(u64::MAX, u32::MAX)] {
            assert!(start <= key && key < end);
        }
        assert!(TableSpace { database: 5, table: 16385 }.prefix() >= end);
        assert!(table.row(b"z") < table.part(1) && table.part(FORWARDS) < table.part(LARGE));
        let last = TableSpace { database: u32::MAX, table: u32::MAX };
        assert_eq!(last.span().1, [RELATIONAL + 1]);
    }

    #[test]
    fn a_key_is_taken_apart() {
        let table = TableSpace { database: 1, table: 2 };
        assert_eq!(split(&table.row(b"xy")), Some((table, ROWS, &b"xy"[..])));
        assert_eq!(split(&table.prefix()), None);
        assert_eq!(split(&[1; 20]), None);
    }

    #[test]
    fn varints_come_back() {
        for n in [0, 1, 127, 128, 300, 1 << 48, u64::MAX] {
            let mut out = Vec::new();
            put_varint(n, &mut out);
            let mut bytes = out.as_slice();
            assert_eq!((take_varint(&mut bytes), bytes.len()), (Some(n), 0));
        }
        assert_eq!(take_varint(&mut &[0x80u8; 3][..]), None);
        assert_eq!(take_varint(&mut &[0x80u8; 12][..]), None);
    }
}
