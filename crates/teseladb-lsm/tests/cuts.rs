//! Where a scan of an interval may be shared among several readers (012 FR-039): the cuts a
//! published view gives are keys inside the interval, in order, at block boundaries of the file
//! that has the most blocks there, and the pieces they leave hold between them every key of the
//! interval once, in about as many each.

mod common;

use common::{open, scan, small, ts};
use teseladb_lsm::{Lsm, LsmConfig};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const KEYS: u64 = 4_000;

fn key(i: u64) -> Vec<u8> {
    format!("k{i:05}").into_bytes()
}

/// One memtable holds every key and no compaction starts by itself.
fn config() -> LsmConfig {
    LsmConfig {
        memtable_bytes: 8 << 20,
        target_file_bytes: 8 << 20,
        l0_trigger: 100,
        l0_slow: 100,
        l0_reject: 100,
        ..small()
    }
}

fn filled(disk: &mut MemDisk) -> Lsm {
    let mut lsm = open(&config(), disk);
    for i in 0..KEYS {
        lsm.put(G, i + 1, &key(i), ts(1, 0), &[b'v'; 200]).unwrap();
    }
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
    lsm.publish();
    lsm
}

#[test]
fn the_cuts_of_an_interval_leave_pieces_of_about_as_many_keys() {
    let mut disk = MemDisk::new();
    let mut lsm = filled(&mut disk);
    assert!(lsm.space().data.blocks > 40, "a file of many blocks");
    let (start, end) = (b"k".to_vec(), b"l".to_vec());
    let cuts = lsm.shared().view().cuts(&start, &end, 4);
    assert_eq!(cuts.len(), 3, "{cuts:?}");
    assert!(cuts.windows(2).all(|w| w[0] < w[1]), "in order: {cuts:?}");
    assert!(cuts.iter().all(|c| start < *c && *c < end), "inside the interval: {cuts:?}");
    // The pieces hold every key once, and none holds far more than its share.
    let view = lsm.view();
    let bounds: Vec<Vec<u8>> = [vec![start.clone()], cuts, vec![end.clone()]].concat();
    let mut all = Vec::new();
    for piece in bounds.windows(2) {
        let rows = scan(&mut lsm, &mut disk, &view, &piece[0], &piece[1], ts(5, 0));
        let n = rows.len() as u64;
        assert!(n > KEYS / 8 && n < KEYS / 2, "a piece of {n} keys of {KEYS}");
        all.extend(rows.into_iter().map(|r| r.0));
    }
    let whole: Vec<Vec<u8>> = (0..KEYS).map(key).collect();
    assert_eq!(all, whole);
}

#[test]
fn an_interval_with_few_blocks_or_one_piece_has_no_cut() {
    let mut disk = MemDisk::new();
    let lsm = filled(&mut disk);
    let view = lsm.shared().view();
    assert!(view.cuts(b"k", b"l", 1).is_empty());
    assert!(view.cuts(b"k", b"l", 0).is_empty());
    // A few keys lie in a block or two: fewer blocks than pieces.
    assert!(view.cuts(&key(10), &key(12), 4).is_empty());
    // No file holds a key of the interval.
    assert!(view.cuts(b"x", b"y", 4).is_empty());
}
