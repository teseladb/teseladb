//! The reads a view of a range serves outside the core, and those it sends back to it (005 FR-028, FR-031, 025
//! FR-023): a view that lacks a resolution of intents begun after it, an intent the read meets, a span the range does
//! not hold, a mark past the closed one and an expired view each send the read to the core, whatever kind of read it
//! is. One replica that leads on its own.

mod txn_node;

use std::sync::Arc;

use teseladb_hlc::Hlc;
use teseladb_keys::zone::Zones;
use teseladb_lsm::ViewCache;
use teseladb_range::host::TxnOp;
use teseladb_range::intents::TxnStatus;
use teseladb_range::push::Piece;
use teseladb_range::read::ReadConcern;
use teseladb_range::view::{FastRead, FastWrite, MATCH_BATCH, Newest, NoChange, Part, RangeView};
use teseladb_types::Nanos;
use txn_node::*;

const LATE: Nanos = Nanos::from_secs(60);

fn every(docs: &[&[u8]]) -> u64 {
    u64::MAX >> (64 - docs.len())
}

fn any_block(_: &dyn Zones) -> bool {
    true
}

fn no_columns() -> Arc<[String]> {
    Arc::from(Vec::<String>::new())
}

/// The count of a collection the view gives for the whole range at `at`, at monotonic time `now`.
fn count(view: &RangeView, at: Hlc, now: Nanos) -> Option<u64> {
    view.count_at((1, 1), ((START, END), (START, END)), at, || now)
}

/// Each kind of read of `span` at `at` through `view`, at monotonic time `now`: whether each was served.
fn served(view: &RangeView, span: (&[u8], &[u8]), at: Hlc, now: Nanos) -> [bool; 6] {
    let mut cache = ViewCache::default();
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let local = ReadConcern::Local;
    let begun = view.begin();
    let keep = (every, &any_block as &dyn Fn(&dyn Zones) -> bool);
    [
        view.scan_at_pausing(&mut cache, span, part, at, || now, local, |_| false, || {}).is_some(),
        view.scan_matching_at(&mut cache, span, (10, 64), at, || now, local, |_| false, keep)
            .is_some(),
        view.scan_pieces_at(
            &mut cache,
            span,
            (10, 64),
            at,
            || now,
            local,
            |_| false,
            keep,
            no_columns(),
        )
        .is_some(),
        view.scan_pieces_begun(
            &mut cache,
            span,
            (10, 64, &begun),
            || now,
            local,
            |_| false,
            keep,
            no_columns(),
        )
        .is_some(),
        view.bounds_at(&mut cache, span, "f", at, || now, |_| false).is_some(),
        view.visible_at(&mut cache, span, ("d", &[]), None, at, || now, |_| false).is_some(),
    ]
}

/// FR-031: a view published before a resolution of intents began reads below the commit without the intent: once
/// the resolution starts, it serves no read of any kind and gives no marks for a statement.
#[test]
fn a_view_that_lacks_a_resolution_serves_no_read_of_any_kind() {
    let mut n = Node::new();
    n.host.set_counted_writes(true);
    n.write(A, b"v1");
    // A view without intents counts; the resolution of intents written after it was published takes that away.
    let clean = n.host.views().get(G).expect("the view of a range this node leads");
    let clean_mark = clean.applied_mark();
    assert_eq!(count(&clean, clean_mark, n.now), Some(0), "it counts before the resolution");
    let at = intents_mark(n.txn(intents(T1, far(), &[(B, put(b"x"))])));
    let before = n.host.views().get(G).expect("the view of a range this node leads");
    let then = n.now;
    let mark = before.applied_mark();
    assert!(
        before.statement_marks(|| then).is_some(),
        "it serves a statement before the resolution"
    );
    let commit = Hlc { physical: at.physical, logical: at.logical + 1 };
    let keys = vec![B.to_vec()];
    intents_mark(n.txn(TxnOp::ResolveIntents {
        txn: T1,
        status: TxnStatus::Committed,
        commit_ts: commit,
        keys,
    }));
    assert_eq!(before.statement_marks(|| then), None);
    assert_eq!(served(&before, (A, END), mark, then), [false; 6]);
    assert_eq!(count(&clean, clean_mark, then), None, "a resolution begun after it");
}

