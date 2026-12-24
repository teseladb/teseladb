//! What the types of this crate share: calls to the functions of other types, the operators of a type, the binary format
//! and the errors an input function may keep for its caller.

pub mod agg;
pub mod call;
pub mod qsort;
pub mod sort;
pub mod typcache;
pub mod wire;

pub use call::{Func, Io, format_type, next_of};
pub use typcache::{TypeOps, type_ops};

use teseladb_rel_core::{Datum, FnCall, SqlError, SqlResult};

/// The largest value, in bytes.
pub const MAX_VALUE: usize = 0x3fff_ffff;

/// Why a value could not be read: an error of its text, which the caller may have asked to keep, or any other.
#[derive(Debug)]
pub enum Fail {
    /// An error of the data.
    Soft(SqlError),
    /// Any other error.
    Hard(SqlError),
}

impl From<SqlError> for Fail {
    fn from(e: SqlError) -> Fail {
        Fail::Hard(e)
    }
}

impl From<Fail> for SqlError {
    fn from(e: Fail) -> SqlError {
        match e {
            Fail::Soft(e) | Fail::Hard(e) => e,
        }
    }
}

/// The result of reading a value.
pub type Read<T> = Result<T, Fail>;

/// Fails with an error of the data.
#[cold]
pub fn soft<T>(e: SqlError) -> Read<T> {
    Err(Fail::Soft(e))
}

/// Ends an input function: an error of the data is left for the caller that asked for it.
pub fn finish(call: &mut FnCall<'_>, result: Read<Option<Datum>>) -> SqlResult<Option<Datum>> {
    match result {
        Ok(value) => Ok(value),
        Err(Fail::Soft(e)) => call.soft_fail(e),
        Err(Fail::Hard(e)) => Err(e),
    }
}

/// The spaces the scanner of SQL knows.
pub fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}
