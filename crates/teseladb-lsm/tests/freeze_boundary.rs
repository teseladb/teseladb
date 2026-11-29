//! A memtable that waits for whoever applies its writes to freeze it (012 FR-042): full, it
//! asks and goes on taking writes; frozen when asked, or by itself at twice its budget. Without
//! the setting it freezes at the write that fills it, as before.

mod common;

use common::{open, small, ts};
use teseladb_lsm::{Lsm, LsmConfig};
use teseladb_raftlog::MemDisk;
use teseladb_types::GroupId;

const G: GroupId = GroupId(1);

/// Writes `n` values of a kibibyte from entry `from` on.
fn write(lsm: &mut Lsm, from: u64, n: u64) {
    for i in from..from + n {
        let key = format!("doc-{i:06}").into_bytes();
        lsm.put(G, i, &key, ts(10, 0), &[2; 1024]).unwrap();
    }
}

#[test]
fn a_full_memtable_waits_for_its_freeze_and_does_not_pass_twice_its_budget() {
    let cfg = LsmConfig { freeze_at_boundary: true, ..small() };
    let budget = cfg.memtable_bytes;
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    assert!(!lsm.wants_freeze() && !lsm.has_frozen());
    // Below its budget nothing is asked, and asking for the freeze does nothing.
    write(&mut lsm, 1, 8);
    lsm.freeze_wanted();
    assert!(!lsm.wants_freeze() && !lsm.has_frozen());
    // Full, it asks and keeps taking the writes of the batch being applied.
    write(&mut lsm, 9, 30);
    let (all, active) = lsm.memtables_bytes();
    assert!(lsm.wants_freeze() && !lsm.has_frozen(), "{all} bytes held");
    assert!(active >= budget && active < 2 * budget, "{active} bytes in the active memtable");
    // The entries it holds wait for its flush: the range's log floor is below them.
    assert_eq!(lsm.release_floor(G), Some(0));
    lsm.freeze_wanted();
    assert!(!lsm.wants_freeze() && lsm.has_frozen());
    assert_eq!(lsm.memtables_bytes().1, 0, "the writes go to a new memtable");
    let m = lsm.metrics();
    assert_eq!((m.freezes_full_total, m.freezes_asked_total), (1, 0));
    // Nobody freezes it: at twice its budget it freezes by itself.
    write(&mut lsm, 39, 80);
    let (_, active) = lsm.memtables_bytes();
    assert!(active < 2 * budget, "{active} bytes in a memtable of {budget}");
    assert!(lsm.has_frozen());
    assert_eq!(lsm.metrics().freezes_full_total, 2);
    // A freeze its core asks for counts apart, and one with nothing to freeze does not count.
    write(&mut lsm, 200, 1);
    lsm.flush();
    lsm.flush();
    let m = lsm.metrics();
    assert_eq!((m.freezes_full_total, m.freezes_asked_total), (2, 1));
}

#[test]
fn without_the_setting_a_memtable_freezes_at_the_write_that_fills_it() {
    let cfg = small();
    let budget = cfg.memtable_bytes;
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    write(&mut lsm, 1, 40);
    assert!(!lsm.wants_freeze() && lsm.has_frozen());
    assert!(lsm.memtables_bytes().1 < budget);
}

/// A snapshot that waits for the release floor needs the active memtable flushed only when it
/// holds an entry the snapshot covers (012 FR-044): what is frozen already is on its way to a
/// file, and what was written after the snapshot is not its business.
#[test]
fn the_active_memtable_says_whether_it_holds_an_entry_up_to_an_index() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    assert!(!lsm.active_holds(G, 9));
    write(&mut lsm, 1, 3);
    assert!(lsm.active_holds(G, 3) && lsm.active_holds(G, 1) && lsm.active_holds(G, 9));
    assert!(!lsm.active_holds(G, 0));
    assert!(!lsm.active_holds(GroupId(2), 9), "another range has nothing there");
    // Frozen, those entries wait for their own flush: the new active memtable holds none.
    lsm.flush();
    assert!(lsm.has_frozen() && !lsm.active_holds(G, 3));
    // What is written after an index is not held up to it.
    write(&mut lsm, 4, 2);
    assert!(!lsm.active_holds(G, 3) && lsm.active_holds(G, 4));
}

#[test]
fn the_setting_is_on_for_a_node_unless_its_variable_says_off() {
    let on = LsmConfig::default().with_freeze_at_boundary_from(None);
    assert!(on.freeze_at_boundary);
    assert!(LsmConfig::default().with_freeze_at_boundary_from(Some("1")).freeze_at_boundary);
    assert!(!LsmConfig::default().with_freeze_at_boundary_from(Some(" off ")).freeze_at_boundary);
    assert!(!LsmConfig::default().freeze_at_boundary);
}
