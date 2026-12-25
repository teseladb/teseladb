//! How the rows of a table are laid out, as the record of the table says.

use teseladb_keys::rel::order::put_uint;
use teseladb_keys::rel::{DESCRIPTOR, ROWS, TableSpace, put_varint, tag, take_varint};
use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::{Oid, Row, Session, SqlResult};

use super::version;
use crate::key::{KeyColumn, codec, corrupted};
use crate::kv::{KvHandle, ReadAt, See};

/// The first byte of what stays at the key of a row that went to another key; the key where it went follows. For any
/// reader it is as if there were no row.
pub const MOVED: u8 = tag::RECORD;

/// A column of the key of the rows.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyPart {
    /// Its number in the table.
    pub attnum: i16,
    /// Its encoding.
    pub column: KeyColumn,
}

/// Where the rows of a table are and what their keys are made of.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// The part of the keys of the table the rows are in.
    pub part: u32,
    /// The index that orders the rows; 0 when they have a hidden number.
    pub owner: Oid,
    /// The columns of the key.
    pub key: Vec<KeyPart>,
    /// Whether the columns are the whole key. Not when the index was dropped: a number after them tells apart the rows
    /// that then come with the same values.
    pub exact: bool,
    /// The version of the tables its texts are in the order of, when they are in one.
    pub version: Option<String>,
}

impl Default for Layout {
    fn default() -> Layout {
        Layout { part: ROWS, owner: Oid::INVALID, key: Vec::new(), exact: false, version: None }
    }
}

impl Layout {
    /// The key of the record.
    pub fn record(space: TableSpace) -> Vec<u8> {
        space.part(DESCRIPTOR)
    }

    /// The layout of a table; without a record, rows with a hidden number.
    pub fn read(
        s: &mut Session,
        space: TableSpace,
        kv: &KvHandle,
        at: ReadAt,
    ) -> SqlResult<Layout> {
        // The layout is that of now: who changes it has the table for itself.
        Layout::at(s, space, kv, at.seeing(See::Latest))
    }

    /// The layout a table has for who reads at a moment.
    pub fn at(s: &mut Session, space: TableSpace, kv: &KvHandle, at: ReadAt) -> SqlResult<Layout> {
        let record = kv.borrow_mut().get(&Layout::record(space), at)?;
        let Some(record) = record else { return Ok(Layout::default()) };
        let bad = || corrupted("the layout of a table");
        let mut r = ByteReader::new(&record.bytes);
        if r.u8()? != tag::RECORD {
            return Err(bad());
        }
        let (part, owner) = (r.u32()?, Oid(r.u32()?));
        let mut rest = r.rest();
        let count = take_varint(&mut rest).ok_or_else(bad)?;
        let mut r = ByteReader::new(rest);
        let mut key = Vec::new();
        for _ in 0..count {
            let attnum = r.i16()?;
            let (type_oid, collation, compare) = (Oid(r.u32()?), Oid(r.u32()?), Oid(r.u32()?));
            let options = r.u8()?;
            let column = KeyColumn {
                codec: codec(s, compare, type_oid, collation)?,
                type_oid,
                collation,
                compare,
                descending: options & 1 != 0,
                nulls_first: options & 2 != 0,
                storage: s.type_info(type_oid)?.layout.storage,
            };
            key.push(KeyPart { attnum, column });
        }
        let version = String::from_utf8(r.rest().to_vec()).map_err(|_| bad())?;
        let version = (!version.is_empty()).then_some(version);
        Ok(Layout { part, owner, key, exact: false, version })
    }

    /// The bytes of the record.
    pub fn write(&self) -> Vec<u8> {
        let mut out = vec![tag::RECORD];
        out.extend_from_slice(&self.part.to_le_bytes());
        out.extend_from_slice(&self.owner.0.to_le_bytes());
        put_varint(self.key.len() as u64, &mut out);
        for KeyPart { attnum, column } in &self.key {
            out.extend_from_slice(&attnum.to_le_bytes());
            for oid in [column.type_oid, column.collation, column.compare] {
                out.extend_from_slice(&oid.0.to_le_bytes());
            }
            out.push(u8::from(column.descending) | u8::from(column.nulls_first) << 1);
        }
        out.extend_from_slice(self.version.as_deref().unwrap_or_default().as_bytes());
        out
    }

    /// The columns whose value the key gives back. One after a column that does not come back cannot be reached.
    pub fn in_key(&self) -> Vec<i16> {
        self.key.iter().take_while(|k| k.column.reversible()).map(|k| k.attnum).collect()
    }

    /// Whether its texts are in another order than that of this build.
    pub fn stale(&self) -> bool {
        self.version.as_deref().is_some_and(|v| v != version::now())
    }

    /// The key of a row, without what the rows of the table have in common.
    pub fn encode(&self, s: &mut Session, row: &Row, number: u64) -> SqlResult<Vec<u8>> {
        let mut out = Vec::with_capacity(16);
        for KeyPart { attnum, column } in &self.key {
            column.encode(s, row.get(*attnum), &mut out)?;
        }
        if !self.exact {
            put_uint(number, &mut out);
        }
        Ok(out)
    }

    /// Puts in a row the columns its key gives back.
    pub fn decode(
        &self,
        mut key: &[u8],
        row: &mut Row,
        wanted: &dyn Fn(usize) -> bool,
    ) -> SqlResult<()> {
        for KeyPart { attnum, column } in self.key.iter().take_while(|k| k.column.reversible()) {
            let value = column.decode(&mut key)?;
            let at = *attnum as usize - 1;
            if wanted(at) && at < row.0.len() {
                row.0[at] = value;
            }
        }
        Ok(())
    }
}
