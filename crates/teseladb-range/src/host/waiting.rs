//! Who waits for something a leader holds, and who goes on when it is let go.
//!
//! A write lets go of its latches when the core says it is applied, and that comes after the [`poll`](RangeHost::poll)
//! of the turn, which looked at the requests while the latches were still held. Each request that finds a latch taken
//! is written down under it, so letting it go wakes those that wait for it and nobody else, and
//! [`go_on`](RangeHost::go_on) moves them in the same turn. Otherwise they wait until something else reaches the core,
//! or until its next tick.

use super::*;
use crate::intents::TxnId;

/// The requests that wait for something held, and the ones that may go on.
#[derive(Debug, Default)]
pub(super) struct Waiting {
    /// By the latch each one found taken.
    latches: BTreeMap<(GroupId, LatchId), BTreeSet<ReqId>>,
    /// Behind a freeze proposed over their keys, by range.
    gates: BTreeMap<GroupId, BTreeSet<ReqId>>,
    /// What they waited for was let go, in the order they came.
    awake: BTreeSet<ReqId>,
    /// Ranges whose split or merge waits for the writes in flight, one of which ended.
    draining: BTreeSet<GroupId>,
    /// Also those that sleep have to be looked at: the keys of a range changed.
    all: bool,
    /// How many requests were looked at because of what they waited for.
    looked: u64,
    /// How many were looked at in the polls.
    polled: u64,
}

impl Waiting {
    /// `id` found latch `held` of range `g` taken.
    pub(super) fn wait_latch(&mut self, g: GroupId, held: LatchId, id: ReqId) {
        self.latches.entry((g, held)).or_default().insert(id);
    }

    /// `id` waits for the freeze proposed in range `g`.
    pub(super) fn wait_gate(&mut self, g: GroupId, id: ReqId) {
        self.gates.entry(g).or_default().insert(id);
    }

    /// Latch `held` of range `g` was let go.
    pub(super) fn let_go(&mut self, g: GroupId, held: LatchId) {
        self.awake.extend(self.latches.remove(&(g, held)).unwrap_or_default());
    }

    /// The freeze proposed in range `g` ended.
    pub(super) fn open_gate(&mut self, g: GroupId) {
        self.awake.extend(self.gates.remove(&g).unwrap_or_default());
    }

    /// A write of range `g`, which drains its writes, ended.
    pub(super) fn drained(&mut self, g: GroupId) {
        self.draining.insert(g);
    }

    /// Those who slept for a row may go on.
    pub(super) fn wake(&mut self, ids: Vec<ReqId>) {
        self.awake.extend(ids);
    }

    /// The latches of range `g` went with its term: a new leader numbers its own from the start.
    pub(super) fn forget(&mut self, g: GroupId) {
        self.latches.retain(|(of, _), _| *of != g);
        self.gates.remove(&g);
        self.draining.remove(&g);
    }

    /// Every request has to be looked at in the next poll, also those that sleep.
    pub(super) fn wake_all(&mut self) {
        self.all = true;
    }

    fn is_empty(&self) -> bool {
        self.awake.is_empty() && self.draining.is_empty()
    }
}

/// The requests that wait for a row, each one of a transaction.
#[derive(Debug, Default)]
pub(super) struct Sleepers {
    /// Its row, its transaction, and when it looks again by itself.
    by_id: BTreeMap<ReqId, (Vec<u8>, TxnId, Nanos)>,
    /// By row, with whether its transaction holds the row already.
    by_key: BTreeMap<Vec<u8>, BTreeMap<TxnId, (ReqId, bool)>>,
}

impl Sleepers {
    pub(super) fn insert(
        &mut self,
        id: ReqId,
        (key, txn, holds): (&[u8], TxnId, bool),
        until: Nanos,
    ) {
        self.remove(id);
        let of_key = self.by_key.entry(key.to_vec()).or_default();
        if let Some((older, _)) = of_key.insert(txn, (id, holds)) {
            self.by_id.remove(&older);
        }
        self.by_id.insert(id, (key.to_vec(), txn, until));
    }

    pub(super) fn remove(&mut self, id: ReqId) {
        let Some((key, txn, _)) = self.by_id.remove(&id) else { return };
        if let Some(of_key) = self.by_key.get_mut(&key) {
            of_key.remove(&txn);
            if of_key.is_empty() {
                self.by_key.remove(&key);
            }
        }
    }

    pub(super) fn asleep(&self, id: ReqId, now: Nanos) -> bool {
        self.by_id.get(&id).is_some_and(|(_, _, until)| *until > now)
    }

    /// Wakes the requests of these transactions that sleep for a row, and those of the ones that hold it: their own lock
    /// does not stop them, so they may go when those before them do not.
    pub(super) fn wake(&mut self, key: &[u8], txns: &[TxnId]) -> Vec<ReqId> {
        let Some(of_key) = self.by_key.get(key) else { return Vec::new() };
        let ids: Vec<ReqId> = {
            let woken = of_key.iter().filter(|(t, (_, holds))| *holds || txns.contains(t));
            woken.map(|(_, (id, _))| *id).collect()
        };
        for id in &ids {
            self.remove(*id);
        }
        ids
    }
}

