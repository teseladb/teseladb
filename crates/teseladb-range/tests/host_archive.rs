//! 025 T150 (FR-065, contracts/archive.md, «Orden de las operaciones»): the leader proposes the
//! archive's range commands. A `Freeze` holds the write latch of its span: it is not proposed
//! while a write of the span is being evaluated (the leader answers `Overloaded`, which the
//! caller tries again), and from its proposal to its application the writes of the span wait, so
//! every write evaluated before it is applied before it and every write after it is evaluated
//! against the cut. `Release` and `ClearedIndexes` hold nothing.

mod common;

use common::*;
use teseladb_bson::{Document, Value};
use teseladb_lsm::DOCUMENT_VALUE;
use teseladb_range::archive::{FIRST, frozen_refusal};
use teseladb_range::command::Command;

const FROM: &[u8] = b"\x01c";
const TO: &[u8] = b"\x01p";
const INSIDE: &[u8] = b"\x01d";
const OUTSIDE: &[u8] = b"\x01q";
const CUT: i64 = 1_000;

fn freeze(below: i64) -> Command {
    Command::Freeze { start: FROM.to_vec(), end: TO.to_vec(), field: "t".into(), below }
}

fn archive(c: &mut Cluster, n: NodeId, cmd: Command) -> ReqId {
    let now = c.now;
    let node = c.nodes.get_mut(&n).unwrap();
    node.host.archive(&mut node.core, G, cmd, now)
}

/// Writes the document at its key, or deletes it.
struct Doc(Vec<u8>, Option<Vec<u8>>);

impl Mutation for Doc {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let (puts, deletes) = match &self.1 {
            Some(doc) => {
                let put =
                    Put { key: self.0.clone(), value_type: DOCUMENT_VALUE, value: doc.clone() };
                (vec![put], vec![])
            }
            None => (vec![], vec![self.0.clone()]),
        };
        Ok(Outcome { puts, deletes, change: vec![], result: vec![] })
    }
}

/// A document whose rule field `t` is the date `ms`.
fn dated(ms: i64) -> Vec<u8> {
    Document::new().with("t", Value::DateTime(ms)).to_bytes().unwrap()
}

fn doc(c: &mut Cluster, n: NodeId, value: Option<Vec<u8>>) -> ReqId {
    c.mutate_with(n, &[INSIDE], Box::new(Doc(INSIDE.to_vec(), value)), None)
}

fn frozen(r: Option<Result<Reply, RangeError>>) -> bool {
    matches!(r, Some(Err(RangeError::Mutation(m))) if m == frozen_refusal())
}

/// The answer `n` gave to `id` at once, before any entry moves.
fn at_once(c: &mut Cluster, n: NodeId, id: ReqId) -> Option<Result<Reply, RangeError>> {
    let node = c.nodes.get_mut(&n).unwrap();
    let replies = node.host.take_replies();
    node.replies.extend(replies);
    c.reply(n, id)
}

fn mark(r: Option<Result<Reply, RangeError>>) -> Hlc {
    match r {
        Some(Ok(Reply::Mutated { ts, .. } | Reply::Fenced { ts })) => ts,
        other => panic!("no mark: {other:?}"),
    }
}

#[test]
fn the_leader_proposes_a_freeze_that_every_replica_applies() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let follower = c.others(l)[0];
    let refused = archive(&mut c, follower, freeze(CUT));
    let id = archive(&mut c, l, freeze(CUT));
    c.follow();
    assert!(matches!(c.reply(follower, refused), Some(Err(RangeError::NotLeader { .. }))));
    mark(c.reply(l, id));
    for node in c.nodes.values() {
        let sm = node.core.state_machine(G).unwrap();
        assert_eq!(sm.archive().cut_of(INSIDE), Some(("t", CUT)));
        assert_eq!(sm.archive().cut_of(OUTSIDE), None);
    }
}

#[test]
fn a_freeze_is_not_proposed_while_a_write_of_its_span_is_evaluated() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let write = c.mutate_key(l, INSIDE, 1, MAJORITY);
    let busy = archive(&mut c, l, freeze(CUT));
    assert_eq!(at_once(&mut c, l, busy), Some(Err(RangeError::Overloaded)));
    c.follow();
    let written = mark(c.reply(l, write));
    let id = archive(&mut c, l, freeze(CUT));
    c.follow();
    assert!(mark(c.reply(l, id)) > written);
}

#[test]
fn the_writes_of_the_span_wait_for_a_proposed_freeze_and_others_do_not() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let id = archive(&mut c, l, freeze(CUT));
    let inside = c.mutate_key(l, INSIDE, 1, MAJORITY);
    let outside = c.mutate_key(l, OUTSIDE, 2, MAJORITY);
    c.follow();
    let frozen = mark(c.reply(l, id));
    assert!(mark(c.reply(l, inside)) > frozen, "the write of the span waited for the freeze");
    mark(c.reply(l, outside));
    // The freeze is no longer held: the next write of the span goes as usual.
    let again = c.mutate_key(l, INSIDE, 3, MAJORITY);
    c.follow();
    assert!(mark(c.reply(l, again)) > frozen);
}

