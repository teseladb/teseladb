//! What the ranges still have of what the tables were. Each one forgets the versions below a mark that goes up with the clock
//! and never comes down, so only the ranges know it: how long the cluster keeps the history may have been another before.
//! A range that forgot something still gives the changes that are left, so who reads them asks for this afterwards.

use teseladb_hlc::Hlc;
use teseladb_rel_core::{Oid, SqlError, SqlResult, states};
use teseladb_rel_txn::client::{Client, Mark};
use teseladb_rel_txn::port::Cluster;

use super::node::Shared;
use super::slots::Slot;
use super::{Lsn, mark, position};
use crate::node::leases::{Part, key};

/// What no range forgot yet, in milliseconds: the least that a cluster keeps is a second, and the clocks of its nodes are
/// less than the rest of it apart.
const RECENT_MS: u64 = 500;
/// The bits of a position in its file of the log.
const SEGMENT_BITS: u32 = 24;

/// Whether the ranges of some keys have all that was committed above a mark.
fn is_whole(shared: &Shared, keys: &[Vec<u8>], from: Hlc) -> SqlResult<bool> {
    if shared.cluster.now().physical.saturating_sub(from.physical) < RECENT_MS {
        return Ok(true);
    }
    match Client::new(shared.cluster.clone()).get(&Mark::of(from), None, keys) {
        Ok(_) => Ok(true),
        // What a read that is of no transaction gets when its mark is below that of the range.
        Err(e) if e.code == states::T_R_SERIALIZATION_FAILURE => Ok(false),
        Err(e) => Err(e),
    }
}

/// The first key of each range of an interval.
fn firsts(cluster: &dyn Cluster, (start, end): (&[u8], &[u8])) -> SqlResult<Vec<Vec<u8>>> {
    let mut keys = vec![start.to_vec()];
    loop {
        let next = cluster.range_end(&keys[keys.len() - 1])?;
        if next.is_empty() || next.as_slice() >= end {
            return Ok(keys);
        }
        keys.push(next);
    }
}

/// Fails when a range of an interval whose changes above a mark were just read did not have all of them.
pub(super) fn check(shared: &Shared, span: (&[u8], &[u8]), from: Hlc) -> SqlResult<()> {
    if is_whole(shared, &firsts(&*shared.cluster, span)?, from)? {
        return Ok(());
    }
    // The place it asks for is that of the first change it does not have, as in the reference.
    let at = position(from);
    let text = format!(
        "requested WAL segment 00000001{:08X}{:08X} has already been removed",
        at >> u32::BITS,
        (at & u64::from(u32::MAX)) >> SEGMENT_BITS
    );
    Err(SqlError::new(states::UNDEFINED_FILE, text))
}

/// The places from which some slots read whose changes are not kept any more.
pub(super) fn lost(shared: &Shared, slots: &[Slot]) -> SqlResult<Vec<Lsn>> {
    let is_read = |slot: &&Slot| slot.invalidated.is_none() && slot.restart != 0;
    let mut places: Vec<Lsn> = slots.iter().filter(is_read).map(|slot| slot.restart).collect();
    places.sort_unstable();
    places.dedup();
    // Every read of the changes begins with this key.
    let version = key(&shared.root, Part::Version, Oid::INVALID, &[]);
    let mut gone = 0;
    for at in &places {
        if is_whole(shared, std::slice::from_ref(&version), mark(at.saturating_sub(1)))? {
            break;
        }
        gone += 1;
    }
    places.truncate(gone);
    Ok(places)
}
