//! The queue of the versions waiting for their vectors (026 FR-069, T173): one per index and
//! range, under one cap of bytes per core, in commit order; full, it stops taking versions and the
//! leader reads them again from the range when room comes back; after a restart it starts again
//! from the embedding mark.

use super::*;

const MIB: usize = 1 << 20;

fn at(p: u64) -> Hlc {
    Hlc { physical: p, logical: 0 }
}

fn item(doc: &str, p: u64, text_bytes: usize) -> Pending {
    Pending { document: doc.as_bytes().to_vec(), version: at(p), text: vec![b'a'; text_bytes] }
}

const Q: QueueId = QueueId { index: 7, range: 3 };

#[test]
fn versions_come_out_in_commit_order_and_once() {
    let mut q = EmbedQueue::new(MIB);
    q.open(Q, at(10));
    // Versions at or below the mark, or already taken, are not taken again.
    assert_eq!(q.offer(Q, item("a", 9, 10)), Offer::Seen);
    assert_eq!(q.offer(Q, item("a", 10, 10)), Offer::Seen);
    for (doc, p) in [("a", 11), ("b", 12), ("a", 15)] {
        assert_eq!(q.offer(Q, item(doc, p, 10)), Offer::Taken);
    }
    assert_eq!(q.offer(Q, item("b", 12, 10)), Offer::Seen);
    // A version that another replaced stays in the queue: it needs its own vector.
    let batch = q.take(Q, 2);
    let got: Vec<(Vec<u8>, Hlc)> = batch.iter().map(|p| (p.document.clone(), p.version)).collect();
    assert_eq!(got, vec![(b"a".to_vec(), at(11)), (b"b".to_vec(), at(12))]);
    assert_eq!(q.take(Q, 10).len(), 1);
    assert!(q.take(Q, 10).is_empty());
    // What was taken still counts until its derived write is proposed.
    assert_eq!(q.used(), 3 * (10 + 1 + ITEM_OVERHEAD));
    q.done(Q, b"a", at(11));
    q.done(Q, b"b", at(12));
    q.done(Q, b"a", at(15));
    assert_eq!(q.used(), 0);
}

/// The documents one entry wrote share its mark: each is a version of its own, taken once and in key order, and a
/// batch holds them all.
#[test]
fn the_documents_of_one_entry_are_taken_together() {
    let mut q = EmbedQueue::new(MIB);
    q.open(Q, at(10));
    assert_eq!(q.offer(Q, item("a", 10, 4)), Offer::Seen, "the mark's own entry is embedded");
    for doc in ["a", "b", "c"] {
        assert_eq!(q.offer(Q, item(doc, 11, 4)), Offer::Taken, "{doc}");
    }
    assert_eq!(q.offer(Q, item("b", 11, 4)), Offer::Seen, "taken once");
    assert_eq!(q.take(Q, 10).len(), 3);
    assert_eq!(q.offer(Q, item("a", 12, 4)), Offer::Taken);
}

#[test]
fn a_full_queue_stops_taking_versions_and_reads_them_again_once_there_is_room() {
    let size = 1 + 1000 + ITEM_OVERHEAD;
    let mut q = EmbedQueue::new(3 * size);
    q.open(Q, at(0));
    for p in 1..=3 {
        assert_eq!(q.offer(Q, item("d", p, 1000)), Offer::Taken);
    }
    // The fourth does not fit: the queue stops reading the log, and later versions are refused
    // too even if small, so that nothing is taken out of order.
    assert_eq!(q.offer(Q, item("d", 4, 1000)), Offer::Full);
    assert_eq!(q.offer(Q, item("d", 5, 0)), Offer::Full);
    assert_eq!(q.resume(Q), None, "no room yet");
    let taken = q.take(Q, 1);
    assert_eq!(q.resume(Q), None, "taken but not proposed still counts");
    q.done(Q, &taken[0].document, taken[0].version);
    // Room again: the leader reads the committed versions past the last one the queue took.
    assert_eq!(q.resume(Q), Some(at(3)));
    assert_eq!(q.resume(Q), None, "once");
    assert_eq!(q.offer(Q, item("d", 3, 1000)), Offer::Seen);
    assert_eq!(q.offer(Q, item("d", 4, 1000)), Offer::Taken);
}

#[test]
fn after_a_restart_the_queue_starts_again_from_the_embedding_mark() {
    let mut q = EmbedQueue::new(MIB);
    q.open(Q, at(5));
    assert_eq!(q.offer(Q, item("a", 8, 4)), Offer::Taken);
    // The node restarts: nothing of the old queue survives, and the new one opens at the mark the
    // range kept, below what the old one had taken.
    let mut q = EmbedQueue::new(MIB);
    assert_eq!(q.offer(Q, item("a", 8, 4)), Offer::Closed, "not open yet");
    q.open(Q, at(5));
    assert_eq!(q.offer(Q, item("a", 8, 4)), Offer::Taken);
}