/// An intent the view holds sends each scan that meets it to the core, and no mutation is answered on its key.
#[test]
fn an_intent_sends_every_scan_that_meets_it_to_the_core() {
    let mut n = Node::new();
    n.write(A, b"v1");
    intents_mark(n.txn(intents(T1, far(), &[(B, put(b"x"))])));
    n.settle();
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    assert_eq!(served(&view, (A, END), at, n.now), [false; 6]);
    // From the intent's key on, the bounds and the visible documents meet it first.
    assert_eq!(served(&view, (B, END), at, n.now), [false; 6]);
    // Before the intent's key the same view serves them all but the bounds, which the test's values lack.
    let below = served(&view, (A, B), at, n.now);
    assert_eq!(below[..4], [true; 4], "{below:?}");
    let mut cache = ViewCache::default();
    let read = view.read(&mut cache, B, n.wall(), || n.now, ReadConcern::Local);
    assert!(matches!(read, FastRead::Core), "{read:?}");
    let keys = vec![B.to_vec()];
    let w = NoChange {
        mutation: &Set(B.to_vec(), b"x".to_vec()),
        keys: &keys,
        dedup: None,
        wc: MAJORITY,
        deadline: None,
        absent_only: false,
    };
    let answer = view.no_change(&mut cache, &w, n.wall(), || n.now);
    assert!(matches!(answer, FastWrite::Core), "{answer:?}");
}

/// FR-013: below the GC threshold the versions a read needs may be gone: every read of a view whose threshold is above
/// its mark goes to the core.
#[test]
fn a_view_below_its_gc_threshold_serves_no_read() {
    let mut n = Node::new();
    n.host.set_counted_writes(true);
    n.write(A, b"v1");
    let first = n.host.views().get(G).expect("the view");
    let applied = first.applied_mark();
    assert_eq!(count(&first, applied, n.now), Some(0), "it counts above its threshold");
    let threshold = Hlc { physical: applied.physical + 3_600_000, logical: 0 };
    let cmd = teseladb_range::command::Command::SetGcThreshold { ts: threshold };
    let now = n.now;
    n.core.propose(G, &cmd.encode(), now).expect("proposed");
    n.settle();
    // The host hands the threshold on as it follows the state machines; a later write publishes a view with it.
    assert!(n.host.follow_state(&n.core), "a threshold to hand on");
    n.write(B, b"v2");
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    assert!(at < threshold, "{at:?} below {threshold:?}");
    assert_eq!(view.statement_marks(|| n.now).map(|(floor, _)| floor), Some(threshold));
    assert_eq!(served(&view, (A, END), at, n.now), [false; 6]);
    assert_eq!(count(&view, at, n.now), None);
    let mut cache = ViewCache::default();
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let scan = view.scan(&mut cache, (A, END), part, || n.now, ReadConcern::Local, |_| false);
    assert!(scan.is_none(), "the view's own mark is below the threshold");
    let read = view.read(&mut cache, A, n.wall(), || n.now, ReadConcern::Local);
    assert!(matches!(read, FastRead::Core), "the clock's mark is below the threshold: {read:?}");
}

