//! The methods a column is compressed with (FR-010).

use teseladb_keys::rel::{put_varint, take_varint};
use teseladb_lz4::{compress_block, decompress_block};
use teseladb_rel_core::SqlResult;

use super::pglz;
use crate::key::corrupted;

/// The most bytes of a value.
const MAX_VALUE: u64 = 1 << 30;

/// How a value is compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// The one of the reference.
    Pglz,
    /// LZ4 blocks.
    Lz4,
}

impl Method {
    /// The method of `attcompression`, or of the setting that says the default.
    pub fn of(attcompression: u8, default: Option<&str>) -> Method {
        match (attcompression, default) {
            (b'p', _) | (0, Some("pglz")) => Method::Pglz,
            _ => Method::Lz4,
        }
    }

    /// Its name for a client.
    pub fn name(self) -> &'static str {
        match self {
            Method::Pglz => "pglz",
            Method::Lz4 => "lz4",
        }
    }
}

/// A value compressed: the method, its size and the bytes. `None` when it would not be smaller.
pub fn compress(method: Method, value: &[u8]) -> Option<Vec<u8>> {
    let body = match method {
        Method::Pglz => pglz::compress(value)?,
        Method::Lz4 => compress_block(value),
    };
    let mut out = Vec::with_capacity(body.len() + 6);
    out.push(method as u8);
    put_varint(value.len() as u64, &mut out);
    out.extend_from_slice(&body);
    (out.len() + 2 < value.len()).then_some(out)
}

/// The method, the size and the compressed bytes of what [`compress`] gave.
pub fn open(mut stored: &[u8]) -> SqlResult<(Method, usize, &[u8])> {
    let bad = || corrupted("a compressed value");
    let method = match stored.first() {
        Some(0) => Method::Pglz,
        Some(1) => Method::Lz4,
        _ => return Err(bad()),
    };
    stored = &stored[1..];
    let size = take_varint(&mut stored).filter(|n| *n <= MAX_VALUE).ok_or_else(bad)?;
    Ok((method, size as usize, stored))
}

/// The value of what [`compress`] gave.
pub fn decompress(stored: &[u8]) -> SqlResult<Vec<u8>> {
    let (method, size, body) = open(stored)?;
    match method {
        Method::Pglz => pglz::decompress(body, size),
        Method::Lz4 => decompress_block(body, size).ok(),
    }
    .ok_or_else(|| corrupted("a compressed value"))
}