#[test]
fn a_new_document_below_the_cut_is_refused_with_illegal_operation() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let id = archive(&mut c, l, freeze(CUT));
    c.follow();
    mark(c.reply(l, id));
    let below = doc(&mut c, l, Some(dated(CUT - 1)));
    c.follow();
    assert!(frozen(c.reply(l, below)), "{:?}", c.reply(l, below));
    let above = doc(&mut c, l, Some(dated(CUT)));
    c.follow();
    mark(c.reply(l, above));
}

#[test]
fn the_leader_refuses_to_change_or_delete_a_document_below_the_cut() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let old = doc(&mut c, l, Some(dated(CUT - 1)));
    c.follow();
    mark(c.reply(l, old));
    let id = archive(&mut c, l, freeze(CUT));
    c.follow();
    mark(c.reply(l, id));
    let moved = doc(&mut c, l, Some(dated(CUT + 1)));
    let deleted = doc(&mut c, l, None);
    c.follow();
    assert!(frozen(c.reply(l, moved)), "{:?}", c.reply(l, moved));
    assert!(frozen(c.reply(l, deleted)), "{:?}", c.reply(l, deleted));
}

#[test]
fn a_delete_asked_while_the_freeze_is_proposed_is_evaluated_against_the_cut() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let old = doc(&mut c, l, Some(dated(CUT - 1)));
    c.follow();
    mark(c.reply(l, old));
    let id = archive(&mut c, l, freeze(CUT));
    let deleted = doc(&mut c, l, None);
    c.follow();
    mark(c.reply(l, id));
    assert!(frozen(c.reply(l, deleted)), "{:?}", c.reply(l, deleted));
}

#[test]
fn a_release_and_its_cleaning_are_proposed_without_holding_the_span() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let id = archive(&mut c, l, freeze(CUT));
    c.follow();
    mark(c.reply(l, id));
    let release = Command::Release {
        start: FROM.to_vec(),
        end: TO.to_vec(),
        from: FROM.to_vec(),
        to: TO.to_vec(),
        low: FIRST,
        high: CUT,
        entry: 7,
        no_indexes: false,
    };
    let write = c.mutate_key(l, INSIDE, 1, MAJORITY);
    let r = archive(&mut c, l, release);
    c.follow();
    mark(c.reply(l, write));
    mark(c.reply(l, r));
    let cleared = Command::ClearedIndexes {
        start: FROM.to_vec(),
        end: TO.to_vec(),
        from: FROM.to_vec(),
        to: TO.to_vec(),
        low: FIRST,
        high: CUT,
    };
    let r = archive(&mut c, l, cleared);
    c.follow();
    mark(c.reply(l, r));
    let sm = c.nodes[&l].core.state_machine(G).unwrap();
    let released = &sm.archive().frozen()[0].released[0];
    assert_eq!((released.entry, released.indexes_cleared), (7, true));
}

/// Reads its two keys and writes a value that is no document at the first one only.
struct FirstOnly(Vec<u8>);

impl Mutation for FirstOnly {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let put = Put { key: self.0.clone(), value_type: 3, value: vec![1] };
        Ok(Outcome { puts: vec![put], deletes: vec![], change: vec![], result: vec![] })
    }
}

/// The cut looks only at the documents a write changes or deletes: one it read and left as it was, and a value that
/// is no document, below the cut as they may be, let the write through.
#[test]
fn a_write_that_leaves_a_document_below_the_cut_as_it_was_goes_through() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let old = doc(&mut c, l, Some(dated(CUT - 1)));
    c.follow();
    mark(c.reply(l, old));
    let id = archive(&mut c, l, freeze(CUT));
    c.follow();
    mark(c.reply(l, id));
    let other = b"\x01e";
    for _ in 0..2 {
        let w = c.mutate_with(l, &[other, INSIDE], Box::new(FirstOnly(other.to_vec())), None);
        c.follow();
        mark(c.reply(l, w));
    }
}

/// Deletes the document at its key when the write sees one; its result says whether it did.
struct DeleteSeen(Vec<u8>);

impl Mutation for DeleteSeen {
    fn eval(&self, current: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let seen = current.first().copied().flatten().is_some();
        let deletes = if seen { vec![self.0.clone()] } else { vec![] };
        Ok(Outcome { puts: vec![], deletes, change: vec![], result: vec![u8::from(seen)] })
    }
}

fn result(r: Option<Result<Reply, RangeError>>) -> Vec<u8> {
    match r {
        Some(Ok(Reply::Mutated { result, .. })) => result,
        other => panic!("no result: {other:?}"),
    }
}

