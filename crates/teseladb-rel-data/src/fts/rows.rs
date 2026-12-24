//! The rows of a query that a function of the search in texts reads.

use teseladb_rel_core::services::SpiResult;
use teseladb_rel_core::{Session, SqlResult};

/// How many rows it reads each time.
const ROWS: i64 = 100;

/// Runs a query and gives its rows some at a time, the first ones even if there are none, until there are no more or `each`
/// says that it is enough.
pub fn each_batch(
    s: &mut Session,
    text: &str,
    each: &mut dyn FnMut(&mut Session, &SpiResult) -> SqlResult<bool>,
) -> SqlResult<()> {
    let spi = s.spi();
    let plan = spi.prepare(s, text, &[])?;
    let cursor = spi.open(s, None, &plan, &[], true)?;
    loop {
        let result = spi.fetch(s, &cursor, ROWS)?;
        if !each(s, &result)? || result.rows.is_empty() {
            break;
        }
    }
    spi.close(s, &cursor)
}
