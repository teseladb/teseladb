//! The marks of the `sql` workload's statements under writes in flight (025 FR-023, FR-081, T074b; lanes H and R8).
//!
//! A turn draws writes over the ranges of a collection, each with the mark it took from the clock as it entered its
//! range's log and its index there, and one of three ways a statement chooses its mark and its fragments read:
//!
//! - closed marks of the leaders' views: each range's leader applied a drawn part of its log and last closed a drawn
//!   mark; its view closes at [`view_closed`], the statement's mark is [`closed_statement_mark`] of the views, and a
//!   fragment reads the view when [`view_serves_at`] says it serves the mark (what the view applied), else through
//!   its range's core (every write at or below the mark, which the read waits for);
//! - replicas: each range has followers that applied a drawn part of the log and heard its leader's closing; the
//!   statement's mark is [`replica_statement_mark`] of the lowest closing and the client's `afterClusterTime`, and a
//!   fragment reads the first follower whose closed mark covers the mark ([`follower_mark`]), else the leader;
//! - `linearizable`: the leaders' clocks run ahead of the coordinator's, each leader gives a mark at or above every
//!   write it confirmed, and the statement's mark is [`linearizable_statement_mark`];
//! - closed marks after a quiet spell (MQLR row 4): a statement asks for closed marks and the next publication closes
//!   the idle ranges at the clock; then no statement comes for longer than
//!   [`CLOSED_DEMAND_SPAN`](teseladb_range::host::CLOSED_DEMAND_SPAN) of simulated time while the ranges take writes,
//!   apply and answer some, keep others in flight and some change leader. Each leader keeps a [`ClosedDemand`], the
//!   node's own, and publishes its view at each poll as the core does ([`view_kept`] decides whether it keeps the
//!   last one). The statement after the spell reads the views published without demand (they close at what they
//!   applied), or one more statement reads the views of the publication that follows its ask (at the clock again).
//!
//! The functions are the node's own, so their faulty variants reach the model. What the fragments read must be the
//! documents the statement must see: every write at or below its mark, and every write it must see whatever its
//! mark (the writes its views answered, the writes the leaders answered during a quiet spell, the writes the client
//! saw before its `afterClusterTime`, the writes the leaders confirmed before a `linearizable` statement), and no
//! other (`sql_equivalence`).

use teseladb_bson::{Document, Value};
use teseladb_hlc::Hlc;
use teseladb_range::closed_ts::{
    ClosedDemand, follower_mark, view_closed, view_kept, view_serves_at,
};
use teseladb_range::host::CLOSED_DEMAND_SPAN;
use teseladb_sqlexec::statement_mark::{
    closed_statement_mark, linearizable_statement_mark, replica_statement_mark,
};
use teseladb_types::Nanos;

use crate::world::World;

/// Writes of a turn at most.
const MAX_WRITES: u64 = 12;
/// Followers of each range.
const FOLLOWERS: usize = 2;
/// The clock before the first write of a turn.
const START: u64 = 1_000;
/// How far behind the newest write the coordinator's clock may be under `linearizable`.
const COORDINATOR_BEHIND: u64 = 40;
/// How much longer than the demand's span a quiet spell lasts, at most, in milliseconds of simulated time.
const IDLE_EXTRA_MS: u64 = 5_000;
/// The chance that a range changes leader during a quiet spell.
const LEADER_CHANGE: f64 = 0.3;
/// The chance that the checked statement is the one after the publication that follows the first statement's ask.
const SECOND_STATEMENT: f64 = 0.3;

/// How the statement of a turn took its mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The closed marks of the leaders' views.
    Closed,
    /// A mark the followers serve.
    Replica,
    /// A `linearizable` statement on the leaders.
    Linearizable,
    /// The closed marks of the leaders' views after a quiet spell longer than the demand's span.
    AfterIdle,
}

/// What the fragments of a statement read, and what it must see.
#[derive(Debug)]
pub(crate) struct Marked {
    /// How the statement took its mark.
    pub(crate) kind: Kind,
    /// Its mark.
    pub(crate) mark: u64,
    /// The documents its fragments read, in the collection's order.
    pub(crate) read: Vec<Document>,
    /// The documents it must see.
    pub(crate) truth: Vec<Document>,
}

/// A write: its mark, its range, its index in the range's log (from 1) and the document it raises.
#[derive(Debug, Clone, Copy)]
struct Write {
    mark: u64,
    range: usize,
    index: u64,
    doc: usize,
}

