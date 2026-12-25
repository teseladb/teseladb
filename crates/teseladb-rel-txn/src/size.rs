//! How much an interval of a range holds (032 FR-014), without reading all of it.

use teseladb_range::push::TxnView;
use teseladb_rel_core::error::SqlResult;

use crate::port::{Cluster, Read};

/// How many rows of an interval are read. What there is beyond them is worked out.
pub const LOOKED: u64 = 8_000;

const PAGE: usize = 1_000;

/// The keys an interval of one range holds and their bytes, for who knows this of the transactions: those of its first
/// `looked` rows, and of the others by how much more the interval takes in the store, which `taken` says. The tables that
/// share the range do not count, and what the transaction itself has written does. What cannot be read because another
/// transaction still has to take it away is not counted.
pub fn measure(
    cluster: &dyn Cluster,
    (from, to): (&[u8], &[u8]),
    view: &TxnView,
    looked: u64,
    taken: impl Fn(&[u8], &[u8]) -> SqlResult<u64>,
) -> SqlResult<(u64, u64)> {
    let read = Read { ts: cluster.now(), uncertain_to: None, view: view.clone() };
    let (mut keys, mut bytes) = (0, 0);
    let mut at = from.to_vec();
    while keys < looked {
        let Ok((rows, next)) = cluster.scan((&at, to), &read, PAGE, false)? else {
            return Ok((keys, bytes));
        };
        keys += rows.len() as u64;
        bytes += rows.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum::<u64>();
        match next {
            Some(next) => at = next,
            None => return Ok((keys, bytes)),
        }
    }
    let (some, whole) = (taken(from, &at)?, taken(from, to)?);
    if some == 0 || whole < some {
        return Ok((keys, bytes));
    }
    let more = |n: u64| (u128::from(n) * u128::from(whole) / u128::from(some)) as u64;
    Ok((more(keys), more(bytes)))
}
