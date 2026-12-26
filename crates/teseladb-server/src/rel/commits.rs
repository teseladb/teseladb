//! The commits of the sessions of SQL by the way each was made, and the commits of several ranges that a leader refused
//! (033 FR-022), for `/metrics`.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_range::host::JoinRefusal;
use teseladb_rel_txn::port::CommitWay;

static WAYS: [AtomicU64; CommitWay::ALL.len()] =
    [const { AtomicU64::new(0) }; CommitWay::ALL.len()];

static REFUSED: [AtomicU64; JoinRefusal::ALL.len()] =
    [const { AtomicU64::new(0) }; JoinRefusal::ALL.len()];

/// Counts a transaction that committed in a way.
pub(super) fn count(way: CommitWay) {
    WAYS[way as usize].fetch_add(1, Ordering::Relaxed);
}

/// Who refused a commit first, of what its ranges answered: the others let go of it because of that one.
fn first(by: &[JoinRefusal]) -> JoinRefusal {
    let own = by.iter().copied().find(|why| *why != JoinRefusal::Elsewhere);
    own.unwrap_or(JoinRefusal::Elsewhere)
}

/// Counts a commit of several ranges that was refused, by why the first leader did.
pub(super) fn refused(by: &[JoinRefusal]) {
    REFUSED[first(by) as usize].fetch_add(1, Ordering::Relaxed);
}

/// The transactions of the node that committed in each way since the process started, in the order of
/// [`CommitWay::ALL`].
#[must_use]
pub fn ways() -> [u64; CommitWay::ALL.len()] {
    std::array::from_fn(|i| WAYS[i].load(Ordering::Relaxed))
}

/// The commits of several ranges that were refused for each reason since the process started, in the order of
/// [`JoinRefusal::ALL`].
#[must_use]
pub fn refusals() -> [u64; JoinRefusal::ALL.len()] {
    std::array::from_fn(|i| REFUSED[i].load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_is_refused_by_the_leader_that_did_not_follow_another() {
        let (latched, elsewhere) = (JoinRefusal::Latched, JoinRefusal::Elsewhere);
        assert_eq!(first(&[elsewhere, latched, elsewhere]), latched);
        assert_eq!(first(&[JoinRefusal::Waited, JoinRefusal::Waited]), JoinRefusal::Waited);
        // The one that refused first did not answer.
        assert_eq!(first(&[elsewhere]), elsewhere);
        assert_eq!(first(&[]), elsewhere);
    }

    /// The counters are of the process, and other tests of it commit too: they only go up.
    #[test]
    fn what_is_counted_is_read_by_its_way_and_by_its_reason() {
        let before = (ways(), refusals());
        count(CommitWay::Joint);
        refused(&[JoinRefusal::Elsewhere, JoinRefusal::Lost]);
        let after = (ways(), refusals());
        assert!(after.0[CommitWay::Joint as usize] > before.0[CommitWay::Joint as usize]);
        assert!(after.1[JoinRefusal::Lost as usize] > before.1[JoinRefusal::Lost as usize]);
        // Each one is in the place of its name.
        let joint = CommitWay::ALL.iter().position(|way| *way == CommitWay::Joint);
        let lost = JoinRefusal::ALL.iter().position(|why| *why == JoinRefusal::Lost);
        assert_eq!(
            (joint, lost),
            (Some(CommitWay::Joint as usize), Some(JoinRefusal::Lost as usize))
        );
    }
}