/// `contracts/archive.md`, «Lecturas»: a write that touches a document under the cut fails with
/// 20 while the document is local with its index entries; once its window is released and its
/// entries cleared, the write does not see it, and a new document can take its key.
#[test]
fn a_write_does_not_see_a_released_document_once_its_index_entries_are_cleared() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let old = doc(&mut c, l, Some(dated(CUT - 1)));
    c.follow();
    mark(c.reply(l, old));
    let id = archive(&mut c, l, freeze(CUT));
    c.follow();
    mark(c.reply(l, id));
    let release = Command::Release {
        start: FROM.to_vec(),
        end: TO.to_vec(),
        from: FROM.to_vec(),
        to: TO.to_vec(),
        low: FIRST,
        high: CUT,
        entry: 7,
        no_indexes: false,
    };
    let r = archive(&mut c, l, release);
    c.follow();
    mark(c.reply(l, r));
    let deleted = c.mutate_with(l, &[INSIDE], Box::new(DeleteSeen(INSIDE.to_vec())), None);
    c.follow();
    assert!(frozen(c.reply(l, deleted)), "still local with its index entries");
    let cleared = Command::ClearedIndexes {
        start: FROM.to_vec(),
        end: TO.to_vec(),
        from: FROM.to_vec(),
        to: TO.to_vec(),
        low: FIRST,
        high: CUT,
    };
    let r = archive(&mut c, l, cleared);
    c.follow();
    mark(c.reply(l, r));
    let deleted = c.mutate_with(l, &[INSIDE], Box::new(DeleteSeen(INSIDE.to_vec())), None);
    c.follow();
    assert_eq!(result(c.reply(l, deleted)), vec![0], "the released document is not seen");
    // A new document above the cut takes the key: the released one is not its old version.
    let new = doc(&mut c, l, Some(dated(CUT + 1)));
    c.follow();
    mark(c.reply(l, new));
}

/// The count and the column bounds of the leader's view at its mark, `None` where it gives none.
fn view_figures(c: &Cluster, l: NodeId) -> (Option<u64>, Option<Option<(i64, i64)>>) {
    let view = c.nodes[&l].host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    let span = (START, END);
    let count = view.count_at((1, 1), (span, span), at, || c.now);
    let mut cache = teseladb_lsm::ViewCache::default();
    let bounds = view.bounds_at(&mut cache, span, "t", at, || c.now, |_| false);
    (count, bounds.map(|b| b.dates))
}

/// 025 FR-065: once a window of the range is released, a read after the release hides its local documents, which
/// the counts and the column bounds still hold: the leader's view gives neither, and the caller scans. A frozen
/// window not yet released hides nothing.
#[test]
fn a_view_with_a_released_window_gives_no_count_and_no_bounds() {
    let mut c = Cluster::standard();
    let l = c.elect();
    c.settle();
    for node in c.nodes.values_mut() {
        node.host.set_counted_writes(true);
        node.host.views().ask_closed();
    }
    let old = doc(&mut c, l, Some(dated(CUT - 1)));
    c.follow();
    mark(c.reply(l, old));
    let id = archive(&mut c, l, freeze(CUT));
    c.follow();
    mark(c.reply(l, id));
    c.ticks(20);
    assert_eq!(
        view_figures(&c, l),
        (Some(0), Some(Some((CUT - 1, CUT - 1)))),
        "frozen, none released"
    );
    let release = Command::Release {
        start: FROM.to_vec(),
        end: TO.to_vec(),
        from: FROM.to_vec(),
        to: TO.to_vec(),
        low: FIRST,
        high: CUT,
        entry: 7,
        no_indexes: false,
    };
    let r = archive(&mut c, l, release);
    c.follow();
    mark(c.reply(l, r));
    c.ticks(20);
    assert_eq!(view_figures(&c, l), (None, None), "a window released");
}

#[test]
fn a_command_that_is_not_the_archives_is_refused_and_a_range_not_held_is_out_of_range() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let fence = Command::Fence { start: FROM.to_vec(), end: TO.to_vec(), on: true };
    let r = archive(&mut c, l, fence);
    assert_eq!(at_once(&mut c, l, r), Some(Err(RangeError::Unsatisfiable)));
    // An embedding leader's order goes the same way, answered with its mark once applied.
    let order = Command::EmbedBackfill { index: 70, definition: 1, documents: vec![], last: true };
    let r = archive(&mut c, l, order);
    c.follow();
    mark(c.reply(l, r));
    let now = c.now;
    let node = c.nodes.get_mut(&l).unwrap();
    let r = node.host.archive(&mut node.core, GroupId(99), freeze(CUT), now);
    c.follow();
    assert_eq!(c.reply(l, r), Some(Err(RangeError::OutOfRange)));
}