#[test]
fn losing_the_leadership_drops_the_queue_and_what_was_in_flight() {
    let other = QueueId { index: 7, range: 4 };
    let mut q = EmbedQueue::new(MIB);
    q.open(Q, at(0));
    q.open(other, at(0));
    q.offer(Q, item("a", 1, 100));
    q.offer(Q, item("b", 2, 100));
    q.offer(other, item("c", 1, 100));
    let in_flight = q.take(Q, 1);
    assert_eq!(in_flight.len(), 1);
    q.close(Q);
    assert_eq!(q.used(), 1 + 100 + ITEM_OVERHEAD, "only the other range's version");
    assert_eq!(q.offer(Q, item("d", 3, 1)), Offer::Closed);
    // An answer that comes after is nobody's.
    q.done(Q, b"a", at(1));
    assert_eq!(q.used(), 1 + 100 + ITEM_OVERHEAD);
    // Dropping an index closes its queue in every range.
    q.drop_index(7);
    assert_eq!(q.used(), 0);
    assert_eq!(q.offer(other, item("c", 2, 1)), Offer::Closed);
}

#[test]
fn the_cap_is_shared_by_every_queue_of_the_core() {
    let size = 1 + 500 + ITEM_OVERHEAD;
    let a = QueueId { index: 1, range: 1 };
    let b = QueueId { index: 2, range: 1 };
    let mut q = EmbedQueue::new(2 * size);
    q.open(a, at(0));
    q.open(b, at(0));
    assert_eq!(q.offer(a, item("x", 1, 500)), Offer::Taken);
    assert_eq!(q.offer(b, item("y", 1, 500)), Offer::Taken);
    assert_eq!(q.offer(a, item("x", 2, 500)), Offer::Full);
    assert_eq!(q.offer(b, item("y", 2, 500)), Offer::Full);
    // Room freed by one queue serves the other.
    let t = q.take(a, 1);
    q.done(a, &t[0].document, t[0].version);
    assert_eq!(q.resume(b), Some(at(1)));
    assert_eq!(q.offer(b, item("y", 2, 500)), Offer::Taken);
    assert_eq!(q.resume(a), None, "no room left for the other");
}

/// A version bigger than the whole cap would never fit: it goes alone when the core's queues are
/// empty, so that a big document does not stop its index for good.
#[test]
fn a_version_bigger_than_the_cap_goes_when_the_queues_are_empty() {
    let mut q = EmbedQueue::new(MIB);
    q.open(Q, at(0));
    assert_eq!(q.offer(Q, item("big", 1, 2 * MIB)), Offer::Taken);
    assert_eq!(q.offer(Q, item("big", 2, 2 * MIB)), Offer::Full);
    let t = q.take(Q, 1);
    q.done(Q, &t[0].document, t[0].version);
    assert_eq!(q.resume(Q), Some(at(1)));
    assert_eq!(q.offer(Q, item("big", 2, 2 * MIB)), Offer::Taken);
}

/// A version whose request the encoder failed goes back to the head of its queue with its bytes,
/// to be asked for again before the versions after it (026 `derived-writes.md`, «Líder»).
#[test]
fn a_version_tried_again_goes_back_to_the_head_of_its_queue() {
    let mut q = EmbedQueue::new(MIB);
    q.open(Q, at(0));
    q.offer(Q, item("a", 1, 10));
    q.offer(Q, item("b", 2, 10));
    let used = q.used();
    let first = q.take(Q, 1);
    q.retry(Q, first[0].clone());
    assert_eq!(q.used(), used, "its bytes stay counted once");
    let again = q.take(Q, 2);
    let docs: Vec<&[u8]> = again.iter().map(|p| p.document.as_slice()).collect();
    assert_eq!(docs, vec![b"a".as_slice(), b"b".as_slice()]);
    // A version not in flight is not put back.
    q.retry(Q, item("c", 3, 10));
    assert!(q.take(Q, 1).is_empty());
}

/// A queue that is not open, or a version that is not in flight, changes nothing.
#[test]
fn a_closed_queue_or_a_version_not_in_flight_changes_nothing() {
    let mut q = EmbedQueue::new(MIB);
    const OTHER: QueueId = QueueId { index: 8, range: 3 };
    assert!(q.take(OTHER, 4).is_empty());
    q.retry(OTHER, item("a", 11, 10));
    q.done(OTHER, b"a", at(11));
    assert_eq!(q.used(), 0);
    q.open(Q, at(10));
    assert_eq!(q.offer(Q, item("a", 11, 10)), Offer::Taken);
    let used = q.used();
    // Not taken yet: its answer does not free its bytes.
    q.done(Q, b"a", at(11));
    assert_eq!(q.used(), used);
    assert_eq!(q.take(Q, 4).len(), 1);
    q.done(Q, b"a", at(12));
    assert_eq!(q.used(), used);
    q.done(Q, b"a", at(11));
    assert_eq!(q.used(), 0);
}
