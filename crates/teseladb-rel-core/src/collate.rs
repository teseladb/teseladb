//! The bytes that put the texts of a collation in order, for the keys of the indexes.

use crate::datum::Oid;
use crate::error::{SqlError, SqlResult};
use crate::session::Session;

/// The key of a text in a collation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SortKey {
    /// The collation orders by the bytes of the text.
    Bytes,
    /// These bytes give the order. Two texts with the same ones are equal in a collation that is not deterministic; in
    /// the others the bytes of the text break the tie, and the caller adds them.
    Key(Vec<u8>),
}

/// The slot of the session where 029 leaves the function that makes the keys. It has to give the same order as the
/// comparison of the collation, in every node and in every version, because the keys are stored.
#[derive(Clone, Copy)]
pub struct SortKeys(pub fn(&mut Session, Oid, &str) -> SqlResult<SortKey>);

impl Default for SortKeys {
    fn default() -> SortKeys {
        SortKeys(|_, collation, _| {
            Err(SqlError::internal(format!(
                "the session has no sort keys for collation {collation}"
            )))
        })
    }
}
