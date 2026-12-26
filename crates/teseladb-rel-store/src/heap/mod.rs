//! The rows of a table: where one is, how it is read and what came of changing it (FR-002, FR-007).

mod holders;
mod kept;
mod numbers;
mod read;
#[cfg(test)]
mod tests;
mod together;
mod write;

use std::rc::Rc;

use teseladb_rel_core::services::RowId;
use teseladb_rel_core::{SqlError, SqlResult};

use crate::kv::Version;

pub use kept::KeptRows;
pub(crate) use numbers::{Changed, count_changes};
pub use numbers::{Counter, changes, changes_at_most, next_number};
pub use read::{Reader, decode, forwarded};
pub use write::{Writer, large_ops, put_entries};

pub(crate) const VERSION_LEN: usize = 16;

/// The places of a block in a `ctid`: the last number of two bytes is not one.
const PLACES: u64 = 65_535;

/// The identifier of a row: the write that left it and its key, without what the rows of the table have in common.
pub fn row_id(version: Version, suffix: &[u8]) -> RowId {
    RowId(version.0.iter().chain(suffix).copied().collect::<Rc<[u8]>>())
}

/// The parts of an identifier.
pub fn split_id(id: &RowId) -> SqlResult<(Version, &[u8])> {
    let (version, suffix) =
        id.0.split_first_chunk::<VERSION_LEN>()
            .ok_or_else(|| SqlError::internal("the identifier of a row is of another store"))?;
    Ok((Version(*version), suffix))
}

/// The `ctid` of a row with a number.
pub fn ctid(number: u64) -> (u32, u16) {
    ((number / PLACES) as u32, (number % PLACES) as u16 + 1)
}
