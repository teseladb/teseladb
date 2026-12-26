//! How an interval that nobody reads any more is left without anything (031): what the transactions that ended left in it
//! goes first, as in any other read.

use std::rc::Rc;

use teseladb_range::host::RangeError;
use teseladb_range::push::TxnView;
use teseladb_rel_core::error::{SqlError, SqlResult};

use crate::client::Client;
use crate::port::{Cluster, Read};

/// The most rows of a page of what is removed.
const PAGE: usize = 1_000;
/// How long it waits before it looks again at what is in its way, in milliseconds.
const PAUSE_MS: u64 = 20;
/// How long it goes on without removing anything, in milliseconds: whoever is in its way did not end.
const STUCK_MS: u64 = 30_000;

/// Takes some keys of one range out of it, outside any transaction.
pub type Remove<'a> = &'a dyn Fn(Vec<Vec<u8>>) -> SqlResult<Result<(), RangeError>>;

/// Removes what an interval has, whose readers are gone.
///
/// # Errors
///
/// A transaction that goes on is in its way, or a range did not answer.
pub fn clear(
    cluster: &Rc<dyn Cluster>,
    (start, end): (&[u8], &[u8]),
    remove: Remove<'_>,
) -> SqlResult<()> {
    let mut client = Client::new(cluster.clone());
    let mut from = start.to_vec();
    let mut moved = cluster.now().physical;
    loop {
        let last = cluster.range_end(&from)?;
        let ends = last.is_empty() || (!end.is_empty() && last.as_slice() >= end);
        let to = if ends { end } else { last.as_slice() };
        let stopped = match next_page(cluster, (&from, to), remove)? {
            Ok(next) => {
                moved = cluster.now().physical;
                match next {
                    Some(at) => from = at,
                    None if ends => return Ok(()),
                    None => from = last,
                }
                continue;
            }
            Err(e) => e,
        };
        if let RangeError::ReadIntent { owners, .. } = &stopped {
            let mut left = false;
            for owner in owners {
                left |= client.take_left(owner, to)?;
            }
            if left {
                moved = cluster.now().physical;
                continue;
            }
        }
        if cluster.now().physical >= moved.saturating_add(STUCK_MS) {
            let message = format!("what nobody reads could not be removed: {stopped:?}");
            return Err(SqlError::internal(message));
        }
        if stopped == RangeError::OutOfRange {
            cluster.forget_route(&from);
        }
        cluster.sleep_ms(PAUSE_MS)?;
    }
}

/// Removes the first rows of a part of a range, and gives where to go on if there are more.
fn next_page(
    cluster: &Rc<dyn Cluster>,
    span: (&[u8], &[u8]),
    remove: Remove<'_>,
) -> SqlResult<Result<Option<Vec<u8>>, RangeError>> {
    let read = Read { ts: cluster.mark()?, uncertain_to: None, view: TxnView::default() };
    let (rows, next) = match cluster.scan(span, &read, PAGE, false)? {
        Ok(page) => page,
        Err(e) => return Ok(Err(e)),
    };
    if !rows.is_empty()
        && let Err(e) = remove(rows.into_iter().map(|(key, _)| key).collect())?
    {
        return Ok(Err(e));
    }
    Ok(Ok(next))
}
