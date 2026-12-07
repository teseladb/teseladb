//! The live documents of each collection (007 FR-039, H-004): with every node reading the
//! format, a leader's write says how many documents of each collection it adds or removes, and
//! every replica keeps the same exact counts; without it, the counts are estimated.

mod common;

use common::*;

const COLL: (u32, u32) = (0x6100_0000, 4);

/// A document of collection [`COLL`] whose key falls inside the test range.
fn doc(pk: &[u8]) -> Vec<u8> {
    teseladb_keys::space::KeyBuilder::document_of_pk(COLL.0, COLL.1, pk).as_bytes().to_vec()
}

fn write(c: &mut Cluster, n: NodeId, key: &[u8], v: u8) {
    c.mutate_with(n, &[key], Box::new(SetKey(key.to_vec(), v)), None);
    c.settle();
}

fn counts(c: &Cluster, n: NodeId) -> Option<BTreeMap<(u32, u32), u64>> {
    c.nodes[&n].core.state_machine(G).and_then(RangeSm::doc_counts).cloned()
}

#[test]
fn every_replica_counts_the_leaders_counted_writes_alike() {
    let mut c = Cluster::standard();
    let l = c.elect();
    c.settle();
    for node in c.nodes.values_mut() {
        node.host.set_counted_writes(true);
    }
    let (a, b) = (doc(b"a"), doc(b"b"));
    write(&mut c, l, &a, 1);
    write(&mut c, l, &b, 1);
    // A replacement of `a` adds no document.
    write(&mut c, l, &a, 2);
    let want = Some(BTreeMap::from([(COLL, 2)]));
    for n in c.nodes.keys().copied().collect::<Vec<_>>() {
        assert_eq!(counts(&c, n), want, "node {n:?}");
    }
}

#[test]
fn without_every_node_reading_them_the_counts_are_estimated() {
    let mut c = Cluster::standard();
    let l = c.elect();
    c.settle();
    write(&mut c, l, &doc(b"a"), 1);
    for n in c.nodes.keys().copied().collect::<Vec<_>>() {
        assert_eq!(counts(&c, n), None, "node {n:?}");
    }
}

#[test]
fn the_leader_recounts_estimated_counts_and_every_replica_takes_them() {
    let mut c = Cluster::standard();
    let l = c.elect();
    c.settle();
    // Written before every node read the counted format: estimated.
    write(&mut c, l, &doc(b"a"), 1);
    write(&mut c, l, &doc(b"b"), 1);
    for node in c.nodes.values_mut() {
        node.host.set_counted_writes(true);
    }
    // The leader counts within a second and proposes the counts.
    c.ticks(150);
    c.settle();
    let nodes: Vec<NodeId> = c.nodes.keys().copied().collect();
    for n in &nodes {
        assert_eq!(counts(&c, *n), Some(BTreeMap::from([(COLL, 2)])), "node {n:?}");
    }
    // Counted writes go on from the recount.
    write(&mut c, l, &doc(b"c"), 1);
    for n in &nodes {
        assert_eq!(counts(&c, *n), Some(BTreeMap::from([(COLL, 3)])), "node {n:?}");
    }
}

/// A recount passes a bounded number of versions a step (007 FR-039, H-060 of the native
/// tests): its leader takes one at each poll and serves its requests in between. Walking the
/// range in one step held the core for up to 31 ms.
#[test]
fn a_recount_passes_its_range_a_step_at_a_time() {
    use teseladb_range::doc_count::{DocScan, RECOUNT_STEP, Recount};
    let mut c = Cluster::single();
    let l = c.elect();
    c.settle();
    let docs = RECOUNT_STEP + RECOUNT_STEP / 2;
    for i in 0..docs {
        write(&mut c, l, &doc(format!("{i:05}").as_bytes()), 1);
    }
    let lsm = c.nodes[&l].host.lsm().clone();
    let mut scan = DocScan::new(&lsm, START, END);
    assert_eq!(scan.step(&lsm), None, "more versions than a step passes");
    let Some(Recount::Counted(counted, sizes)) = scan.step(&lsm) else {
        panic!("the next step ends it")
    };
    assert_eq!(counted, BTreeMap::from([(COLL, docs as u64)]));
    // Each document's value (one byte here) and key are counted in their bytes.
    let key = u64::try_from(doc(b"00000").len()).unwrap();
    assert_eq!(sizes[&COLL], (docs as u64, key * docs as u64));
}