impl RangeHost {
    /// Whether somebody waits for something that was let go: [`go_on`](RangeHost::go_on) moves them.
    pub fn can_go_on(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// Moves those who waited for a latch or a row that was let go, and those that this lets go in turn, `most` of them
    /// at most: how many it looked at.
    pub fn go_on<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        now: Nanos,
        most: usize,
    ) -> usize {
        self.now = now;
        let mut looked = 0;
        while looked < most {
            if let Some(g) = self.waiting.draining.pop_first() {
                // Each step it takes leads to the next one, until it has to wait for something else.
                if self.split_step(core, g, now) | self.merge_step(core, g, now) {
                    self.waiting.drained(g);
                }
                looked += 1;
                continue;
            }
            let Some(id) = self.waiting.awake.pop_first() else { break };
            // It may have ended, or gone on in a poll, since it was woken.
            if self.reqs.get(&id).is_some_and(waits) {
                self.step(core, id, now);
                looked += 1;
            }
        }
        self.waiting.looked += looked as u64;
        looked
    }

    /// How many requests were looked at because what they waited for was let go.
    pub fn looked_at(&self) -> u64 {
        self.waiting.looked
    }

    /// How many requests the polls looked at.
    pub fn looked_at_in_polls(&self) -> u64 {
        self.waiting.polled
    }

    /// The requests a poll looks at, in the order they came: all but those at rest, which something else moves. With many
    /// clients they are most of them.
    pub(super) fn take_due(&mut self, now: Nanos) -> Vec<ReqId> {
        let awake = std::mem::take(&mut self.waiting.awake);
        let all = std::mem::take(&mut self.waiting.all);
        let looks = |id: &ReqId, r: &Req| all || !r.rests(now) || awake.contains(id);
        let ids: Vec<ReqId> =
            self.reqs.iter().filter(|(id, r)| looks(id, r)).map(|(id, _)| *id).collect();
        self.waiting.polled += ids.len() as u64;
        ids
    }
}

impl Req {
    /// Whether a poll has nothing to do for it: it sleeps for a row, which wakes it when it changes, or the answer of the
    /// core moves it ([`RangeHost::on_done`]).
    fn rests(&self, now: Nanos) -> bool {
        match self {
            Req::Mut(m) => match m.state {
                MutState::Latch => m.asleep_until > now,
                // Those answered before they are applied look at the copies the log has.
                MutState::Proposed(_) => matches!(m.ack, AckWhen::Applied),
                MutState::Answer(_) => true,
                MutState::Read(_) => false,
            },
            Req::Get(q) => matches!(q.state, GetState::Core),
            Req::Purge(_) | Req::Round(_) | Req::Fence(_) => true,
            Req::Changes(_) | Req::Barrier(_) => false,
        }
    }
}

/// Whether a request has not taken yet what it needs to start.
fn waits(r: &Req) -> bool {
    match r {
        Req::Mut(m) => matches!(m.state, MutState::Latch),
        Req::Get(q) => matches!(q.state, GetState::Admit(_)),
        Req::Changes(f) => matches!(f.state, feed::FeedState::Admit { .. }),
        Req::Purge(_) | Req::Round(_) | Req::Fence(_) | Req::Barrier(_) => false,
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const G: GroupId = GroupId(7);

    #[test]
    fn letting_a_latch_go_wakes_only_those_who_wait_for_it() {
        let mut w = Waiting::default();
        for id in 0..200 {
            w.wait_latch(G, LatchId(1 + id % 2), id);
        }
        w.wait_latch(GroupId(8), LatchId(1), 900);
        assert!(w.is_empty());
        w.let_go(G, LatchId(1));
        assert_eq!(w.awake.len(), 100);
        assert!(w.awake.iter().all(|id| id % 2 == 0));
    }

    #[test]
    fn a_new_term_forgets_who_waited_for_the_latches_of_the_last_one() {
        let mut w = Waiting::default();
        w.wait_latch(G, LatchId(1), 1);
        w.wait_gate(G, 2);
        w.wait_latch(GroupId(8), LatchId(1), 3);
        w.forget(G);
        w.let_go(G, LatchId(1));
        w.open_gate(G);
        assert!(w.is_empty());
        w.let_go(GroupId(8), LatchId(1));
        assert_eq!(w.awake, BTreeSet::from([3]));
    }

    #[test]
    fn a_transaction_sleeps_once_for_a_row() {
        let (now, until) = (Nanos::ZERO, Nanos::from_millis(250));
        let mut s = Sleepers::default();
        s.insert(1, (b"k", TxnId(5), false), until);
        s.insert(2, (b"k", TxnId(5), false), until);
        s.insert(3, (b"k", TxnId(6), false), until);
        assert!(!s.asleep(1, now) && s.asleep(2, now) && !s.asleep(2, until));
        assert_eq!(s.wake(b"k", &[TxnId(5), TxnId(9)]), vec![2]);
        assert!(!s.asleep(2, now) && s.asleep(3, now));
        s.insert(4, (b"k", TxnId(7), true), until);
        assert_eq!(s.wake(b"k", &[]), vec![4], "it holds the row");
        s.remove(3);
        s.remove(3);
        assert!(s.by_id.is_empty() && s.by_key.is_empty());
    }
}
