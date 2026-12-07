//! The embedding mark never moves back and the derived writes of a replaced version stay until no
//! read asks for a mark between it and its successor (026 FR-044, FR-066, FR-068,
//! `contracts/derived-writes.md`).

use super::*;

impl Replica {
    /// Applies `SetGcThreshold` to `threshold` at `at`.
    pub(super) fn gc(&mut self, at: Hlc, threshold: Hlc) {
        self.apply(at, &Command::SetGcThreshold { ts: threshold });
    }

    /// Applies `SetClosedTs` with `closed` at `at`.
    fn close(&mut self, at: Hlc, closed: Hlc) {
        self.apply(at, &Command::SetClosedTs { closed });
    }
}

/// Seed 1 of the simulator's `embed` with a slow encoder: the order of a version applied after the
/// one of the version that replaced it, the mark passed both in that entry, and the range tombstone
/// of the replaced version's derived writes went at the entry's mark, over the keys the same entry
/// had just written. No read at any mark found those vectors, and a search at a mark between the
/// two versions never got them. They now stay until the GC threshold passes the successor.
#[test]
fn a_version_embedded_after_its_successor_keeps_its_vectors_until_the_threshold_passes_it() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.write(b"\x01b", ts(20));
    r.derived(ts(30), &vectors(b"\x01b", ts(20), &[0], true));
    r.derived(ts(31), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(r.sm.embed_mark(INDEX), ts(31));
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 0);
    assert!(r.get(old.as_bytes()).is_some(), "a search between 10 and 20 reads them");
    let read = |r: &mut Replica| r.sm.stored_passages_reading(INDEX, b"\x01b", ts(10), &mut r.disk);
    assert_eq!(read(&mut r).unwrap(), Some(vec![passage(0)]));
    r.gc(ts(32), ts(15));
    assert!(r.get(old.as_bytes()).is_some(), "the threshold has not passed 20");
    r.gc(ts(33), ts(20));
    assert!(r.get(old.as_bytes()).is_none(), "retired once no read reaches 10");
    assert!(r.get_at(old.as_bytes(), ts(32)).is_some(), "an older read still sees them");
    let new = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(20), 0);
    assert!(r.get(new.as_bytes()).is_some(), "the successor's stay");
}

/// The retired bytes leave the range's live bytes when the threshold retires them, also after a
/// restart in between.
#[test]
fn the_retired_bytes_leave_when_the_threshold_retires_them_also_after_a_restart() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(11), &vectors(b"\x01b", ts(10), &[0, 1], true));
    let first = passages_size(b"\x01b", ts(10), &[0, 1]);
    r.write(b"\x01b", ts(20));
    let mut second = vectors(b"\x01b", ts(20), &[0], true);
    second.retired = first;
    r.derived(ts(21), &second);
    let kept = passages_size(b"\x01b", ts(20), &[0]);
    assert_eq!(r.sm.live_bytes(), first + kept, "the mark passed 20, the threshold did not");
    let mut r = reopen(r);
    r.gc(ts(30), ts(25));
    assert_eq!(r.sm.live_bytes(), kept);
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 1);
    assert!(r.get(old.as_bytes()).is_none());
}

/// Heavy seed 1 of the simulator's `embed`: a replica retired the derived writes of a version
/// once a new GC threshold passed its successor, flushed them, and after a restart restored its
/// own snapshot from before that threshold. It replayed the log from the snapshot with the
/// snapshot's threshold, so it answered for reads at a threshold whose version's vectors its
/// files no longer held. The threshold it answers for is the one its files hold until the
/// replay passes it, and the replay retires nothing again.
#[test]
fn a_replica_restoring_an_older_snapshot_keeps_the_threshold_its_files_retired_at() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(11), &vectors(b"\x01b", ts(10), &[0], true));
    r.write(b"\x01b", ts(20));
    r.derived(ts(21), &vectors(b"\x01b", ts(20), &[0], true));
    r.gc(ts(22), ts(15));
    let snap = r.sm.snapshot();
    let at_snapshot = r.index;
    let live = r.sm.live_bytes();
    r.gc(ts(30), ts(25));
    let retired = r.sm.live_bytes();
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 0);
    assert!(r.get(old.as_bytes()).is_none(), "the threshold passed 20");
    let mut r = reopen(r);
    r.sm.restore(&snap).unwrap();
    assert_eq!(StateMachine::applied_index(&r.sm), at_snapshot);
    assert_eq!(r.sm.live_bytes(), live, "the snapshot's live bytes");
    assert!(r.get(old.as_bytes()).is_none(), "the files hold the retirement");
    assert_eq!(r.sm.gc_threshold(), ts(25), "no read at 15 finds the vectors of 10");
    // The replay of the threshold's entry retires as it did the first time.
    r.index = at_snapshot;
    r.gc(ts(30), ts(25));
    assert_eq!(r.sm.gc_threshold(), ts(25));
    assert_eq!(r.sm.live_bytes(), retired, "the retired bytes leave once");
    r.gc(ts(40), ts(35));
    assert_eq!(r.sm.live_bytes(), retired, "and not again");
}

/// The mark of an index with nothing waiting reaches the closed mark the log published, not the
/// mark of the last order: a write below that order's mark and above the closed one may still
/// come, and the mark would go back to wait for it.
#[test]
fn the_mark_never_passes_the_closed_mark_and_never_moves_back() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.close(ts(26), ts(25));
    r.derived(ts(40), &vectors(b"\x01b", ts(10), &[0], true));
    assert_eq!(r.sm.embed_mark(INDEX), ts(25), "at most the closed mark");
    r.write(b"\x01c", ts(30));
    assert_eq!(r.sm.embed_mark(INDEX), ts(25), "the write above it moves nothing back");
    r.close(ts(36), ts(35));
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(30)), "up to the version that waits");
    r.derived(ts(41), &vectors(b"\x01c", ts(30), &[0], true));
    assert_eq!(r.sm.embed_mark(INDEX), ts(35));
    // The bound survives a restart and goes to both halves of a split.
    let mut r = reopen(r);
    assert_eq!(r.sm.embed_mark(INDEX), ts(35));
    let right = split_in_two(&mut r, ts(42));
    assert_eq!(right.embed_mark(INDEX), ts(35));
    assert_eq!(r.sm.embed_mark(INDEX), ts(35));
}

/// A snapshot carries the closed bound of a range whose indexes wait for nothing, and the mark it gives: the
/// replica that restores it gives the same mark.
#[test]
fn a_snapshot_carries_the_closed_bound_and_the_marks_of_a_range_with_nothing_waiting() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.close(ts(26), ts(25));
    r.derived(ts(40), &vectors(b"\x01b", ts(10), &[0], true));
    r.take_and_forget();
    // A closed mark below the bound leaves it.
    r.close(ts(41), ts(20));
    let (mark, snap) = (r.sm.embed_mark(INDEX), r.sm.snapshot());
    assert_eq!(mark, ts(25));
    let mut r = reopen(r);
    r.sm.restore(&snap).unwrap();
    assert_eq!(r.sm.embed_mark(INDEX), mark);
}

/// A range without an index of levels 2 and 3 writes nothing for a closed mark.
#[test]
fn a_range_without_embedding_indexes_writes_no_closed_bound() {
    let mut r = Replica::with(None);
    r.close(ts(26), ts(25));
    assert_eq!(r.get(&crate::sm::closed_bound_key(G)), None);
}