fn counts_of(c: &Cluster, n: NodeId, g: GroupId) -> Option<BTreeMap<(u32, u32), u64>> {
    c.nodes[&n].core.state_machine(g).and_then(RangeSm::doc_counts).cloned()
}

/// A split leaves the counts of both halves estimated (each one's documents were counted by no
/// entry of its own) and their leaders recount them (H-004 of the native tests: after a split
/// every count read the documents).
#[test]
fn after_a_split_each_half_recounts_its_documents() {
    const NEW: GroupId = GroupId(9);
    let mut c = Cluster::standard();
    let l = c.elect();
    c.settle();
    for node in c.nodes.values_mut() {
        node.host.set_counted_writes(true);
    }
    let keys: Vec<Vec<u8>> = [&b"a"[..], b"b", b"x", b"y", b"z"].iter().map(|pk| doc(pk)).collect();
    for k in &keys {
        write(&mut c, l, k, 1);
    }
    // The documents go by the hash of their key: the cut splits them by that order.
    let at = doc(b"m");
    let left = u64::try_from(keys.iter().filter(|k| **k < at).count()).unwrap();
    let right = u64::try_from(keys.len()).unwrap() - left;
    assert!(left > 0 && right > 0, "documents on both sides of the cut");
    assert!(c.nodes.get_mut(&l).unwrap().host.split(G, &at, NEW));
    c.follow();
    c.nodes.get_mut(&l).unwrap().host.take_splits();
    let at_index = c.nodes[&l].core.status(G).unwrap().applied;
    let voters: Vec<NodeId> = c.nodes.keys().copied().collect();
    for node in c.nodes.values_mut() {
        let lsm = node.host.lsm().clone();
        let sm = RangeSm::open(NEW, at.clone(), END.to_vec(), lsm, &mut node.disk).unwrap();
        let desc = GroupDesc { group: NEW, voters: voters.clone(), learners: vec![] };
        node.core.create_group(desc, sm).unwrap();
        node.host.add_born_range(NEW, at.clone(), END.to_vec(), G, at_index);
    }
    // Both leaders recount within a second or two.
    for _ in 0..400 {
        c.ticks_following(1);
    }
    c.settle();
    for n in voters {
        assert_eq!(counts_of(&c, n, G), Some(BTreeMap::from([(COLL, left)])), "left, {n:?}");
        assert_eq!(counts_of(&c, n, NEW), Some(BTreeMap::from([(COLL, right)])), "right, {n:?}");
    }
    // The left half's view counts from a key it holds and says where its range ends; asked
    // from a key past the cut, as a reader whose routes are older than the split asks, it gives
    // no count: the documents past the cut are not its own to count.
    let count = |c: &Cluster, from: &[u8]| {
        let view = c.nodes[&l].host.views().get(G)?;
        view.count(COLL, from, (c.wall_of(l), || c.now), ReadConcern::Local)
            .map(|(n, end)| (n, end.to_vec()))
    };
    c.ticks(20);
    let in_left = keys.iter().find(|k| **k < at).expect("a document before the cut");
    let in_right = keys.iter().find(|k| **k >= at).expect("a document past the cut");
    assert_eq!(count(&c, in_left), Some((left, at.clone())));
    assert_eq!(count(&c, &at), None, "the left half counted the keys of the right one");
    assert_eq!(count(&c, in_right), None, "the left half counted the keys of the right one");
}