/// 010 FR-028: a scan of pieces hands its filter the documents a batch at a time: more documents than a batch come
/// whole, in key order, and the scan stops at the documents it was to examine.
#[test]
fn a_scan_of_pieces_hands_its_filter_batches_and_stops_at_its_documents() {
    let mut n = Node::new();
    let docs = MATCH_BATCH + 6;
    let keys: Vec<Vec<u8>> = (0..docs).map(|k| format!("\x01k{k:03}").into_bytes()).collect();
    for k in &keys {
        n.write(k, b"v");
    }
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let mut cache = ViewCache::default();
    let keep = (every, &any_block as &dyn Fn(&dyn Zones) -> bool);
    let rows = |p: &teseladb_range::view::Pieces| -> Vec<Vec<u8>> {
        p.pieces
            .iter()
            .map(|p| match p {
                Piece::Row((k, _)) => k.clone(),
                other => panic!("no columns in memory: {other:?}"),
            })
            .collect()
    };
    let at = view.applied_mark();
    let local = ReadConcern::Local;
    let all = view
        .scan_pieces_at(
            &mut cache,
            (A, END),
            (docs + 10, 64),
            at,
            || n.now,
            local,
            |_| false,
            keep,
            no_columns(),
        )
        .expect("served outside");
    assert_eq!((rows(&all), all.examined, all.next), (keys.clone(), docs, None));
    let part = view
        .scan_pieces_at(
            &mut cache,
            (A, END),
            (docs - 1, 64),
            at,
            || n.now,
            local,
            |_| false,
            keep,
            no_columns(),
        )
        .expect("served outside");
    assert_eq!(rows(&part), keys[..docs - 1].to_vec());
    assert_eq!(part.next, Some([keys[docs - 2].as_slice(), &[0]].concat()));
}

/// A span the range does not hold, a mark past the closed one and an expired view go to the core; so do a point
/// read of a key before the range and a scan whose span ends before it starts.
#[test]
fn a_read_the_view_cannot_serve_goes_to_the_core() {
    let mut n = Node::new();
    n.write(A, b"v1");
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    assert_eq!(served(&view, (A, END), at, n.now)[..4], [true; 4]);
    let mut past = view.closed_mark();
    past.logical += 1;
    // Every kind serves the span it holds at the view's mark; none past the closed mark or once expired.
    assert_eq!(served(&view, (A, END), past, n.now)[..3], [false; 3]);
    assert!(!served(&view, (A, END), past, n.now)[4..].iter().any(|s| *s));
    assert_eq!(served(&view, (A, END), at, n.now + LATE), [false; 6]);
    assert_eq!(view.statement_marks(|| n.now + LATE), None, "an expired view gives no marks");
    // Spans that end before they start, or past the range.
    assert_eq!(served(&view, (B, A), at, n.now), [false; 6]);
    assert_eq!(served(&view, (A, b"\x04"), at, n.now), [false; 6]);
    assert_eq!(served(&view, (b"\x00", A), at, n.now), [false; 6]);
    assert!(matches!(view.newest(&mut ViewCache::default(), &[b"\x00".to_vec()]), Newest::No));
    let mut cache = ViewCache::default();
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let empty = view.scan_at_pausing(
        &mut cache,
        (A, END),
        Part { docs: 0, ..part },
        at,
        || n.now,
        ReadConcern::Local,
        |_| false,
        || {},
    );
    assert!(empty.is_none(), "no document to give");
    let read = view.read(&mut cache, b"\x00", n.wall(), || n.now, ReadConcern::Local);
    assert!(matches!(read, FastRead::Core), "a key before the range");
}

/// 005 FR-003: a clock whose marks reach the bound written in `node.meta` gives no mark until a new bound is on
/// disk, so a read outside the core that would take one at a later wall clock goes to the core.
#[test]
fn a_read_whose_mark_the_clock_refuses_at_its_bound_goes_to_the_core() {
    let bound = WALL + 60_000;
    let clock = teseladb_multiraft::NodeClock::with_bound(teseladb_types::NodeId(1), bound);
    let mut n = Node::with_clock(clock.clone());
    n.write(A, b"v1");
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let mut cache = ViewCache::default();
    let read = view.read(&mut cache, A, n.wall(), || n.now, ReadConcern::Local);
    assert!(
        matches!(&read, FastRead::Found { value: Some((_, v)), .. } if v == b"v1"),
        "below the bound the view serves it: {read:?}"
    );
    let refused = clock.0.refused_at_bound();
    let read = view.read(&mut cache, A, bound + 1, || n.now, ReadConcern::Local);
    assert!(matches!(read, FastRead::Core), "past the bound: {read:?}");
    assert_eq!(clock.0.refused_at_bound(), refused + 1);
}

/// Writes a value of type `.1` at key `.0`.
struct Typed(Vec<u8>, u8, Vec<u8>);

