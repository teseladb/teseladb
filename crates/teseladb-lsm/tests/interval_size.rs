//! `interval_size` (007 FR-005): the bytes of an interval and the key that halves it, from the
//! memtables and the files' block indexes, with every version counted and no cut between two
//! versions of a key.

use teseladb_keys::Hlc;
use teseladb_lsm::{EntryWrite, IntervalSize, Kind, Lsm, LsmConfig};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(3);

fn key(i: u32) -> Vec<u8> {
    [&[0x01][..], format!("k{i:05}").as_bytes()].concat()
}

fn fill(lsm: &mut Lsm, from: u32, to: u32, index: &mut u64) {
    let value = vec![7u8; 200];
    for i in from..to {
        *index += 1;
        let k = key(i);
        let w = [EntryWrite { key: &k, kind: Kind::Put, value: &value }];
        lsm.write_entry(G, *index, Hlc { physical: *index, logical: 0 }, &w).unwrap();
    }
}

#[test]
fn an_interval_is_measured_in_memory_and_in_files_and_cut_near_its_middle() {
    let cfg = LsmConfig { block_bytes: 4 << 10, ..LsmConfig::default() };
    let mut disk = MemDisk::new();
    let mut lsm = Lsm::recover(&cfg, &mut disk).unwrap().0;
    let (start, end) = (vec![0x01], vec![0x02]);
    assert_eq!(lsm.interval_size(&start, &end), IntervalSize::default());
    let mut index = 0;
    // One key with many versions: bytes, but no cut inside the interval.
    for _ in 0..3 {
        fill(&mut lsm, 0, 1, &mut index);
    }
    let one = lsm.interval_size(&start, &end);
    assert!(one.bytes > 600);
    assert_eq!(one.cut, None);
    fill(&mut lsm, 1, 2_000, &mut index);
    let mem = lsm.interval_size(&start, &end);
    let cut = mem.cut.clone().expect("a cut");
    assert!(cut > key(800) && cut < key(1_200), "{cut:?}");
    // Flushed to files, the block index gives about the same.
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let files = lsm.interval_size(&start, &end);
    assert!(files.bytes > 300_000 && files.bytes < 2 * mem.bytes, "{} {}", files.bytes, mem.bytes);
    let cut = files.cut.expect("a cut");
    assert!(cut > key(800) && cut < key(1_200), "{cut:?}");
    // Half of the interval is about half of the bytes, and nothing outside it counts.
    let half = lsm.interval_size(&key(1_000), &end);
    assert!(half.bytes * 3 > files.bytes && half.bytes * 3 < files.bytes * 2);
    assert_eq!(lsm.interval_size(&[0x02], &[0x03]), IntervalSize::default());
    assert_eq!(lsm.interval_size(&[0x00], &key(0)), IntervalSize::default(), "below every file");
}

#[test]
fn the_blocks_of_the_files_cut_an_interval() {
    let cfg = LsmConfig { block_bytes: 4 << 10, ..LsmConfig::default() };
    let mut disk = MemDisk::new();
    let mut lsm = Lsm::recover(&cfg, &mut disk).unwrap().0;
    let (start, end) = (vec![0x01], vec![0x02]);
    let mut index = 0;
    fill(&mut lsm, 0, 1_000, &mut index);
    assert!(lsm.block_cuts(&start, &end).is_empty(), "the memtables are not looked at");
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let cuts = lsm.block_cuts(&start, &end);
    // About eighteen of these versions fill a block.
    assert!((40..80).contains(&cuts.len()), "{}", cuts.len());
    assert!(cuts.is_sorted_by(|a, b| a < b));
    assert_eq!(cuts.last(), Some(&key(999)));
    let inside = lsm.block_cuts(&key(200), &key(400));
    assert!(inside.iter().all(|k| *k > key(200) && *k < key(400)));
    assert_eq!(inside, cuts.into_iter().filter(|k| inside.contains(k)).collect::<Vec<_>>());
    // Two files with the same keys do not cut twice at one.
    index = 0;
    fill(&mut lsm, 0, 1_000, &mut index);
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(lsm.block_cuts(&start, &end).is_sorted_by(|a, b| a < b));
    assert!(lsm.block_cuts(&[0x02], &[0x03]).is_empty());
}

#[test]
fn the_bound_is_never_below_the_measured_size() {
    // H-049: a range checks its size against this bound every second and walks its keys only
    // when the bound could reach a limit.
    let cfg = LsmConfig { block_bytes: 4 << 10, ..LsmConfig::default() };
    let mut disk = MemDisk::new();
    let mut lsm = Lsm::recover(&cfg, &mut disk).unwrap().0;
    let mut index = 0;
    let intervals = [
        (vec![0x01], vec![0x02]),
        (key(500), key(1_500)),
        (key(1_990), vec![0x02]),
        (vec![0x02], vec![0x03]),
    ];
    let check = |lsm: &Lsm| {
        for (start, end) in &intervals {
            let (bound, size) =
                (lsm.interval_size_bound(start, end), lsm.interval_size(start, end));
            assert!(bound >= size.bytes, "{bound} below {} for {start:?}..{end:?}", size.bytes);
        }
    };
    check(&lsm);
    fill(&mut lsm, 0, 1_000, &mut index);
    check(&lsm);
    // Part in the files, part still in the memtable.
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    fill(&mut lsm, 1_000, 2_000, &mut index);
    check(&lsm);
    // Nothing of a file outside the interval counts.
    assert!(lsm.interval_size_bound(&[0x02], &[0x03]) < lsm.interval_size_bound(&[0x01], &[0x02]));
}

#[test]
fn an_interval_is_told_about_without_going_over_it() {
    let cfg = LsmConfig { block_bytes: 4 << 10, ..LsmConfig::default() };
    let mut disk = MemDisk::new();
    let mut lsm = Lsm::recover(&cfg, &mut disk).unwrap().0;
    let mut index = 0;
    let all = (vec![0x01], vec![0x02]);
    assert_eq!(lsm.interval_about(&all.0, &all.1), 0);
    // A tenth of the rows, in memory, in files and in both.
    let check = |lsm: &Lsm, rows: u32| {
        let whole = lsm.interval_about(&all.0, &all.1);
        for from in [0, rows / 2, rows - rows / 10] {
            let part = lsm.interval_about(&key(from), &key(from + rows / 10));
            assert!((whole / 12..=whole / 8).contains(&part), "{part} of {whole} from {from}");
        }
        assert_eq!(lsm.interval_about(&[0x02], &[0x03]), 0);
    };
    fill(&mut lsm, 0, 6_000, &mut index);
    check(&lsm, 6_000);
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    check(&lsm, 6_000);
    let files = lsm.interval_about(&all.0, &all.1);
    // The first half is in memory too: it counts as much as in the files, however well these are compressed.
    fill(&mut lsm, 0, 3_000, &mut index);
    let both = lsm.interval_about(&all.0, &all.1);
    let near = |part: u64, of: u64| assert!(part.abs_diff(of) <= of / 5, "{part} for {of}");
    near(both, files + files / 2);
    near(lsm.interval_about(&all.0, &key(3_000)), files);
    near(lsm.interval_about(&key(3_000), &all.1), files / 2);
}