/// The count of a collection read from the view the leader published, without its core (H-004
/// of the native tests, 005 FR-028): exact counts only, and none while a write holds a latch.
#[test]
fn the_leaders_view_gives_the_exact_count_of_a_collection() {
    let mut c = Cluster::standard();
    let l = c.elect();
    c.settle();
    for node in c.nodes.values_mut() {
        node.host.set_counted_writes(true);
        // The writes carry their bytes too (007 FR-039): the count of documents is the same.
        node.host.set_sized_counts(true);
    }
    for pk in [&b"a"[..], b"b", b"c"] {
        write(&mut c, l, &doc(pk), 1);
    }
    let count = |c: &Cluster, coll: (u32, u32)| {
        let view = c.nodes[&l].host.views().get(G)?;
        let from = teseladb_keys::space::KeyBuilder::document_of_pk(coll.0, coll.1, b"");
        view.count(coll, from.as_bytes(), (c.wall_of(l), || c.now), ReadConcern::Local)
            .map(|(n, _)| n)
    };
    // The leader publishes its view once its lease can serve reads.
    c.ticks(20);
    assert_eq!(count(&c, COLL), Some(3));
    assert_eq!(count(&c, (COLL.0, COLL.1 + 1)), Some(0), "a collection without documents here");
    // A linearizable read, and a key before the range's start, go to the core.
    let view = c.nodes[&l].host.views().get(G).expect("the view");
    let from = teseladb_keys::space::KeyBuilder::document_of_pk(COLL.0, COLL.1, b"");
    let linear =
        view.count(COLL, from.as_bytes(), (c.wall_of(l), || c.now), ReadConcern::Linearizable);
    assert_eq!(linear, None);
    assert_eq!(view.count(COLL, b"\x00", (c.wall_of(l), || c.now), ReadConcern::Local), None);
    // A write in flight holds its latch: the count goes to the core.
    c.mutate_with(l, &[&doc(b"d")], Box::new(SetKey(doc(b"d"), 1)), None);
    assert_eq!(count(&c, COLL), None);
    c.settle();
    assert_eq!(count(&c, COLL), Some(4));
    // Estimated counts are not given.
    for node in c.nodes.values_mut() {
        node.host.set_counted_writes(false);
    }
    write(&mut c, l, &doc(b"e"), 1);
    assert_eq!(count(&c, COLL), None);
}

/// The keys of the documents of [`COLL`].
fn docs_span() -> (Vec<u8>, Vec<u8>) {
    use teseladb_keys::space::{DOCUMENTS, KeyBuilder};
    (
        KeyBuilder::index_prefix(COLL.0, COLL.1, DOCUMENTS).as_bytes().to_vec(),
        KeyBuilder::index_prefix(COLL.0, COLL.1, DOCUMENTS + 1).as_bytes().to_vec(),
    )
}

/// The oracle: the documents of `span` a SQL statement's scan at `at` reads through `view`.
fn scanned_at(
    view: &teseladb_range::view::RangeView,
    span: (&[u8], &[u8]),
    at: Hlc,
    now: Nanos,
) -> Option<u64> {
    let mut cache = teseladb_lsm::ViewCache::default();
    let part = teseladb_range::view::Part { docs: 10_000, backward: false, blocks: 64 };
    let read = view.scan_at_pausing(
        &mut cache,
        span,
        part,
        at,
        || now,
        ReadConcern::Local,
        |_| false,
        || {},
    )?;
    let docs = read.rows.iter().filter(|(_, (t, _))| *t == teseladb_lsm::DOCUMENT_VALUE).count();
    Some(u64::try_from(docs).unwrap())
}

/// A leader whose writes carry their counts, with `pks` written.
fn counted(pks: &[&[u8]]) -> (Cluster, NodeId) {
    let mut c = Cluster::standard();
    let l = c.elect();
    c.settle();
    for node in c.nodes.values_mut() {
        node.host.set_counted_writes(true);
        // A statement reads these views: they close idle ranges at the clock (025 FR-023).
        node.host.views().ask_closed();
    }
    for pk in pks {
        write(&mut c, l, &doc(pk), 1);
    }
    // The leader publishes its view once its lease can serve reads.
    c.ticks(20);
    (c, l)
}

/// The count of a range at a SQL statement's mark is the number of documents a scan of the range at that mark reads
/// (025, the original's `AggregateStatistics`): from the mark of the last entry the view applied up to its closed mark.
#[test]
fn the_count_of_a_range_at_a_statement_mark_is_what_a_scan_at_that_mark_reads() {
    let (c, l) = counted(&[b"a", b"b", b"c"]);
    let view = c.nodes[&l].host.views().get(G).expect("the view");
    let (start, end) = docs_span();
    let span = (start.as_slice(), end.as_slice());
    let (applied, closed) = (view.applied_mark(), view.closed_mark());
    let mut between = applied;
    between.logical += 1;
    for at in [applied, between, closed] {
        let counted = view.count_at(COLL, (span, span), at, || c.now);
        assert_eq!(counted, Some(3), "{at:?}");
        assert_eq!(counted, scanned_at(&view, span, at, c.now), "the scan at {at:?}");
    }
    // A span wider than the collection's documents counts the same ones.
    let wide: (&[u8], &[u8]) = (START, END);
    assert_eq!(view.count_at(COLL, (wide, span), applied, || c.now), Some(3));
    // A collection without documents in the range counts none, as a scan of its keys reads none.
    let other = (COLL.0, COLL.1 + 1);
    let (o_start, o_end) = (
        teseladb_keys::space::KeyBuilder::index_prefix(other.0, other.1, 0).as_bytes().to_vec(),
        teseladb_keys::space::KeyBuilder::index_prefix(other.0, other.1, 1).as_bytes().to_vec(),
    );
    let o_span = (o_start.as_slice(), o_end.as_slice());
    assert_eq!(view.count_at(other, (o_span, o_span), applied, || c.now), Some(0));
    assert_eq!(scanned_at(&view, o_span, applied, c.now), Some(0));
}

