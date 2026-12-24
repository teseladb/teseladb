//! What the functions of the large objects ask the catalogs for: who may read one, and its birth and end.

use crate::datum::Oid;
use crate::error::{SqlError, SqlResult};
use crate::session::Session;

/// What a role wants to do with a large object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LargeObjectUse {
    /// `SELECT`.
    Read,
    /// `UPDATE`.
    Write,
}

/// The slot of the session where the crate of the catalogs leaves its functions. The pages are of the store; the row of
/// the metadata, the privileges and the dependencies are of the catalogs.
#[derive(Clone, Copy)]
pub struct LargeObjects {
    /// Makes an object owned by the current role, with this identifier or, if it is not valid, with a new one.
    pub create: fn(&mut Session, Oid) -> SqlResult<Oid>,
    /// Removes an object with its pages and what depends on it.
    pub remove: fn(&mut Session, Oid) -> SqlResult<()>,
    /// Whether the current role owns an object that is there.
    pub owns: fn(&mut Session, Oid) -> SqlResult<bool>,
    /// Whether the current role may use an object that the active snapshot sees.
    pub allows: fn(&mut Session, Oid, LargeObjectUse) -> SqlResult<bool>,
}

fn absent<T>() -> SqlResult<T> {
    Err(SqlError::internal("the session has no catalog of large objects"))
}

impl Default for LargeObjects {
    fn default() -> LargeObjects {
        LargeObjects {
            create: |_, _| absent(),
            remove: |_, _| absent(),
            owns: |_, _| absent(),
            allows: |_, _, _| absent(),
        }
    }
}
