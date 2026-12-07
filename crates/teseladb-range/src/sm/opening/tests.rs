use std::cell::RefCell;
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_lsm::{Lsm, LsmConfig};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

use super::RangeOpening;
use crate::sm::local_key;

const G: GroupId = GroupId(7);
/// Local key of the versions waiting for their derived write (026 FR-069).
const PENDING: u8 = 0x13;
/// Keys waiting under it: about 1 MiB in 4 KiB blocks.
const WAITING: u64 = 1_000;
const VALUE_BYTES: usize = 1_000;
/// Most I/O rounds the opening may take: a few per block.
const MAX_ROUNDS: usize = 5_000;

fn config() -> LsmConfig {
    LsmConfig {
        dir: "core-00/lsm".into(),
        memtable_bytes: 32 << 10,
        block_bytes: 4096,
        target_file_bytes: 64 << 10,
        l1_bytes: 256 << 10,
        // Room for two blocks only: the range's local keys do not fit.
        cache_bytes: 8 << 10,
        ..LsmConfig::default()
    }
}

/// A range whose local keys take more blocks than the cache keeps opens, one block per attempt:
/// started again from its first key at each attempt, the opening read the blocks the cache had
/// just dropped and never ended (026 T375, seed 599: a rebuilt node reopened one range of five).
#[test]
fn a_range_whose_local_keys_do_not_fit_the_cache_opens() {
    let mut disk = MemDisk::new();
    let mut lsm = Lsm::recover(&config(), &mut disk).expect("recovery").0;
    let ts = Hlc { physical: 1_000, logical: 0 };
    for i in 0..WAITING {
        let mut key = local_key(G, PENDING);
        key.extend_from_slice(&i.to_be_bytes());
        let value = vec![(i % 251) as u8; VALUE_BYTES];
        lsm.put(G, i + 1, &key, ts, &value).expect("written");
        lsm.run_io(&mut disk, Nanos::ZERO);
    }
    lsm.flush();
    for _ in 0..100 {
        lsm.run_io(&mut disk, Nanos::ZERO);
    }
    let lsm = Rc::new(RefCell::new(lsm));
    let mut opening = RangeOpening::new(G, vec![1], vec![2], lsm.clone());
    assert_eq!(opening.range(), G);
    let mut rounds = 0;
    let sm = loop {
        match opening.poll().expect("readable") {
            Some(sm) => break sm,
            None => {
                rounds += 1;
                assert!(rounds < MAX_ROUNDS, "the range did not open in {MAX_ROUNDS} I/O rounds");
                lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
            }
        }
    };
    assert!(rounds > 0, "the local keys should not fit the cache");
    assert_eq!(sm.bounds(), (&[1u8][..], &[2u8][..]));
    assert!(format!("{opening:?}").contains("RangeOpening"));
}
