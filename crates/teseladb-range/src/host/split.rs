//! The leader's side of a split (007 FR-007, FR-022). Group 0 recorded the intent and gave the
//! new range its number; the embedder asks the range's leader with [`RangeHost::split`]. From then
//! on no write on `[at, end)` takes its latches (it waits, and gets `OutOfRange` once the cut is
//! applied); once no latch of that interval is held, every statement on those keys has its
//! idempotence record applied, so the leader reads the whole table and proposes `Split` with it.
//! When the state machine applies the cut, every replica's host follows the new end
//! ([`RangeHost::follow_state`]) and this leader reports the split ([`RangeHost::take_splits`]) for
//! the embedder to complete it in Group 0. A change of term drops the job: the embedder asks the
//! new leader again, or completes the split if the cut is already applied.
//!
//! A range born from a split ([`RangeHost::add_born_range`]) has its first leader propose
//! `SplitGenesis`, which records its parent in its own log.

use super::*;
use crate::command::CopiedRecord;
use crate::local_keys::{LiveScan, RecordScan, split_count_spans};

/// Where a leader's split is.
pub(crate) enum SplitJob {
    /// None asked.
    Idle,
    /// Writes on `[at, end)` wait; the leader waits for their latches to go.
    Draining { at: Vec<u8>, new_range: GroupId },
    /// Reading the idempotence table.
    Scanning { at: Vec<u8>, new_range: GroupId, scan: Box<RecordScan> },
    /// Counting the live bytes of `[at, end)`, with the records read.
    Counting { at: Vec<u8>, new_range: GroupId, records: Vec<CopiedRecord>, scan: Box<LiveScan> },
    /// `Split` is built and its log had no room for it (`Overloaded`): it goes again at `retry_at`, and each refusal
    /// doubles the wait up to [`CUT_RETRY_MOST`]. Writes on `[at, end)` keep waiting, so what was read stays true.
    Proposing { at: Vec<u8>, new_range: GroupId, payload: Vec<u8>, retry_at: Nanos, pause: Nanos },
    /// `Split` is proposed; it ends when the state machine's end is `at`.
    Proposed { at: Vec<u8>, new_range: GroupId },
}

/// The first wait before a cut its log refused as overloaded goes again.
pub(crate) const CUT_RETRY_FIRST: Nanos = Nanos::from_millis(10);
/// The longest wait between two tries of a cut its log refuses as overloaded.
pub(crate) const CUT_RETRY_MOST: Nanos = Nanos::from_millis(500);

/// What became of a try to propose a cut.
enum CutTry {
    /// In the log.
    Proposed,
    /// The log had no room (`Overloaded`): it goes again later.
    Full,
    /// Refused for good (no longer the leader, too large): the job is dropped, with why.
    Refused(String),
}

/// Proposes the built `Split` of `g`.
fn try_cut<S: StateMachine>(
    core: &mut MultiRaftCore<S>,
    g: GroupId,
    payload: &[u8],
    now: Nanos,
) -> CutTry {
    let zero = Hlc { physical: 0, logical: 0 };
    let build = |_| Ok::<_, std::convert::Infallible>(payload.to_vec());
    match core.propose_at(g, zero, now, build) {
        Ok(_) => CutTry::Proposed,
        Err(ProposeAt::Op(OpError::Overloaded)) => CutTry::Full,
        Err(e) => CutTry::Refused(format!("its log refused the cut: {e:?}")),
    }
}

impl SplitJob {
    /// The first key of the writes that wait.
    pub(crate) fn gate(&self) -> Option<&[u8]> {
        match self {
            SplitJob::Idle => None,
            SplitJob::Draining { at, .. }
            | SplitJob::Scanning { at, .. }
            | SplitJob::Counting { at, .. }
            | SplitJob::Proposing { at, .. }
            | SplitJob::Proposed { at, .. } => Some(at),
        }
    }
}

/// A split this host's leader saw applied: the embedder completes it in Group 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitDone {
    /// The range that was cut.
    pub g: GroupId,
    /// First key of the new range.
    pub at: Vec<u8>,
    /// The new range.
    pub new_range: GroupId,
}

impl RangeHost {
    /// Asks the leader of range `g` to split it at `at` into `new_range`, as Group 0 recorded.
    /// `false` if this host does not lead `g`, `at` is not strictly inside it, or another split
    /// is in progress.
    pub fn split(&mut self, g: GroupId, at: &[u8], new_range: GroupId) -> bool {
        let Some(r) = self.ranges.get_mut(&g) else { return false };
        let inside = r.start.as_slice() < at && at < r.end.as_slice();
        let Some(l) = r.leader.as_mut().filter(|l| inside && matches!(l.split, SplitJob::Idle))
        else {
            return false;
        };
        l.split = SplitJob::Draining { at: at.to_vec(), new_range };
        true
    }

