//! The recount of a range's live documents (007 FR-039, H-004): while the counts of a range it
//! leads are estimated, the leader counts the documents of each collection at the entry it has
//! applied and proposes `AdjustCounts`, at most once every [`RECOUNT_EVERY`]. Each replica adds
//! the counted writes that followed and takes the counts as exact only if nothing after that
//! entry left them estimated. With every node reading them, it counts the bytes of BSON and of
//! keys of the documents too, and recounts while only those are estimated.

use super::*;
use crate::doc_count::{DocScan, Recount};

/// The least time between two recounts of a range.
pub(crate) const RECOUNT_EVERY: Nanos = Nanos::from_millis(1_000);

/// A leader's recount: idle until a time, or counting at an entry.
#[derive(Default)]
pub(crate) enum RecountJob {
    /// Nothing until then.
    #[default]
    Idle,
    /// Waiting until it may count again.
    Until(Nanos),
    /// Counting the documents the range held at entry `base`.
    Counting { base: u64, scan: Box<DocScan> },
}

impl RangeHost {
    /// Moves the recount of range `g` on; `true` if it proposed.
    pub(super) fn recount_step<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        now: Nanos,
    ) -> bool {
        // With every node reading them, bytes that are estimated are recounted too.
        let sized = self.sized_counts;
        let dirty = core.state_machine(g).is_some_and(|sm| {
            sm.counts_dirty() || (sized && sm.shared_counts().is_some_and(|c| !c.sized()))
        });
        let applied = core.state_machine(g).map_or(0, StateMachine::applied_index);
        let lsm = self.lsm.clone();
        let Some(r) = self.ranges.get_mut(&g) else { return false };
        let (start, end) = (r.start.clone(), r.end.clone());
        let Some(l) = r.leader.as_mut() else { return false };
        // As a write, nothing before the leader applied what earlier terms left in its log.
        if !self.counted_writes || !dirty || !l.caught_up(core, g) {
            l.recount = RecountJob::Idle;
            return false;
        }
        if let RecountJob::Until(at) = l.recount
            && now < at
        {
            return false;
        }
        let (base, mut scan) = match std::mem::take(&mut l.recount) {
            RecountJob::Counting { base, scan } => (base, scan),
            // The view and the entry are taken together: nothing applies in between.
            RecountJob::Idle | RecountJob::Until(_) => {
                (applied, Box::new(DocScan::new(&lsm, &start, &end)))
            }
        };
        let Some(done) = scan.step(&lsm) else {
            l.recount = RecountJob::Counting { base, scan };
            return false;
        };
        l.recount = RecountJob::Until(now + RECOUNT_EVERY);
        let Recount::Counted(docs, sizes) = done else { return false };
        let counts = docs.into_iter().collect();
        let sizes = sized.then(|| sizes.into_iter().collect());
        let payload = Command::AdjustCounts { base, counts, sizes }.encode();
        let zero = Hlc { physical: 0, logical: 0 };
        core.propose_at(g, zero, now, |_| Ok::<_, std::convert::Infallible>(payload)).is_ok()
    }
}