/// A mark the view cannot give the counts of goes to the scan: above its closed mark (writes may be in flight at or
/// below it), below what it applied (the counts hold writes above the mark), from a view of before later writes, a
/// span that holds only part of the collection's documents in the range, or estimated counts.
#[test]
fn a_range_gives_no_count_at_a_mark_its_view_does_not_hold_exactly() {
    let (mut c, l) = counted(&[b"a", b"b"]);
    let old = c.nodes[&l].host.views().get(G).expect("the view");
    let first = old.applied_mark();
    let (start, end) = docs_span();
    let span = (start.as_slice(), end.as_slice());
    write(&mut c, l, &doc(b"c"), 1);
    c.ticks(20);
    let view = c.nodes[&l].host.views().get(G).expect("the view");
    let applied = view.applied_mark();
    assert!(first < applied);
    let mut past = view.closed_mark();
    past.logical += 1;
    assert_eq!(view.count_at(COLL, (span, span), past, || c.now), None, "above the closed mark");
    assert_eq!(view.count_at(COLL, (span, span), first, || c.now), None, "below what it applied");
    // The scan serves the earlier mark with the documents of then: the counts are not those.
    assert_eq!(scanned_at(&view, span, first, c.now), Some(2));
    assert_eq!(old.count_at(COLL, (span, span), applied, || c.now), None, "a view of before");
    // Half of the collection's documents in the range.
    let half = doc(b"m");
    let part = (start.as_slice(), half.as_slice());
    assert_eq!(view.count_at(COLL, (part, span), applied, || c.now), None, "a part of them");
    // A view past the time it holds until.
    let late = c.now + Nanos::from_secs(60);
    assert_eq!(view.count_at(COLL, (span, span), applied, || late), None, "an expired view");
    // Estimated counts.
    for node in c.nodes.values_mut() {
        node.host.set_counted_writes(false);
    }
    write(&mut c, l, &doc(b"d"), 1);
    c.ticks(20);
    let view = c.nodes[&l].host.views().get(G).expect("the view");
    let at = view.applied_mark();
    assert_eq!(view.count_at(COLL, (span, span), at, || c.now), None, "estimated counts");
    assert_eq!(scanned_at(&view, span, at, c.now), Some(4));
}

/// A write in flight is not in the view, and its mark is above what the view applied: the count at a mark up to the
/// view's closed mark is the scan's, and a mark above it goes to the scan, which waits for the write (025: a range
/// with writes in flight falls back).
#[test]
fn a_range_with_a_write_in_flight_counts_only_up_to_its_closed_mark() {
    let (mut c, l) = counted(&[b"a", b"b"]);
    c.mutate_with(l, &[&doc(b"c")], Box::new(SetKey(doc(b"c"), 1)), None);
    let view = c.nodes[&l].host.views().get(G).expect("the view");
    let (start, end) = docs_span();
    let span = (start.as_slice(), end.as_slice());
    let (applied, closed) = (view.applied_mark(), view.closed_mark());
    for at in [applied, closed] {
        let counted = view.count_at(COLL, (span, span), at, || c.now);
        assert_eq!(counted, Some(2), "{at:?}");
        assert_eq!(counted, scanned_at(&view, span, at, c.now));
    }
    let mut past = closed;
    past.logical += 1;
    assert_eq!(view.count_at(COLL, (span, span), past, || c.now), None);
    c.settle();
    c.ticks(20);
    let view = c.nodes[&l].host.views().get(G).expect("the view");
    let at = view.applied_mark();
    assert_eq!(view.count_at(COLL, (span, span), at, || c.now), Some(3));
    assert_eq!(scanned_at(&view, span, at, c.now), Some(3));
}
