//! A copy inherits the derived writes of its origin: the recovery does not retire them while the
//! copy lives and retires them with it (026 FR-066, FR-068, `contracts/derived-writes.md`).

use super::*;

/// Bytes the key of a copy of `document` at `version` takes with the version it names.
fn copy_size(document: &[u8], version: Hlc) -> u64 {
    let key = teseladb_keys::KeyBuilder::derived(INDEX, document, version, 0);
    (key.as_bytes().len() + 2 + 12) as u64
}

fn copy_of(document: &[u8], version: Hlc, from: Hlc, retired: u64) -> DerivedWrite {
    DerivedWrite {
        header: header(document, version),
        first: 0,
        last: true,
        retired,
        content: Content::Copy(from),
    }
}

/// The copy at 20 of the version at 10 retires nothing once the mark and the threshold pass it:
/// the origin's passages are its own. The version at 30 that replaces the copy retires both, and
/// the bytes the leader reads for it are the copy's and its origin's.
#[test]
fn a_copy_keeps_its_origins_derived_writes_until_the_version_after_it_retires() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(11), &vectors(b"\x01b", ts(10), &[0, 1], true));
    let origin = passages_size(b"\x01b", ts(10), &[0, 1]);
    r.write(b"\x01b", ts(20));
    // A copy carries no retired bytes: what it replaces stays with it.
    r.derived(ts(21), &copy_of(b"\x01b", ts(20), ts(10), origin));
    let copy = copy_size(b"\x01b", ts(20));
    assert_eq!(r.sm.live_bytes(), origin + copy);
    r.gc(ts(22), ts(20));
    assert_eq!(r.sm.live_bytes(), origin + copy, "the origin's bytes stay with the copy");
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(10), 1);
    assert!(r.get(old.as_bytes()).is_some(), "the origin's passages stay with the copy");
    let mut r = reopen(r);
    let read = |r: &mut Replica, at: Hlc| {
        r.sm.stored_passages_reading(INDEX, b"\x01b", at, &mut r.disk).unwrap()
    };
    assert_eq!(read(&mut r, ts(20)), Some(vec![passage(0), passage(1)]));
    let before = r.sm.derived_bytes_before_reading(INDEX, b"\x01b", ts(30), &mut r.disk).unwrap();
    assert_eq!(before, origin + copy, "the copy and its origin retire together");
    r.write(b"\x01b", ts(30));
    let mut next = vectors(b"\x01b", ts(30), &[0], true);
    next.retired = before;
    r.derived(ts(31), &next);
    r.gc(ts(32), ts(30));
    assert!(r.get(old.as_bytes()).is_none(), "retired with the copy");
    let copied = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01b", ts(20), 0);
    assert!(r.get(copied.as_bytes()).is_none(), "the copy retired");
    assert_eq!(r.sm.live_bytes(), passages_size(b"\x01b", ts(30), &[0]));
}

/// A copy handed to the new range of a split keeps its origin too: the new range retires nothing
/// below the copy.
#[test]
fn a_copy_retires_nothing_also_after_a_split_hands_it_over() {
    let mut r = Replica::new();
    r.write(b"\x01m", ts(10));
    r.derived(ts(11), &vectors(b"\x01m", ts(10), &[0], true));
    r.write(b"\x01m", ts(20));
    r.write(b"\x01c", ts(21));
    r.derived(ts(22), &copy_of(b"\x01m", ts(20), ts(10), 0));
    let right = split_in_two(&mut r, ts(23));
    let mut right = Replica { disk: r.disk, lsm: r.lsm, sm: right, index: r.index };
    right.gc(ts(24), ts(22));
    let old = teseladb_keys::KeyBuilder::derived(INDEX, b"\x01m", ts(10), 0);
    assert!(right.get(old.as_bytes()).is_some(), "the copy kept its origin in the new range");
}
