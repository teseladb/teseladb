//! 025 FR-056: the range state a node of 0.2.2 reads. 0.2.2 ends a range snapshot after the
//! range's next local number and refuses any byte after it, and reads a local key of counts only
//! when it ends after the bytes of each collection. While such a node runs, a range's snapshot
//! carries neither the counts nor the cold tier's section, and its local key of counts leaves the
//! intents out; this binary reads both back as estimated counts, which the leader recounts.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_lsm::{Lsm, LsmConfig};
use teseladb_multiraft::StateMachine;
use teseladb_raftlog::MemDisk;
use teseladb_range::doc_count::Counts;
use teseladb_range::sm::RangeSm;
use teseladb_types::GroupId;

const G: GroupId = GroupId(3);
const START: &[u8] = b"\x01a";
const END: &[u8] = b"\x01z";

fn lsm() -> (MemDisk, Rc<RefCell<Lsm>>) {
    let mut disk = MemDisk::new();
    let cfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
    let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg, &mut disk).unwrap().0));
    (disk, lsm)
}

fn open(disk: &mut MemDisk, lsm: &Rc<RefCell<Lsm>>) -> RangeSm {
    RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), disk).unwrap()
}

#[test]
fn a_range_snapshot_ends_where_a_released_node_ends_it_while_one_runs() {
    let (mut disk, lsm) = lsm();
    let sm = open(&mut disk, &lsm);
    // A new and empty range: its counts are exact, and travel once every node reads them.
    assert!(sm.doc_counts().is_some());
    assert!(lsm.borrow().newer_range_state(), "a core alone runs one binary");
    let newer = sm.snapshot();
    lsm.borrow_mut().set_newer_range_state(false);
    let older = sm.snapshot();
    assert!(older.len() < newer.len(), "no section after the next local number");
    assert!(newer.starts_with(&older), "the same state up to there");
    // This binary reads either; without the section the counts are estimated, and recounted.
    let mut copy = open(&mut disk, &lsm);
    copy.restore(&older).unwrap();
    assert_eq!(copy.doc_counts(), None);
    copy.restore(&newer).unwrap();
    assert!(copy.doc_counts().is_some());
}

/// The rule of 0.2.2 for the local key of counts: the documents, then the bytes, and nothing after.
fn released_reads(v: &[u8]) -> bool {
    let word = |at: usize| v.get(at..at + 8).map(|b| u64::from_be_bytes(b.try_into().unwrap()));
    let Some(n) = word(8) else { return false };
    let sized_at = 16 + 16 * n as usize;
    let Some(m) = word(sized_at + 8) else { return false };
    v.len() == sized_at + 16 + 24 * m as usize
}

#[test]
fn the_local_key_of_counts_keeps_the_released_layout_while_a_released_node_runs() {
    let mut c = Counts::default();
    c.change_intents(2, 1);
    let newer = c.encode();
    let older = c.encode_as(false);
    assert!(!released_reads(&newer), "0.2.2 takes the intents for a corrupt key");
    assert!(released_reads(&older));
    assert_eq!(older[..], newer[..newer.len() - 8]);
    // Read back here, counts without the intents are estimated: the leader recounts them.
    let back = Counts::decode(&older).expect("reads");
    assert!(!back.exact());
    assert_eq!(Counts::decode(&newer), Some(c));
}