/// The writes of a turn, the last index of each range's log and the clock after them.
struct History {
    writes: Vec<Write>,
    last: Vec<u64>,
    now: u64,
}

fn hlc(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

/// The range of document `doc` among the ranges that end at `cuts`.
fn range_of(cuts: &[usize], doc: usize) -> usize {
    cuts.iter().position(|&end| doc < end).unwrap_or(cuts.len().saturating_sub(1))
}

/// `doc` after a write: its `n` raised by 100, so every family of statements can tell it.
fn raised(doc: &Document) -> Document {
    let mut out = Document::new();
    for (key, value) in doc.iter() {
        let value = match value {
            Value::Int64(n) if key == "n" => Value::Int64(n + 100),
            other => other.clone(),
        };
        out.push(key, value);
    }
    out
}

/// Writes over `docs` documents cut into ranges at `cuts`, with increasing marks.
fn history(w: &mut World, docs: usize, cuts: &[usize]) -> History {
    let mut h = History::new(cuts.len());
    h.writes_up_to(w, docs, cuts, MAX_WRITES);
    h.now += w.rng.range(1, 10);
    h
}

impl History {
    /// No write yet over `ranges` ranges, the clock at [`START`].
    fn new(ranges: usize) -> History {
        History { writes: Vec::new(), last: vec![0; ranges], now: START }
    }

    /// Up to `most` writes over `docs` documents cut at `cuts`, each at a later mark of the clock than the one before
    /// and than [`History::now`], which ends at the last one.
    fn writes_up_to(&mut self, w: &mut World, docs: usize, cuts: &[usize], most: u64) {
        if docs == 0 {
            return;
        }
        for _ in 0..w.rng.range(0, most + 1) {
            self.now += w.rng.range(1, 10);
            let doc = w.rng.below(docs);
            let range = range_of(cuts, doc);
            self.last[range] += 1;
            self.writes.push(Write { mark: self.now, range, index: self.last[range], doc });
        }
    }

    /// The mark of entry `index` of `range`'s log; 0 for none (the range before its first write).
    fn mark_of(&self, range: usize, index: u64) -> u64 {
        self.writes
            .iter()
            .find(|write| write.range == range && write.index == index)
            .map_or(0, |write| write.mark)
    }

    /// The closing `range`'s leader sent last: the last index of its log then, and a mark at or above that entry's
    /// and below the next entry's (every write after the closing takes a later mark).
    fn closing(&self, w: &mut World, range: usize) -> (Hlc, u64) {
        let index = w.rng.range(0, self.last[range] + 1);
        let at = self.mark_of(range, index);
        let next =
            if index < self.last[range] { self.mark_of(range, index + 1) } else { self.now + 1 };
        (hlc(at + w.rng.range(0, next - at)), index)
    }

    /// The documents `before` after the writes `seen` keeps, in the order of their marks.
    fn state(&self, before: &[Document], seen: impl Fn(&Write) -> bool) -> Vec<Document> {
        let mut docs = before.to_vec();
        for write in self.writes.iter().filter(|write| seen(write)) {
            docs[write.doc] = raised(&docs[write.doc]);
        }
        docs
    }
}

/// A statement over the documents `before`, cut into ranges at `cuts`, under drawn writes: what its fragments read and
/// what it must see.
pub(crate) fn draw(w: &mut World, before: &[Document], cuts: &[usize]) -> Marked {
    let kind = w.rng.range(0, 4);
    if kind == 3 {
        return after_idle(w, before, cuts);
    }
    let h = history(w, before.len(), cuts);
    match kind {
        0 => closed(w, &h, before),
        1 => replica(w, &h, before),
        _ => linearizable(w, &h, before),
    }
}

/// A leader's view as a statement reads it: the last index of the range's log it applied and its closed mark.
#[derive(Debug, Clone, Copy)]
struct View {
    applied: u64,
    closed: Hlc,
}

/// The leader of a range across a quiet spell: its demand for closed marks (the node's [`ClosedDemand`]), the last
/// index of the log it applied (and answered) and the last view it built.
#[derive(Debug, Default)]
struct Leader {
    demand: ClosedDemand,
    applied: u64,
    view: Option<View>,
}

impl History {
    /// The view `range`'s leader publishes now ([`History::now`], its clock's mark), as the core's `publish_views`
    /// does: asked since the last publication or not (`asked`), its demand says whether it closes the idle range at
    /// the clock; without it neither the last index nor the clock is read; [`view_kept`] says whether it keeps the
    /// last view it built instead.
    fn publish(&self, w: &mut World, range: usize, leader: &mut Leader, asked: bool) -> View {
        let closing = leader.demand.closing(asked, Nanos::from_millis(self.now));
        if view_kept(closing)
            && let Some(kept) = leader.view
        {
            return kept;
        }
        let last_index = if closing { self.last[range] } else { u64::MAX };
        let now = (last_index <= leader.applied).then_some(hlc(self.now));
        let closed = view_closed(
            hlc(self.mark_of(range, leader.applied)),
            (last_index, leader.applied),
            self.closing(w, range),
            now,
        );
        let view = View { applied: leader.applied, closed };
        leader.view = Some(view);
        view
    }

    /// A poll of every leader now: each applies a drawn further part of its log, then publishes its view.
    fn publish_all(&self, w: &mut World, leaders: &mut [Leader], asked: bool) -> Vec<View> {
        let mut views = Vec::with_capacity(leaders.len());
        for (range, leader) in leaders.iter_mut().enumerate() {
            leader.applied = w.rng.range(leader.applied, self.last[range] + 1);
            views.push(self.publish(w, range, leader, asked));
        }
        views
    }

    /// A statement at `now` over the views `views` of leaders that applied (and answered) what `leaders` say: its
    /// mark is [`closed_statement_mark`] of the views, a fragment reads its view when it serves the mark, else the
    /// core; it must see every write at or below its mark and every write a leader answered.
    fn over_views(
        &self,
        before: &[Document],
        views: &[View],
        leaders: &[Leader],
        now: u64,
    ) -> Marked {
        let floor = views.iter().map(|v| v.applied).enumerate();
        let floor =
            floor.map(|(range, index)| hlc(self.mark_of(range, index))).max().unwrap_or(hlc(0));
        let lowest = views.iter().map(|v| v.closed).fold(hlc(now), Hlc::min);
        let mark = closed_statement_mark(hlc(now), hlc(0), Some((floor, lowest)));
        let read = self.state(before, |write| {
            let view = views[write.range];
            hlc(write.mark) <= mark
                && (!view_serves_at(mark, view.closed) || write.index <= view.applied)
        });
        let answered = leaders
            .iter()
            .enumerate()
            .map(|(range, leader)| hlc(self.mark_of(range, leader.applied)))
            .max()
            .unwrap_or(hlc(0));
        let truth = self.state(before, |write| hlc(write.mark) <= mark.max(answered));
        Marked { kind: Kind::AfterIdle, mark: mark.physical, read, truth }
    }
}

/// A statement after a quiet spell longer than the demand's span (MQLR row 4), or the one after it.
fn after_idle(w: &mut World, before: &[Document], cuts: &[usize]) -> Marked {
    let docs = before.len();
    let span = CLOSED_DEMAND_SPAN.0 / 1_000_000;
    let mut h = History::new(cuts.len());
    let mut leaders: Vec<Leader> = cuts.iter().map(|_| Leader::default()).collect();
    // A statement asks before the spell; the next poll closes the idle ranges at the clock.
    h.writes_up_to(w, docs, cuts, MAX_WRITES / 2);
    h.now += w.rng.range(1, 10);
    h.publish_all(w, &mut leaders, true);
    let end = h.now + span + w.rng.range(1, IDLE_EXTRA_MS);
    // The spell: writes, and a poll while the demand still lasts (the last view closed at the clock).
    h.writes_up_to(w, docs, cuts, MAX_WRITES / 2);
    h.now += w.rng.range(1, span / 2);
    h.publish_all(w, &mut leaders, false);
    // More writes; some leaders change (a new one has no demand and no view, and applied what the old one answered).
    h.writes_up_to(w, docs, cuts, MAX_WRITES / 2);
    for leader in &mut leaders {
        if w.rng.chance(LEADER_CHANGE) {
            *leader = Leader { applied: leader.applied, ..Leader::default() };
        }
    }
    // The last poll before the statement, without demand; the statement asks and reads its views.
    h.now = end - 1;
    let views = h.publish_all(w, &mut leaders, false);
    if !w.rng.chance(SECOND_STATEMENT) {
        return h.over_views(before, &views, &leaders, end);
    }
    // Writes in flight, then the poll after the ask closes the idle ranges at the clock again; the next statement.
    h.now = end;
    h.writes_up_to(w, docs, cuts, MAX_WRITES / 4);
    h.now += w.rng.range(1, 10);
    let views = h.publish_all(w, &mut leaders, true);
    let at = h.now + 1;
    h.over_views(before, &views, &leaders, at)
}

/// A statement over the leaders' views (lane H).
fn closed(w: &mut World, h: &History, before: &[Document]) -> Marked {
    let now = hlc(h.now);
    let ranges = h.last.len();
    let mut applied = Vec::with_capacity(ranges);
    let mut closed = Vec::with_capacity(ranges);
    // As the coordinator gathers the views' marks: the highest floor and the lowest closed mark.
    let mut floor = hlc(0);
    let mut lowest = now;
    for range in 0..ranges {
        let index = w.rng.range(0, h.last[range] + 1);
        let applied_mark = hlc(h.mark_of(range, index));
        let last_closed = h.closing(w, range);
        let view = view_closed(applied_mark, (h.last[range], index), last_closed, Some(now));
        floor = floor.max(applied_mark);
        lowest = lowest.min(view);
        applied.push(index);
        closed.push(view);
    }
    let mark = closed_statement_mark(now, hlc(0), Some((floor, lowest)));
    let read = h.state(before, |write| {
        let from_view = view_serves_at(mark, closed[write.range]);
        hlc(write.mark) <= mark && (!from_view || write.index <= applied[write.range])
    });
    // Every write a view answered (all it applied) came before the statement.
    let truth = h.state(before, |write| hlc(write.mark) <= mark.max(floor));
    Marked { kind: Kind::Closed, mark: mark.physical, read, truth }
}

/// A statement on replicas (lanes H and R8).
fn replica(w: &mut World, h: &History, before: &[Document]) -> Marked {
    let ranges = h.last.len();
    let mut closings = Vec::with_capacity(ranges);
    let mut followers = Vec::with_capacity(ranges);
    for range in 0..ranges {
        closings.push(h.closing(w, range));
        let mut applied = Vec::with_capacity(FOLLOWERS);
        for _ in 0..FOLLOWERS {
            applied.push(w.rng.range(0, h.last[range] + 1));
        }
        followers.push(applied);
    }
    // A mark every leader closed: the coordinator's clock less the lag of the closings.
    let closed = closings.iter().map(|(mark, _)| *mark).min().unwrap_or(hlc(0));
    let after = if !h.writes.is_empty() && w.rng.chance(0.6) {
        Some(hlc(h.writes[w.rng.below(h.writes.len())].mark))
    } else {
        None
    };
    let mark = replica_statement_mark(None, after, closed);
    // Each fragment reads the first follower whose closed marks cover the mark (what it applied), else the leader.
    let served: Vec<Option<u64>> = (0..ranges)
        .map(|range| {
            followers[range].iter().copied().find(|&applied| {
                follower_mark(&[Some(closings[range])], applied, Some(mark)).is_some()
            })
        })
        .collect();
    let read = h.state(before, |write| {
        hlc(write.mark) <= mark && served[write.range].is_none_or(|applied| write.index <= applied)
    });
    let must = after.map_or(mark, |after| after.max(mark));
    let truth = h.state(before, |write| hlc(write.mark) <= must);
    Marked { kind: Kind::Replica, mark: mark.physical, read, truth }
}

/// A `linearizable` statement (lane R8).
fn linearizable(w: &mut World, h: &History, before: &[Document]) -> Marked {
    let newest = h.writes.last().map_or(h.now, |write| write.mark);
    let clock = hlc(newest.saturating_sub(w.rng.range(0, COORDINATOR_BEHIND)));
    let mut leaders = Vec::with_capacity(h.last.len());
    for range in 0..h.last.len() {
        let confirmed = h
            .writes
            .iter()
            .filter(|write| write.range == range)
            .map(|write| write.mark)
            .max()
            .unwrap_or(0);
        leaders.push(hlc(confirmed + w.rng.range(0, 5)));
    }
    let mark = linearizable_statement_mark(clock, leaders);
    let read = h.state(before, |write| hlc(write.mark) <= mark);
    // Every write was confirmed before the statement began.
    let truth = h.state(before, |_| true);
    Marked { kind: Kind::Linearizable, mark: mark.physical, read, truth }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::workloads::sql::{documents, ranges};

    #[test]
    fn what_the_fragments_read_is_what_the_statement_must_see_under_every_way_of_taking_its_mark() {
        let mut w = World::new(17, 1, 1, false);
        let mut kinds = [0_u32; 4];
        let mut differs = 0;
        for _ in 0..800 {
            let before = documents(&mut w);
            let cuts = ranges(&mut w, before.len());
            let marked = draw(&mut w, &before, &cuts);
            kinds[marked.kind as usize] += 1;
            assert_eq!(marked.read, marked.truth, "{:?} at {}", marked.kind, marked.mark);
            differs += u32::from(marked.truth != before);
        }
        assert!(kinds.iter().all(|&count| count > 100), "{kinds:?}");
        assert!(differs > 100, "the writes change what the statements see: {differs}");
    }

    #[test]
    fn a_view_that_serves_above_its_closed_mark_misses_a_write_still_in_its_log() {
        // One range: entries 1 and 2, only the first applied, closed at the first's mark.
        let before = vec![Document::new().with("_id", 0i64).with("g", "a").with("n", 1i64)];
        let h = History {
            writes: vec![
                Write { mark: 1_010, range: 0, index: 1, doc: 0 },
                Write { mark: 1_020, range: 0, index: 2, doc: 0 },
            ],
            last: vec![2],
            now: 1_030,
        };
        let closed = view_closed(hlc(1_010), (2, 1), (hlc(1_010), 1), Some(hlc(1_030)));
        assert_eq!(closed, hlc(1_010), "a write in flight keeps the view at what it applied");
        assert!(!view_serves_at(hlc(1_030), closed));
        // What a view that served the clock's mark would give: the applied write only.
        let faulty = h.state(&before, |write| write.index <= 1);
        let truth = h.state(&before, |write| hlc(write.mark) <= hlc(1_030));
        assert_ne!(faulty, truth);
    }

    fn one_doc() -> Vec<Document> {
        vec![Document::new().with("_id", 0i64).with("g", "a").with("n", 1i64)]
    }

    #[test]
    fn after_a_quiet_spell_a_view_closes_at_what_it_applied_and_the_statement_sees_every_answered_write()
     {
        let mut w = World::new(23, 1, 1, false);
        // One range, idle (both entries applied), asked: the poll closes it at the clock.
        let mut h = History {
            writes: vec![
                Write { mark: 1_010, range: 0, index: 1, doc: 0 },
                Write { mark: 1_020, range: 0, index: 2, doc: 0 },
            ],
            last: vec![2],
            now: 1_030,
        };
        let mut leader = Leader { applied: 2, ..Leader::default() };
        let asked = h.publish(&mut w, 0, &mut leader, true);
        assert_eq!(
            asked.closed,
            hlc(1_030),
            "an idle range closes at the clock while a statement asks"
        );
        // A write answered during the spell; the next poll is past the span with no ask.
        h.writes.push(Write { mark: 1_040, range: 0, index: 3, doc: 0 });
        h.last[0] = 3;
        leader.applied = 3;
        h.now = 1_030 + CLOSED_DEMAND_SPAN.0 / 1_000_000 + 1;
        let lazy = h.publish(&mut w, 0, &mut leader, false);
        assert!(lazy.closed >= hlc(1_040), "without demand the view closes at what it applied");
        let marked = h.over_views(&one_doc(), &[lazy], std::slice::from_ref(&leader), h.now + 1);
        assert_eq!(marked.read, marked.truth);
        assert_ne!(marked.truth, one_doc());
        // The statement's ask: the next poll closes the idle range at the clock again.
        let again = h.publish(&mut w, 0, &mut leader, true);
        assert_eq!(again.closed, hlc(h.now));
    }

    #[test]
    fn a_view_that_keeps_its_closed_mark_from_before_the_spell_misses_a_write_answered_during_it() {
        let h = History {
            writes: vec![
                Write { mark: 1_010, range: 0, index: 1, doc: 0 },
                Write { mark: 12_000, range: 0, index: 2, doc: 0 },
            ],
            last: vec![2],
            now: 12_100,
        };
        // What the faulty variant reads: the view built at 1_030 (applied 1, closed at the clock then).
        let kept = View { applied: 1, closed: hlc(1_030) };
        let leader = Leader { applied: 2, ..Leader::default() };
        let marked = h.over_views(&one_doc(), &[kept], &[leader], 12_101);
        assert_eq!(marked.mark, 1_030, "the statement takes the old closed mark as current");
        assert_ne!(marked.read, marked.truth, "and misses the write answered at 12_000");
    }
}
