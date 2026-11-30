//! `doc_counts` (007 FR-039, MQLR row 13): a replica's counts of live documents, while they say
//! they stand for the documents (exact, no intent of a transaction unresolved on a document of the
//! range), are what a scan of the range at its newest versions finds, the scan the leader's
//! recount runs (`DocScan`): the same documents of each collection, and no intent on a document.
//! And the counts' local key the last applied entry wrote carries the intents the range had
//! unresolved then: the short layout of the key (no intents word, row 13) only without any. A
//! node that reads the key without the intents' own key (one opening a range that never wrote it,
//! or one rolled back to 0.2.2) takes the counts it reads for the documents.
//!
//! The transaction workloads run it on every live replica of their ranges, after crashes and
//! restarts, snapshots, and transactions whose intents are put and resolved. Variant
//! `counts_short_layout_drops_intents`: the short layout written while an intent is pending.

use std::cell::RefCell;

use teseladb_lsm::Lsm;
use teseladb_multiraft::StateMachine;
use teseladb_range::doc_count::{DocScan, Recount};
use teseladb_range::sm::{RangeSm, RangeState};
use teseladb_types::GroupId;

/// Name of the checker.
pub const CHECKER: &str = "doc_counts";

/// Steps of the scan a check waits for at most: past them (blocks being read from the disk) the
/// check of that replica is left for the next one.
const MAX_STEPS: usize = 64;

/// How a check of one replica ended without a violation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    /// Its counts were compared with what the scan found.
    Compared,
    /// Nothing to compare: estimated counts, an intent unresolved, a replay of entries the LSM
    /// already holds, or the scan could not end now.
    Skipped,
}

/// Checks replica `sm` of range `g`, whose core's LSM is `lsm`.
///
/// # Errors
///
/// What does not hold, readable.
pub fn check(g: GroupId, sm: &RangeSm, lsm: &RefCell<Lsm>) -> Result<Checked, String> {
    // While the replica replays entries its LSM already holds, the two are at different entries.
    if lsm.borrow().flushed_index(g) > sm.applied_index() {
        return Ok(Checked::Skipped);
    }
    let applied = sm.applied_index();
    if let (Some(intents), Some((written, Some(stored)))) =
        (sm.unresolved_intents(), sm.stored_counts())
        && written == sm.applied_mark()
        && stored.exact()
        && stored.intents != intents
    {
        return Err(format!(
            "range {} at entry {applied}: the counts' key written by the last entry says {} \
             unresolved intents, the range has {intents}",
            g.0, stored.intents
        ));
    }
    let Some(docs) = sm.doc_counts() else { return Ok(Checked::Skipped) };
    let (start, end) = sm.bounds();
    let mut scan = DocScan::new(lsm, start, end);
    for _ in 0..MAX_STEPS {
        match scan.step(lsm) {
            None => {}
            Some(Recount::Counted(found, _)) if found == *docs => return Ok(Checked::Compared),
            Some(Recount::Counted(found, _)) => {
                return Err(format!(
                    "range {} at entry {applied}: exact counts {docs:?}, a scan finds {found:?}",
                    g.0
                ));
            }
            Some(Recount::Intent) => {
                return Err(format!(
                    "range {} at entry {applied}: the counts say no intent is unresolved, a scan \
                     meets one on a document",
                    g.0
                ));
            }
            Some(Recount::Failed) => return Ok(Checked::Skipped),
        }
    }
    Ok(Checked::Skipped)
}