impl teseladb_range::host::Mutation for Typed {
    fn eval(
        &self,
        _: &[Option<(u8, &[u8])>],
        _: Hlc,
    ) -> Result<teseladb_range::mutate::Outcome, teseladb_range::host::MutationError> {
        let put = teseladb_range::command::Put {
            key: self.0.clone(),
            value_type: self.1,
            value: self.2.clone(),
        };
        Ok(teseladb_range::mutate::Outcome {
            puts: vec![put],
            deletes: vec![],
            change: vec![],
            result: vec![],
        })
    }
}

/// A version that only serves the history is no document: the scans, the bounds and the visible documents of a view
/// pass over it.
#[test]
fn a_version_that_only_serves_the_history_is_no_document_of_any_read() {
    let mut n = Node::new();
    let doc = teseladb_bson::Document::new().with("f", 3i64).to_bytes().unwrap();
    n.write(A, &doc);
    let (now, wall) = (n.now, n.wall());
    let m = Box::new(Typed(B.to_vec(), teseladb_lsm::HISTORY_VALUE, doc.clone()));
    let w = teseladb_range::host::WriteReq {
        g: G,
        keys: vec![B.to_vec()],
        m,
        dedup: None,
        wc: MAJORITY,
    };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    assert!(n.answer(id).is_ok());
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    let mut cache = ViewCache::default();
    let keep = (every, &any_block as &dyn Fn(&dyn Zones) -> bool);
    let local = ReadConcern::Local;
    let span = (A, END);
    let matched = view
        .scan_matching_at(&mut cache, span, (10, 64), at, || n.now, local, |_| false, keep)
        .expect("served outside");
    assert_eq!((matched.rows.len(), matched.examined), (1, 1));
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let scanned = view
        .scan_at_pausing(&mut cache, span, part, at, || n.now, local, |_| false, || {})
        .expect("served outside");
    assert_eq!(scanned.rows.len(), 1, "only the document");
    let pieces = view
        .scan_pieces_at(
            &mut cache,
            span,
            (10, 64),
            at,
            || n.now,
            local,
            |_| false,
            keep,
            no_columns(),
        )
        .expect("served outside");
    assert_eq!((pieces.pieces.len(), pieces.examined), (1, 1));
    let bounds = view.bounds_at(&mut cache, span, "f", at, || n.now, |_| false).expect("bounds");
    assert_eq!(bounds.ints, Some((3, 3)));
    let visible = view
        .visible_at(&mut cache, span, ("d", &[]), None, at, || n.now, |_| false)
        .expect("visible");
    assert_eq!(visible.docs, 1);
}

/// A value of another type than a document's is no document for the bounds or the count of visible documents, and a
/// scan in key order gives it as it is.
#[test]
fn a_value_that_is_no_document_counts_in_no_bound_and_no_visible_document() {
    let mut n = Node::new();
    let doc = teseladb_bson::Document::new().with("f", 3i64).to_bytes().unwrap();
    n.write(A, &doc);
    let (now, wall) = (n.now, n.wall());
    let other = teseladb_bson::Document::new().with("f", 9i64).to_bytes().unwrap();
    let m = Box::new(Typed(B.to_vec(), 3, other.clone()));
    let w = teseladb_range::host::WriteReq {
        g: G,
        keys: vec![B.to_vec()],
        m,
        dedup: None,
        wc: MAJORITY,
    };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    assert!(n.answer(id).is_ok());
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    let mut cache = ViewCache::default();
    let span = (A, END);
    let bounds = view.bounds_at(&mut cache, span, "f", at, || n.now, |_| false).expect("bounds");
    assert_eq!(bounds.ints, Some((3, 3)), "the value of type 3 is no document");
    let visible = view
        .visible_at(&mut cache, span, ("d", &[]), None, at, || n.now, |_| false)
        .expect("visible");
    assert_eq!(visible.docs, 1);
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let scanned = view
        .scan_at_pausing(&mut cache, span, part, at, || n.now, ReadConcern::Local, |_| false, || {})
        .expect("served outside");
    assert_eq!(scanned.rows[1], (B.to_vec(), (3, other)));
}

