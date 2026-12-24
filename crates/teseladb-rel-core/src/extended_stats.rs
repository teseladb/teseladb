//! Translated from statistics/extended_stats.c of the reference (see NOTICE): the values that keep the statistics of several
//! columns together, which `ANALYZE` writes and the planner reads.

pub mod dependencies;
pub mod mcv;
pub mod ndistinct;

pub use dependencies::{Dependencies, Dependency};
pub use mcv::{McvItem, McvList};
pub use ndistinct::{Distinct, DistinctItem};

use crate::bytes::ByteReader;
use crate::{SqlError, SqlResult};

/// The most columns and expressions of some statistics.
pub const MOST_COLUMNS: usize = 8;

/// Some numbers of columns.
fn columns(r: &mut ByteReader<'_>, count: usize) -> SqlResult<Vec<i16>> {
    if !(2..=MOST_COLUMNS).contains(&count) {
        return Err(SqlError::internal(format!("statistics of {count} columns")));
    }
    (0..count).map(|_| r.i16()).collect()
}