    /// Range `g` was born from `parent`'s `Split` at index `at_index`: it covers `[start, end)`
    /// and its first leader proposes `SplitGenesis`.
    pub fn add_born_range(
        &mut self,
        g: GroupId,
        start: Vec<u8>,
        end: Vec<u8>,
        parent: GroupId,
        at_index: u64,
    ) {
        self.add_range(g, start, end);
        self.ranges.entry(g).and_modify(|r| r.genesis = Some((parent, at_index)));
    }

    /// The splits this host's leaders saw applied since the last call.
    pub fn take_splits(&mut self) -> Vec<SplitDone> {
        std::mem::take(&mut self.splits)
    }

    /// The splits this host's leaders dropped since the last call, with why: the embedder asks
    /// again, and the node's log says it (FR-005).
    pub fn take_split_drops(&mut self) -> Vec<(GroupId, String)> {
        std::mem::take(&mut self.split_drops)
    }

    /// Where the split of range `g` is, if this host leads it and one runs.
    pub fn split_phase(&self, g: GroupId) -> Option<&'static str> {
        match &self.ranges.get(&g)?.leader.as_ref()?.split {
            SplitJob::Idle => None,
            SplitJob::Draining { .. } => Some("draining"),
            SplitJob::Scanning { .. } => Some("scanning"),
            SplitJob::Counting { .. } => Some("counting"),
            SplitJob::Proposing { .. } => Some("proposing"),
            SplitJob::Proposed { .. } => Some("proposed"),
        }
    }

    /// Moves the split of range `g` if this host leads it and its range applied the entries of
    /// earlier terms; `true` if it moved.
    pub(super) fn split_step<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        now: Nanos,
    ) -> bool {
        let lsm = self.lsm.clone();
        let led = self.ranges.get_mut(&g).and_then(|r| {
            let (start, end) = (r.start.clone(), r.end.clone());
            r.leader.as_mut().filter(|l| l.caught_up(core, g)).map(|l| (start, end, l))
        });
        let Some((start, end, l)) = led else { return false };
        let newest = Hlc { physical: u64::MAX, logical: u32::MAX };
        match &mut l.split {
            SplitJob::Idle => false,
            // A cut an earlier leader proposed, applied since the split was asked for, already
            // put the key at the end (or past it): a second `Split` there would stop the range.
            SplitJob::Draining { at, .. } if *at <= start || *at >= end => {
                l.split = SplitJob::Idle;
                true
            }
            SplitJob::Draining { at, new_range } => {
                // What is kept in memory goes to the log first: the new range has another leader (033 FR-004).
                if l.latches.read_wait(at, &end, newest, WaitFor::Every) != ReadWait::Free
                    || !l.rows.drain()
                {
                    return false;
                }
                let scan = Box::new(RecordScan::new(&lsm, g));
                l.split = SplitJob::Scanning { at: at.clone(), new_range: *new_range, scan };
                true
            }
            SplitJob::Scanning { at, new_range, scan } => match scan.step(&lsm) {
                None => false,
                Some(Err(())) => {
                    // The table could not be read: the embedder asks again.
                    l.split = SplitJob::Idle;
                    self.split_drops.push((g, "the idempotence table could not be read".into()));
                    true
                }
                Some(Ok(records)) => {
                    // The right half's derived writes go with its data (026 FR-066).
                    let derived = core
                        .state_machine(g)
                        .map(RangeState::embed_gc_intervals)
                        .unwrap_or_default();
                    let spans = split_count_spans(at, &end, &derived);
                    let scan = Box::new(LiveScan::over(&lsm, spans));
                    let (at, new_range) = (at.clone(), *new_range);
                    l.split = SplitJob::Counting { at, new_range, records, scan };
                    true
                }
            },
            SplitJob::Counting { at, new_range, records, scan } => match scan.step(&lsm) {
                None => false,
                Some(Err(())) => {
                    // The count could not be read: the embedder asks again.
                    l.split = SplitJob::Idle;
                    self.split_drops.push((g, "the live bytes could not be counted".into()));
                    true
                }
                Some(Ok(right_live)) => {
                    #[cfg(teseladb_bug = "split_loses_intents")]
                    drop_intents(core, g, &scan.intents, now);
                    let (at, new_range) = (at.clone(), *new_range);
                    // Only the records a retry can bring to the new range (FR-022).
                    let records: Vec<CopiedRecord> = std::mem::take(records)
                        .into_iter()
                        .filter(|r| crate::local_keys::reaches(r, &at))
                        .collect();
                    let split = Command::Split { at: at.clone(), new_range, records, right_live };
                    let payload = split.encode();
                    l.split = match try_cut(core, g, &payload, now) {
                        CutTry::Proposed => SplitJob::Proposed { at, new_range },
                        // A full log keeps the job: draining, reading and counting again would let
                        // the writes past the cut in, and under load the cut never got its turn.
                        CutTry::Full => {
                            let (retry_at, pause) = (now + CUT_RETRY_FIRST, CUT_RETRY_FIRST);
                            SplitJob::Proposing { at, new_range, payload, retry_at, pause }
                        }
                        // A refusal for good (a handover) drops it: the embedder asks again.
                        CutTry::Refused(why) => {
                            self.split_drops.push((g, why));
                            SplitJob::Idle
                        }
                    };
                    true
                }
            },
            SplitJob::Proposing { retry_at, .. } if now < *retry_at => false,
            SplitJob::Proposing { at, new_range, payload, retry_at, pause } => {
                match try_cut(core, g, payload, now) {
                    CutTry::Proposed => {
                        l.split = SplitJob::Proposed { at: at.clone(), new_range: *new_range };
                    }
                    CutTry::Full => {
                        *pause = (*pause + *pause).min(CUT_RETRY_MOST);
                        *retry_at = now + *pause;
                        return false;
                    }
                    CutTry::Refused(why) => {
                        self.split_drops.push((g, why));
                        l.split = SplitJob::Idle;
                    }
                }
                true
            }
            SplitJob::Proposed { at, new_range } => {
                if end != *at {
                    return false;
                }
                let done = SplitDone { g, at: at.clone(), new_range: *new_range };
                l.split = SplitJob::Idle;
                self.splits.push(done);
                true
            }
        }
    }

    /// The first leader of a range born from a split proposes `SplitGenesis`; `true` if it did.
    pub(super) fn genesis_step<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        now: Nanos,
    ) -> bool {
        let pending = self.ranges.get(&g).and_then(|r| {
            r.genesis.filter(|_| r.leader.as_ref().is_some_and(|l| l.caught_up(core, g)))
        });
        let Some((parent, at_index)) = pending else { return false };
        let end = self.ranges.get(&g).map(|r| r.end.clone()).unwrap_or_default();
        let payload = Command::SplitGenesis { parent, at_index, end }.encode();
        let zero = Hlc { physical: 0, logical: 0 };
        let build = |_| Ok::<_, std::convert::Infallible>(payload);
        let proposed = core.propose_at(g, zero, now, build).is_ok();
        self.ranges.entry(g).and_modify(|r| r.genesis = r.genesis.filter(|_| !proposed));
        proposed
    }

    /// Follows the end each state machine applied (a split's cut, a merge) and whether it is
    /// frozen for a merge; `true` if one moved. The views of a range that froze serve nothing more, and the node's clock,
    /// which the merge hears, goes past every mark read through them.
    pub(crate) fn follow_bounds<S: StateMachine + RangeState>(
        &mut self,
        core: &MultiRaftCore<S>,
    ) -> bool {
        let mut moved = false;
        for (g, r) in &mut self.ranges {
            let sm = core.state_machine(*g);
            if let Some(end) = sm.and_then(RangeState::end).filter(|e| *e != r.end.as_slice()) {
                r.end = end.to_vec();
                moved = true;
                // The views of the keys it held serve nothing more (FR-028): the range that
                // takes the keys it gives away starts after this, on this node too.
                if let Some(l) = r.leader.as_mut() {
                    l.standing.renew();
                }
            }
            let frozen = sm.is_some_and(RangeState::frozen);
            moved |= r.frozen != frozen;
            if frozen
                && !r.frozen
                && let Some(l) = r.leader.as_mut()
            {
                self.clock.0.update(l.standing.end(&l.cache.outside()));
                self.views_until.remove(g);
            }
            r.frozen = frozen;
        }
        if moved {
            self.waiting.wake_all();
        }
        moved
    }
}

/// Faulty variant (007 T017): the split retracts the intents of the half that moves, as if their
/// transactions had aborted, so a transaction that commits loses its write there.
#[cfg(teseladb_bug = "split_loses_intents")]
fn drop_intents<S: StateMachine>(
    core: &mut MultiRaftCore<S>,
    g: GroupId,
    intents: &[(Vec<u8>, Hlc, Vec<u8>)],
    now: Nanos,
) {
    use crate::command::Resolution;
    use crate::intents::{Intent, TxnStatus};
    let zero = Hlc { physical: 0, logical: 0 };
    for (key, intent_ts, payload) in intents {
        let Ok(intent) = Intent::decode(payload) else { continue };
        let resolutions =
            vec![Resolution { key: key.clone(), intent_ts: *intent_ts, commit: None }];
        let cmd = Command::ResolveIntents {
            txn: intent.txn,
            status: TxnStatus::Aborted,
            commit_ts: zero,
            resolutions,
            live_delta: 0,
            docs: None,
        };
        let payload = cmd.encode();
        let _ = core.propose_at(g, zero, now, |_| Ok::<_, std::convert::Infallible>(payload));
    }
}
