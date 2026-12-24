//! The values that go apart from their row, in pieces under keys of the same table (FR-010), and the large objects (FR-016).

mod functions;
mod object;
#[cfg(test)]
mod tests;

use teseladb_keys::rel::{TableSpace, tag};
use teseladb_rel_core::SqlResult;

use crate::key::corrupted;
use crate::kv::{KvHandle, ReadAt, WriteBatch};
use crate::row::External;

pub use functions::register;

/// The bytes of a piece.
pub const PIECE: usize = 64 << 10;

/// Adds the pieces of a value to a batch.
pub fn put(batch: &mut WriteBatch, space: TableSpace, number: u64, bytes: &[u8]) {
    for (piece, bytes) in (0..).zip(bytes.chunks(PIECE)) {
        let mut value = Vec::with_capacity(bytes.len() + 1);
        value.push(tag::CHUNK);
        value.extend_from_slice(bytes);
        batch.put(space.chunk(number, piece), value);
    }
}

fn keys(space: TableSpace, value: External) -> Vec<Vec<u8>> {
    (0..value.size.div_ceil(PIECE)).map(|i| space.chunk(value.number, i as u32)).collect()
}

/// Removes the pieces of a value.
pub fn remove(batch: &mut WriteBatch, space: TableSpace, value: External) {
    keys(space, value).into_iter().for_each(|k| batch.delete(k));
}

/// The bytes of a value.
pub fn read(kv: &KvHandle, at: ReadAt, space: TableSpace, value: External) -> SqlResult<Vec<u8>> {
    let pieces = kv.borrow_mut().get_many(&keys(space, value), at)?;
    let mut out = Vec::with_capacity(value.size);
    for piece in pieces {
        let piece = piece.ok_or_else(|| corrupted("a large value"))?;
        match piece.bytes.split_first() {
            Some((&tag::CHUNK, bytes)) => out.extend_from_slice(bytes),
            _ => return Err(corrupted("a large value")),
        }
    }
    Ok(out)
}
