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
//!   write it confirmed, and the statement's mark is [`linearizable_statement_mark`].
//!
//! The functions are the node's own, so their faulty variants reach the model. What the fragments read must be the
//! documents the statement must see: every write at or below its mark, and every write it must see whatever its
//! mark (the writes its views answered, the writes the client saw before its `afterClusterTime`, the writes the
//! leaders confirmed before a `linearizable` statement), and no other (`sql_equivalence`).

use teseladb_bson::{Document, Value};
use teseladb_hlc::Hlc;
use teseladb_range::closed_ts::{follower_mark, view_closed, view_serves_at};
use teseladb_sqlexec::statement_mark::{
    closed_statement_mark, linearizable_statement_mark, replica_statement_mark,
};

use crate::world::World;

/// Writes of a turn at most.
const MAX_WRITES: u64 = 12;
/// Followers of each range.
const FOLLOWERS: usize = 2;
/// The clock before the first write of a turn.
const START: u64 = 1_000;
/// How far behind the newest write the coordinator's clock may be under `linearizable`.
const COORDINATOR_BEHIND: u64 = 40;

/// How the statement of a turn took its mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The closed marks of the leaders' views.
    Closed,
    /// A mark the followers serve.
    Replica,
    /// A `linearizable` statement on the leaders.
    Linearizable,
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
    let mut last = vec![0; cuts.len()];
    let mut writes = Vec::new();
    let mut clock = START;
    if docs > 0 {
        for _ in 0..w.rng.range(0, MAX_WRITES + 1) {
            clock += w.rng.range(1, 10);
            let doc = w.rng.below(docs);
            let range = range_of(cuts, doc);
            last[range] += 1;
            writes.push(Write { mark: clock, range, index: last[range], doc });
        }
    }
    History { writes, last, now: clock + w.rng.range(1, 10) }
}

impl History {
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
        for write in self.writes.iter().filter(|write| seen(*write)) {
            docs[write.doc] = raised(&docs[write.doc]);
        }
        docs
    }
}

/// A statement over the documents `before`, cut into ranges at `cuts`, under drawn writes: what its fragments read and
/// what it must see.
pub(crate) fn draw(w: &mut World, before: &[Document], cuts: &[usize]) -> Marked {
    let h = history(w, before.len(), cuts);
    match w.rng.range(0, 3) {
        0 => closed(w, &h, before),
        1 => replica(w, &h, before),
        _ => linearizable(w, &h, before),
    }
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
        let mut kinds = [0_u32; 3];
        let mut differs = 0;
        for _ in 0..600 {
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
}