/// A stored value without its type byte, written to the LSM beside the range's own entries, is no document: no scan,
/// bound or count of visible documents of a view examines it, as none does a version that only serves the history. A
/// span without documents gives empty reads.
#[test]
fn a_stored_value_without_a_type_is_no_document_of_any_read() {
    let mut n = Node::new();
    let doc = teseladb_bson::Document::new().with("f", 3i64).to_bytes().unwrap();
    n.write(A, &doc);
    let history = [&[teseladb_lsm::HISTORY_VALUE][..], &doc].concat();
    let raw = [(b"\x01c".as_slice(), &b""[..]), (b"\x01d".as_slice(), history.as_slice())];
    let writes: Vec<teseladb_lsm::EntryWrite<'_>> = raw
        .iter()
        .map(|(key, value)| teseladb_lsm::EntryWrite { key, kind: teseladb_lsm::Kind::Put, value })
        .collect();
    let lsm = n.host.lsm().clone();
    lsm.borrow_mut()
        .write_entry(teseladb_types::GroupId(1000), 1, Hlc { physical: 1, logical: 0 }, &writes)
        .unwrap();
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    let mut cache = ViewCache::default();
    let keep = (every, &any_block as &dyn Fn(&dyn Zones) -> bool);
    let local = ReadConcern::Local;
    let span = (A, END);
    let matched = view
        .scan_matching_at(&mut cache, span, (10, 64), at, || n.now, local, |_| false, keep)
        .expect("served outside");
    assert_eq!((matched.rows.len(), matched.examined), (1, 1));
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let scanned = view
        .scan_at_pausing(&mut cache, span, part, at, || n.now, local, |_| false, || {})
        .expect("served outside");
    assert_eq!(scanned.rows.len(), 1, "only the document");
    let pieces = view
        .scan_pieces_at(
            &mut cache,
            span,
            (10, 64),
            at,
            || n.now,
            local,
            |_| false,
            keep,
            no_columns(),
        )
        .expect("served outside");
    assert_eq!((pieces.pieces.len(), pieces.examined), (1, 1));
    let bounds = view.bounds_at(&mut cache, span, "f", at, || n.now, |_| false).expect("bounds");
    assert_eq!(bounds.ints, Some((3, 3)));
    let visible = view
        .visible_at(&mut cache, span, ("d", &[]), None, at, || n.now, |_| false)
        .expect("visible");
    assert_eq!(visible.docs, 1);
    // A span past the documents.
    let empty = (b"\x01e".as_slice(), END);
    let matched = view
        .scan_matching_at(&mut cache, empty, (10, 64), at, || n.now, local, |_| false, keep)
        .expect("served outside");
    assert_eq!((matched.rows.len(), matched.examined, matched.next), (0, 0, None));
    let pieces = view
        .scan_pieces_at(
            &mut cache,
            empty,
            (10, 64),
            at,
            || n.now,
            local,
            |_| false,
            keep,
            no_columns(),
        )
        .expect("served outside");
    assert_eq!((pieces.pieces.len(), pieces.examined), (0, 0));
}

/// 012 FR-039, 025 FR-045: the cuts and bytes of a span come from the view's LSM only for a span the range holds;
/// the view names its range and term, and carries no cold tier and no multikey mark it lacks.
#[test]
fn the_cuts_and_bytes_of_a_span_the_range_does_not_hold_are_none() {
    let mut n = Node::new();
    for k in 0..20u8 {
        n.write(&[1, b'k', k], b"v");
    }
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    assert!(view.cuts(b"\x00", END, 4).is_empty() && view.cuts_at_most(b"\x00", END, 4).is_empty());
    assert_eq!(view.bytes_over(b"\x00", END), 0);
    // In memory only: no blocks to cut or to count yet.
    assert!(view.cuts(A, END, 4).is_empty());
    assert_eq!(view.bytes_over(A, END), 0);
    assert!(view.cuts_at_most(A, END, 4).is_empty());
    assert!(view.archive().is_none());
    assert_eq!(view.multikey_noted(), Some(0));
    assert!(format!("{view:?}").starts_with("RangeView"));
}
