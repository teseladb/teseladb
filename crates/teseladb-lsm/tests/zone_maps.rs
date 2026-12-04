//! Zone maps (004 FR-039): a scan with a filter passes over the data blocks whose zones the
//! filter rules out, and never one whose versions would let an older version of a key show
//! through: a deeper level, an older file of level 0, or the file's own history file when the
//! read opens it.

mod common;

use common::{open, small, ts};
use teseladb_bson::{Document, RawValue};
use teseladb_keys::zone::{Bounds, Zones};
use teseladb_keys::{Direction, KeyBuilder, TypeBits, encode_value};
use teseladb_lsm::{DOCUMENT_VALUE, Kind, Lsm, LsmConfig, ScanPlan, Step};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
/// The filter of every scan here: `{a: {$gte: 100}}`.
const AT_LEAST: i32 = 100;
const DOCS: i32 = 300;

fn cfg() -> LsmConfig {
    LsmConfig { memtable_bytes: 8 << 20, target_file_bytes: 8 << 20, ..small() }
}

fn key(i: i32) -> Vec<u8> {
    KeyBuilder::document(1, 7, RawValue::Int32(i)).as_bytes().to_vec()
}

fn doc(a: i32) -> Vec<u8> {
    let d = Document::new().with("a", a).with("pad", "p".repeat(60));
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

fn a_of(stored: &[u8]) -> i32 {
    let d = teseladb_bson::RawDoc::from_bytes(&stored[1..]).unwrap();
    match d.get("a") {
        Some(RawValue::Int32(a)) => a,
        other => panic!("{other:?}"),
    }
}

fn encoded(a: i32) -> Vec<u8> {
    let mut out = Vec::new();
    encode_value(&mut out, RawValue::Int32(a), Direction::Ascending, &mut TypeBits::default());
    out
}

/// Whether a block may hold a document with `a >= 100`.
fn may_match(z: &dyn Zones) -> bool {
    match (z.field("a"), z.field("a").span()) {
        (_, Some((_, max))) => max >= encoded(AT_LEAST).as_slice(),
        (Bounds::Absent, _) => false,
        _ => true,
    }
}

/// Every visible version of the collection at `at`, as `(id key, a)` (a deletion shows nothing),
/// with the filter's blocks passed over when `pruned`; and the blocks passed over.
fn scan(lsm: &mut Lsm, disk: &mut MemDisk, at: u64, pruned: bool) -> (Vec<(Vec<u8>, i32)>, u64) {
    let view = lsm.view();
    let start = KeyBuilder::collection_start(1, 7);
    let end = KeyBuilder::collection_end(1, 7);
    let mut s = view.scan(start.as_bytes(), end.as_bytes(), ts(at, 0));
    let mut rows = Vec::new();
    loop {
        let step = match pruned {
            true => s.next_pruned(lsm, &may_match),
            false => s.next(lsm),
        };
        match step {
            Step::Item(i) => rows.push((i.key, a_of(&i.value))),
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => return (rows, s.skipped_blocks()),
            Step::Failed(e) => panic!("{e}"),
        }
    }
}

/// What the filter keeps of a scan.
fn kept(rows: &[(Vec<u8>, i32)]) -> Vec<(Vec<u8>, i32)> {
    rows.iter().filter(|(_, a)| *a >= AT_LEAST).cloned().collect()
}

fn flush(lsm: &mut Lsm, disk: &mut MemDisk) {
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

#[test]
fn a_filtered_scan_passes_over_the_blocks_its_filter_rules_out() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    // `a` grows with the key (keys are spread by their bucket, not by `i`): only the blocks at
    // the end hold values of 100 and above.
    let mut keys: Vec<Vec<u8>> = (0..DOCS).map(key).collect();
    keys.sort();
    for (rank, k) in keys.iter().enumerate() {
        lsm.put(G, rank as u64 + 1, k, ts(5, 0), &doc(rank as i32 / 2)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    let (all, none_skipped) = scan(&mut lsm, &mut disk, 9, false);
    assert_eq!(all.len(), DOCS as usize);
    assert_eq!(none_skipped, 0);
    let (pruned, skipped) = scan(&mut lsm, &mut disk, 9, true);
    assert!(skipped >= 3, "{skipped} blocks passed over");
    assert_eq!(kept(&pruned), kept(&all));
}

/// The newest version of every key, in a newer file, does not match; the older one, in an
/// older file, does. Passing over the newer file's blocks would show the older version.
#[test]
fn an_older_file_with_the_same_keys_keeps_the_newer_blocks_read() {
    for deleted in [false, true] {
        let mut disk = MemDisk::new();
        let mut lsm = open(&cfg(), &mut disk);
        let mut index = 0;
        for i in 0..DOCS {
            index += 1;
            lsm.put(G, index, &key(i), ts(2, 0), &doc(500)).unwrap();
        }
        flush(&mut lsm, &mut disk);
        for i in 0..DOCS {
            index += 1;
            match deleted {
                true => lsm.delete(G, index, &key(i), ts(4, 0)).unwrap(),
                false => lsm.put(G, index, &key(i), ts(4, 0), &doc(1)).unwrap(),
            }
        }
        flush(&mut lsm, &mut disk);
        let (all, _) = scan(&mut lsm, &mut disk, 9, false);
        let (pruned, skipped) = scan(&mut lsm, &mut disk, 9, true);
        assert_eq!(kept(&pruned), kept(&all), "deleted: {deleted}");
        assert!(kept(&pruned).is_empty(), "deleted: {deleted}");
        assert_eq!(skipped, 0, "deleted: {deleted}");
        // After a compaction the older versions are gone from the file the scan reads
        // first, or sit in its history file, which a read above its highest mark leaves closed.
        lsm.compact_all();
        lsm.run_io(&mut disk, Nanos::ZERO);
        let (after, skipped) = scan(&mut lsm, &mut disk, 9, true);
        assert!(kept(&after).is_empty(), "deleted: {deleted}");
        // The deletions with nothing under them leave with the compaction.
        assert_eq!(skipped > 0, !deleted, "deleted: {deleted}: the file alone holds the keys");
    }
}

/// A read below a version of a block sees of that key an older one, which may be in the
/// file's history file and match where the newer one does not: the block's span is read. The
/// file's highest mark does not say which blocks those are (here one key far after the others
/// sets it): each block's own highest mark does, which the zones keep.
#[test]
fn a_block_with_a_version_above_the_read_keeps_its_span_read() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    for (at, a) in [(2, 500), (4, 1)] {
        for i in 0..DOCS {
            index += 1;
            lsm.put(G, index, &key(i), ts(at, 0), &doc(a)).unwrap();
        }
    }
    // A key far after the others, at a later mark: the file's highest mark is above the read.
    lsm.put(G, index + 1, &key(1_000_000), ts(8, 0), &doc(7)).unwrap();
    flush(&mut lsm, &mut disk);
    let (all, _) = scan(&mut lsm, &mut disk, 6, false);
    assert!(kept(&all).is_empty());
    // Above every version of the other blocks: they are passed over, and what the history
    // file holds of their keys stays under the versions the read sees.
    let (pruned, skipped) = scan(&mut lsm, &mut disk, 6, true);
    assert_eq!(kept(&pruned), kept(&all));
    assert!(skipped > 0, "only the last block holds a version above the read");
    let (closed, skipped) = scan(&mut lsm, &mut disk, 8, true);
    assert!(skipped > 0);
    assert!(kept(&closed).is_empty());
    // Below every newest version the history file shows the older ones, which match.
    let (old, skipped) = scan(&mut lsm, &mut disk, 3, true);
    assert_eq!(kept(&old).len(), DOCS as usize);
    assert_eq!(skipped, 0, "every block holds a version above the read");
}

/// The file's lowest mark is below the read, so the scan leaves its history file closed at the
/// start; half of the keys have a newer version above the read, which does not match, over an
/// older one in the history file, which does. Every block holds such a key and a mark above the
/// read: the scan reads them all and gives the older versions. Without the blocks' marks it
/// would take the zones of the file's blocks, which hold none of the values in the history
/// file, and read nothing.
#[test]
fn a_version_above_the_read_shows_the_one_under_it_in_the_history_file() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    for i in 0..DOCS {
        index += 1;
        let a = if i % 2 == 0 { 1 } else { 500 };
        lsm.put(G, index, &key(i), ts(2, 0), &doc(a)).unwrap();
    }
    for i in (1..DOCS).step_by(2) {
        index += 1;
        lsm.put(G, index, &key(i), ts(6, 0), &doc(1)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    let all = read(&mut lsm, &mut disk, 4, false);
    assert_eq!(all.kept().len(), DOCS as usize / 2);
    let pruned = read(&mut lsm, &mut disk, 4, true);
    assert_eq!(pruned.kept(), all.kept());
    // Above every version no key shows one that matches, and nothing is read.
    let pruned = read(&mut lsm, &mut disk, 7, true);
    assert!(pruned.kept().is_empty());
    assert_eq!(pruned.entries, 0);
}

/// A scan with a filter looked at the zones of up to 1,024 blocks before it gave its first document, whatever
/// it read after: a statement that reads a table in parts of some thousands of rows opens a scan for each, and
/// each looked at thirteen times the blocks it read (025 campaign, profiled pass `g9-all`). The first piece a
/// scan plans is small, and each one after it twice the one before.
#[test]
fn a_scan_that_stops_early_looked_at_the_zones_of_few_blocks() {
    const MANY: i32 = 20_000;
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut keys: Vec<Vec<u8>> = (0..MANY).map(key).collect();
    keys.sort();
    for (rank, k) in keys.iter().enumerate() {
        lsm.put(G, rank as u64 + 1, k, ts(5, 0), &doc(AT_LEAST)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    // A filter that rules no block out, and counts those it is asked about.
    let asked = std::cell::Cell::new(0u64);
    let every = |_: &dyn Zones| {
        asked.set(asked.get() + 1);
        true
    };
    // The documents a scan of the collection gives before it stops at `most`, and the blocks it asked about.
    let mut read = |most: usize| {
        asked.set(0);
        let view = lsm.view();
        let (start, end) = (KeyBuilder::collection_start(1, 7), KeyBuilder::collection_end(1, 7));
        let mut s = view.scan(start.as_bytes(), end.as_bytes(), ts(9, 0));
        let mut given = 0;
        while given < most {
            match s.next_pruned(&mut lsm, &every) {
                Step::Item(_) => given += 1,
                Step::Miss(_) => {
                    lsm.run_io(&mut disk, Nanos::ZERO);
                }
                Step::Done => break,
                Step::Failed(e) => panic!("{e}"),
            }
        }
        (given, asked.get())
    };
    let (all, of_all) = read(usize::MAX);
    assert_eq!(all, MANY as usize);
    assert!(of_all >= 400, "{of_all} blocks asked about: the file has some hundreds");
    let (one, of_one) = read(1);
    assert_eq!(one, 1);
    assert!(of_one <= 140, "{of_one} blocks asked about to give one document");
}

/// A block with an intent is read whatever its zones say: the scan must see the intent.
#[test]
fn a_block_with_an_intent_is_read() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    for i in 0..DOCS {
        lsm.put(G, i as u64 + 1, &key(i), ts(2, 0), &doc(1)).unwrap();
    }
    lsm.put_intent(G, DOCS as u64 + 1, &key(5), ts(3, 0), b"intent").unwrap();
    flush(&mut lsm, &mut disk);
    let view = lsm.view();
    let (start, end) = (KeyBuilder::collection_start(1, 7), KeyBuilder::collection_end(1, 7));
    let mut s = view.scan(start.as_bytes(), end.as_bytes(), ts(9, 0));
    loop {
        match s.next_pruned(&mut lsm, &may_match) {
            Step::Item(i) if i.kind == Kind::Intent => break,
            Step::Item(_) => {}
            Step::Miss(_) => {
                lsm.run_io(&mut disk, Nanos::ZERO);
            }
            Step::Done => panic!("the intent was passed over"),
            Step::Failed(e) => panic!("{e}"),
        }
    }
}

/// The scan of the collection from another thread's side: over the published view, with the
/// blocks it misses read from `disk` and given to the shared cache.
fn shared_scan(lsm: &Lsm, disk: &mut MemDisk, pruned: bool) -> (Vec<(Vec<u8>, i32)>, u64) {
    use teseladb_lsm::SharedStep;
    let shared = lsm.shared();
    let view = shared.view();
    let start = KeyBuilder::collection_start(1, 7);
    let end = KeyBuilder::collection_end(1, 7);
    let mut s = view.scan(start.as_bytes(), end.as_bytes(), ts(9, 0));
    let mut rows = Vec::new();
    loop {
        let step = match pruned {
            true => s.next_pruned(&shared, &may_match),
            false => s.next(&shared),
        };
        match step {
            SharedStep::Item(i) => rows.push((i.key, a_of(&i.value))),
            SharedStep::Need(need) => {
                let all = teseladb_raftlog::Disk::read_all(disk, std::path::Path::new(&need.path));
                let all = all.unwrap();
                let at = need.offset as usize;
                let bytes = &all[at..at + need.len as usize];
                // A block that is not the one asked for is refused and the cache keeps nothing.
                // The pages also hold the ends of the blocks next to it (FR-043): every byte
                // changes.
                let damaged: Vec<u8> = bytes.iter().map(|b| b ^ 0xFF).collect();
                assert!(shared.supply(&need, &damaged).is_err());
                shared.supply(&need, bytes).unwrap();
            }
            SharedStep::Done => return (rows, s.skipped_blocks()),
            SharedStep::Failed(e) => panic!("{e}"),
        }
    }
}

#[test]
fn a_filtered_scan_from_another_thread_passes_over_the_same_blocks() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut keys: Vec<Vec<u8>> = (0..DOCS).map(key).collect();
    keys.sort();
    for (rank, k) in keys.iter().enumerate() {
        lsm.put(G, rank as u64 + 1, k, ts(5, 0), &doc(rank as i32 / 2)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    lsm.publish();
    let (all, none_skipped) = shared_scan(&lsm, &mut disk, false);
    assert_eq!(all.len(), DOCS as usize);
    assert_eq!(none_skipped, 0);
    let (pruned, skipped) = shared_scan(&lsm, &mut disk, true);
    let (_, skipped_by_the_core) = scan(&mut lsm, &mut disk, 9, true);
    assert_eq!(skipped, skipped_by_the_core);
    assert!(skipped >= 3, "{skipped} blocks passed over");
    assert_eq!(kept(&pruned), kept(&all));
}

/// What a scan of the collection at `at` gave, item by item, and what it cost: the blocks it
/// passed over and the entries it took from its sources.
struct Read {
    items: Vec<(Vec<u8>, Kind, Vec<u8>)>,
    skipped: u64,
    entries: u64,
}

impl Read {
    /// The documents the filter keeps, as `(key, a)`.
    fn kept(&self) -> Vec<(Vec<u8>, i32)> {
        let docs = self.items.iter().filter(|(_, kind, _)| *kind == Kind::Put);
        docs.map(|(k, _, v)| (k.clone(), a_of(v))).filter(|(_, a)| *a >= AT_LEAST).collect()
    }

    /// The keys with an intent, which a reader must see whatever the filter says.
    fn intents(&self) -> Vec<Vec<u8>> {
        let intents = self.items.iter().filter(|(_, kind, _)| *kind == Kind::Intent);
        intents.map(|(k, _, _)| k.clone()).collect()
    }
}

/// The scan of `[start, end)` at `at`, with the filter's spans and blocks passed over when
/// `pruned`.
fn read_span(
    lsm: &mut Lsm,
    disk: &mut MemDisk,
    (start, end): (&[u8], &[u8]),
    at: u64,
    pruned: bool,
) -> Read {
    let view = lsm.view();
    let mut s = view.scan(start, end, ts(at, 0));
    let mut items = Vec::new();
    loop {
        let step = match pruned {
            true => s.next_pruned(lsm, &may_match),
            false => s.next(lsm),
        };
        match step {
            Step::Item(i) => items.push((i.key, i.kind, i.value.to_vec())),
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => {
                let counts = s.counts();
                return Read { items, skipped: counts.skipped, entries: counts.entries };
            }
            Step::Failed(e) => panic!("{e}"),
        }
    }
}

/// The scans with a filter that found `plan` since the process started.
fn plans(plan: ScanPlan) -> u64 {
    let at = ScanPlan::ALL.iter().position(|p| *p == plan).expect("an outcome");
    teseladb_lsm::scan_plans()[at]
}

/// [`read_span`] of the whole collection.
fn read(lsm: &mut Lsm, disk: &mut MemDisk, at: u64, pruned: bool) -> Read {
    let start = KeyBuilder::collection_start(1, 7);
    let end = KeyBuilder::collection_end(1, 7);
    read_span(lsm, disk, (start.as_bytes(), end.as_bytes()), at, pruned)
}

/// The filter matches no version anywhere: not in the file, nor in the memtable over it. The
/// scan knows it from the zones of the blocks and the memtable's summary of the collection, and
/// takes no entry (spans with candidates, FR-039).
#[test]
fn a_filter_no_source_can_match_reads_nothing_with_versions_in_the_memtable() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    for i in 0..DOCS {
        index += 1;
        lsm.put(G, index, &key(i), ts(2, 0), &doc(1)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    for i in (0..DOCS).step_by(3) {
        index += 1;
        lsm.put(G, index, &key(i), ts(4, 0), &doc(2)).unwrap();
    }
    lsm.delete(G, index + 1, &key(1), ts(4, 0)).unwrap();
    let all = read(&mut lsm, &mut disk, 9, false);
    assert!(all.kept().is_empty());
    assert!(all.entries >= DOCS as u64, "{} entries without the filter", all.entries);
    let found_nothing = plans(ScanPlan::Nothing);
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert!(pruned.kept().is_empty());
    assert_eq!(pruned.entries, 0, "no source may hold a match");
    assert!(pruned.skipped >= 3, "{} blocks passed over", pruned.skipped);
    // The node counts what each scan with a filter found (other tests of this file add to it).
    assert!(plans(ScanPlan::Nothing) > found_nothing);
}

/// Two files hold the same keys and neither a version the filter accepts: block by block the
/// newer one's are read, since the older file may hold their keys; span by span none is.
#[test]
fn a_filter_no_source_can_match_reads_nothing_with_two_files_of_the_same_keys() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    for (at, a) in [(2, 1), (4, 2)] {
        for i in 0..DOCS {
            index += 1;
            lsm.put(G, index, &key(i), ts(at, 0), &doc(a)).unwrap();
        }
        flush(&mut lsm, &mut disk);
    }
    let all = read(&mut lsm, &mut disk, 9, false);
    assert!(all.entries >= 2 * DOCS as u64);
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert!(pruned.kept().is_empty());
    assert_eq!(pruned.entries, 0, "no source may hold a match");
}

/// A version the filter accepts in the memtable, over a file that holds none: the memtable's
/// summary keeps the collection read, and the scan gives the document.
#[test]
fn a_memtable_that_may_hold_a_match_keeps_the_collection_read() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    for i in 0..DOCS {
        lsm.put(G, i as u64 + 1, &key(i), ts(2, 0), &doc(1)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    lsm.put(G, DOCS as u64 + 1, &key(7), ts(4, 0), &doc(500)).unwrap();
    let all = read(&mut lsm, &mut disk, 9, false);
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert_eq!(pruned.kept(), vec![(key(7), 500)]);
    assert_eq!(pruned.kept(), all.kept());
    // A scan of the collection's documents alone, as an aggregation's, reads its whole interval
    // then, and the node counts why.
    let by_the_memtable = plans(ScanPlan::Memtable);
    let (from, to) = (KeyBuilder::index_prefix(1, 7, 0), KeyBuilder::index_prefix(1, 7, 1));
    let documents = read_span(&mut lsm, &mut disk, (from.as_bytes(), to.as_bytes()), 9, true);
    assert_eq!(documents.kept(), all.kept());
    assert!(plans(ScanPlan::Memtable) > by_the_memtable);
}

/// The oldest file's versions match and every newer source's do not: the spans of the oldest
/// file's blocks are read in every source, so the newer versions hide the ones that match.
#[test]
fn an_older_version_that_matches_stays_hidden_under_the_newer_ones() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    for (at, a) in [(2, 500), (4, 1)] {
        for i in 0..DOCS {
            index += 1;
            lsm.put(G, index, &key(i), ts(at, 0), &doc(a)).unwrap();
        }
        flush(&mut lsm, &mut disk);
    }
    for i in (0..DOCS).step_by(2) {
        index += 1;
        lsm.put(G, index, &key(i), ts(6, 0), &doc(2)).unwrap();
    }
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert!(pruned.kept().is_empty());
    // Below the newer versions the old ones show, with or without the filter.
    let all = read(&mut lsm, &mut disk, 3, false);
    let pruned = read(&mut lsm, &mut disk, 3, true);
    assert_eq!(pruned.kept().len(), DOCS as usize);
    assert_eq!(pruned.kept(), all.kept());
}

/// One block has no zones (it holds an intent) and no other source may hold a match: the scan
/// reads that block's span alone, and gives the intent.
#[test]
fn a_block_without_zones_is_the_only_span_read() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    for i in 0..DOCS {
        lsm.put(G, i as u64 + 1, &key(i), ts(2, 0), &doc(1)).unwrap();
    }
    lsm.put_intent(G, DOCS as u64 + 1, &key(5), ts(3, 0), b"intent").unwrap();
    flush(&mut lsm, &mut disk);
    let all = read(&mut lsm, &mut disk, 9, false);
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert_eq!(pruned.intents(), vec![key(5)]);
    assert_eq!(pruned.intents(), all.intents());
    assert!(pruned.kept().is_empty());
    assert!(pruned.entries > 0 && pruned.entries < all.entries / 3, "{} entries", pruned.entries);
}

/// An intent in the memtable leaves the summary of its collection without a value: the scan
/// reads the collection and sees the intent, and once it commits, the version it wrote.
#[test]
fn an_intent_in_the_memtable_leaves_its_collection_read() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    for i in 0..DOCS {
        lsm.put(G, i as u64 + 1, &key(i), ts(2, 0), &doc(1)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    let index = DOCS as u64 + 1;
    lsm.put_intent(G, index, &key(5), ts(3, 0), b"intent").unwrap();
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert_eq!(pruned.intents(), vec![key(5)]);
    let commit = teseladb_lsm::Commit { ts: ts(5, 0), kind: Kind::Put, value: &doc(500) };
    lsm.resolve_intent(G, index + 1, &key(5), ts(3, 0), Some(commit)).unwrap();
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert_eq!(pruned.kept(), vec![(key(5), 500)]);
    assert!(pruned.intents().is_empty());
}

/// A summary is of one collection: the documents of another one in the same memtable, which
/// the filter accepts, do not keep this one read; and a scan over both takes the memtable as
/// unknown and gives them.
#[test]
fn the_summary_of_a_memtable_is_by_collection() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let other = |i: i32| KeyBuilder::document(1, 8, RawValue::Int32(i)).as_bytes().to_vec();
    for i in 0..DOCS {
        lsm.put(G, 2 * i as u64 + 1, &key(i), ts(2, 0), &doc(1)).unwrap();
        lsm.put(G, 2 * i as u64 + 2, &other(i), ts(2, 0), &doc(500)).unwrap();
    }
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert_eq!(pruned.entries, 0, "collection 7 holds no match");
    let start = KeyBuilder::collection_start(1, 7);
    let end = KeyBuilder::collection_end(1, 8);
    let both = read_span(&mut lsm, &mut disk, (start.as_bytes(), end.as_bytes()), 9, true);
    assert_eq!(both.kept().len(), DOCS as usize);
}

/// A scan from another thread asks the zones of the memtables the core published after its last
/// batch (FR-039), and plans its spans with them as the core's does: with a filter no source can
/// match it reads nothing. Without them it read its whole interval, 61 % more entries in the
/// folds of the one-node load that ran off their cores (run n10f of 002).
#[test]
fn a_filtered_scan_from_another_thread_asks_the_published_zones_of_the_memtables() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    for i in 0..DOCS {
        index += 1;
        lsm.put(G, index, &key(i), ts(2, 0), &doc(1)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    for i in (0..DOCS).step_by(3) {
        index += 1;
        lsm.put(G, index, &key(i), ts(4, 0), &doc(2)).unwrap();
    }
    lsm.publish();
    let found_nothing = plans(ScanPlan::Nothing);
    let (rows, _) = shared_scan(&lsm, &mut disk, true);
    assert!(kept(&rows).is_empty());
    assert!(plans(ScanPlan::Nothing) > found_nothing, "it read its interval");
    assert_eq!(
        plans(ScanPlan::OffCore),
        0,
        "a scan read its whole interval for being off its core"
    );
    // With documents the filter accepts in the memtable, it gives the same as the core's.
    for i in (1..DOCS).step_by(6) {
        index += 1;
        lsm.put(G, index, &key(i), ts(5, 0), &doc(500)).unwrap();
    }
    lsm.publish();
    let (rows, _) = shared_scan(&lsm, &mut disk, true);
    let from_the_core = read(&mut lsm, &mut disk, 9, true);
    assert_eq!(kept(&rows), from_the_core.kept());
    assert_eq!(kept(&rows).len(), (1..DOCS).step_by(6).count());
}

/// The published zones cover the versions that had come when the core published them. A scan of
/// another thread that finds the memtable with a later version does not ask them: the memtable
/// may hold a match, and what came after the core's last batch is not left out.
#[test]
fn a_version_after_the_published_zones_keeps_its_memtable_read_from_another_thread() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    for i in 0..DOCS {
        index += 1;
        lsm.put(G, index, &key(i), ts(2, 0), &doc(1)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    index += 1;
    lsm.put(G, index, &key(0), ts(4, 0), &doc(2)).unwrap();
    lsm.publish();
    // After the core published: its zones say nothing of this one.
    index += 1;
    lsm.put(G, index, &key(3), ts(5, 0), &doc(500)).unwrap();
    let (rows, _) = shared_scan(&lsm, &mut disk, true);
    let found: Vec<i32> = kept(&rows).into_iter().map(|(_, a)| a).collect();
    assert_eq!(found, vec![500], "the document that came after the zones were published");
}

/// A core's file holds the documents of several collections. A read above every version of this
/// collection is below the file's highest mark when another collection's versions are newer:
/// it is not below the versions of this collection's blocks, whose marks the zones keep, and
/// their keys' older versions in the history file are not what it sees.
#[test]
fn another_collection_s_newer_versions_in_the_file_keep_no_span_read() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let other = |i: i32| KeyBuilder::document(1, 8, RawValue::Int32(i)).as_bytes().to_vec();
    let mut index = 0;
    // Two versions of each key: the older ones go to the file's history file.
    for (at, a) in [(2, 1), (4, 2)] {
        for i in 0..DOCS {
            index += 1;
            lsm.put(G, index, &key(i), ts(at, 0), &doc(a)).unwrap();
        }
    }
    for i in 0..DOCS {
        index += 1;
        lsm.put(G, index, &other(i), ts(8, 0), &doc(500)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    let all = read(&mut lsm, &mut disk, 6, false);
    assert!(all.kept().is_empty());
    assert!(all.entries >= DOCS as u64);
    let pruned = read(&mut lsm, &mut disk, 6, true);
    assert!(pruned.kept().is_empty());
    // The block where the two collections meet holds versions above the read: its span alone.
    assert!(pruned.entries < all.entries / 4, "{} of {} entries", pruned.entries, all.entries);
    // Below this collection's newest versions the read sees the older ones, in the history
    // file: every span is read, and the scan gives what a scan without the filter gives.
    for at in [3, 2, 1] {
        let all = read(&mut lsm, &mut disk, at, false);
        let pruned = read(&mut lsm, &mut disk, at, true);
        assert_eq!(pruned.kept(), all.kept(), "read at {at}");
        assert_eq!(pruned.items.len(), all.items.len(), "read at {at}");
    }
}

/// A file with more blocks than a plan looks at in one go: the scan plans its interval a piece
/// at a time, reads nothing of the pieces that hold no match and finds the one in the last.
#[test]
fn a_long_interval_is_planned_a_piece_at_a_time() {
    const MANY: i32 = 60_000;
    let mut disk = MemDisk::new();
    let mut lsm = open(&LsmConfig { memtable_bytes: 64 << 20, ..cfg() }, &mut disk);
    let mut keys: Vec<Vec<u8>> = (0..MANY).map(key).collect();
    keys.sort();
    let last = keys.len() - 1;
    for (rank, k) in keys.iter().enumerate() {
        let a = if rank == last { 500 } else { 1 };
        lsm.put(G, rank as u64 + 1, k, ts(5, 0), &doc(a)).unwrap();
    }
    flush(&mut lsm, &mut disk);
    let pieces_with_nothing = plans(ScanPlan::Nothing);
    let all = read(&mut lsm, &mut disk, 9, false);
    assert_eq!(all.kept(), vec![(keys[last].clone(), 500)]);
    let pruned = read(&mut lsm, &mut disk, 9, true);
    assert_eq!(pruned.kept(), all.kept());
    assert!(pruned.entries < 200, "{} entries for one block's span", pruned.entries);
    assert!(pruned.skipped > 1024, "{} blocks passed over", pruned.skipped);
    assert!(plans(ScanPlan::Nothing) > pieces_with_nothing, "the first piece holds no match");
}

/// Random writes, deletions, intents and their resolutions over a few keys, with values in a
/// value file, change metas and deletions of ranges among them, flushed and compacted at random:
/// at every mark a scan with the filter's spans gives the documents the filter keeps of a scan
/// without them, and the same intents.
#[test]
fn a_filtered_scan_gives_what_the_filter_keeps_of_an_unfiltered_one() {
    // Several blocks' worth of keys and few values the filter accepts: most blocks hold none,
    // and the zones rule them out.
    const KEYS: i32 = 320;
    const STEPS: u64 = 480;
    const MATCHES: f64 = 0.015;
    /// A document whose value goes to a value file: its block keeps no zones.
    fn large(a: i32) -> Vec<u8> {
        let d = Document::new().with("a", a).with("pad", "p".repeat(6000));
        [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
    }
    /// A change meta of document `i`: its key, then `00` and a position.
    fn meta(i: i32, position: u32) -> Vec<u8> {
        [&key(i)[..], &[0], &position.to_be_bytes()].concat()
    }
    for seed in 0..120 {
        let mut rng = teseladb_types::Rng::new(seed);
        let mut disk = MemDisk::new();
        let small_files = LsmConfig { memtable_bytes: 8 << 20, ..small() };
        let mut lsm = open(&small_files, &mut disk);
        // The keys with an intent and its mark.
        let mut intents: Vec<(i32, u64)> = Vec::new();
        for step in 1..=STEPS {
            let at = step + 1;
            let i = rng.below(KEYS as usize) as i32;
            let held = intents.iter().position(|(k, _)| *k == i);
            match (rng.below(10), held) {
                (0, None) => lsm.delete(G, step, &key(i), ts(at, 0)).unwrap(),
                (1, None) => {
                    lsm.put_intent(G, step, &key(i), ts(at, 0), b"intent").unwrap();
                    intents.push((i, at));
                }
                (_, Some(p)) => {
                    let (_, intent_at) = intents.swap_remove(p);
                    let value = doc(if rng.chance(MATCHES) { 500 } else { 3 });
                    let commit = rng.chance(0.6).then(|| teseladb_lsm::Commit {
                        ts: ts(at, 0),
                        kind: Kind::Put,
                        value: &value,
                    });
                    lsm.resolve_intent(G, step, &key(i), ts(intent_at, 0), commit).unwrap();
                }
                (2, None) => flush(&mut lsm, &mut disk),
                (3, None) if rng.chance(0.3) => {
                    lsm.compact_all();
                    lsm.run_io(&mut disk, Nanos::ZERO);
                }
                (4, None) if rng.chance(0.3) => {
                    let value = large(if rng.chance(MATCHES) { 500 } else { 2 });
                    lsm.put(G, step, &key(i), ts(at, 0), &value).unwrap();
                }
                (4, None) if rng.chance(0.2) => {
                    let (lo, hi) = (key(i).min(key(i + 1)), key(i).max(key(i + 1)));
                    lsm.delete_range(G, step, &lo, &hi, ts(at, 0)).unwrap();
                }
                (_, None) => {
                    let a = if rng.chance(MATCHES) { 500 } else { 1 + rng.below(3) as i32 };
                    lsm.put(G, step, &key(i), ts(at, 0), &doc(a)).unwrap();
                    if rng.chance(0.5) {
                        let history = [teseladb_lsm::HISTORY_VALUE, 7, 7];
                        lsm.put(G, step, &meta(i, step as u32), ts(at, 0), &history).unwrap();
                    }
                }
            }
            if step % 16 != 0 {
                continue;
            }
            for back in [0, 3, 20, 70, 200] {
                let at = (at + 1).saturating_sub(back).max(1);
                let all = read(&mut lsm, &mut disk, at, false);
                let pruned = read(&mut lsm, &mut disk, at, true);
                assert_eq!(pruned.kept(), all.kept(), "seed {seed}, step {step}, read {at}");
                assert_eq!(pruned.intents(), all.intents(), "seed {seed}, step {step}, read {at}");
            }
        }
    }
}

/// Most keys written again round after round, each round flushed and compacted now and then: the
/// older versions of a key go to the history files under the newer ones. At every mark, between
/// the rounds too, a scan with the filter's spans gives what the filter keeps of one without
/// them. A block whose newest versions hold no match has, under the ones above the read, the
/// older ones that do, which the run above seldom builds.
#[test]
fn a_filtered_scan_between_the_rounds_of_keys_written_again_gives_what_the_filter_keeps() {
    const KEYS: i32 = 240;
    const ROUNDS: u64 = 6;
    /// The marks of two rounds are this far apart.
    const APART: u64 = 10;
    for seed in 0..40 {
        let mut rng = teseladb_types::Rng::new(seed);
        let mut disk = MemDisk::new();
        let mut lsm = open(&cfg(), &mut disk);
        let mut index = 0;
        for round in 1..=ROUNDS {
            for i in 0..KEYS {
                if rng.chance(0.3) {
                    continue;
                }
                index += 1;
                let a = if rng.chance(0.02) { 500 } else { 1 + rng.below(3) as i32 };
                lsm.put(G, index, &key(i), ts(round * APART, 0), &doc(a)).unwrap();
            }
            flush(&mut lsm, &mut disk);
            if rng.chance(0.5) {
                lsm.compact_all();
                lsm.run_io(&mut disk, Nanos::ZERO);
            }
            for at in (APART / 2..=round * APART + APART / 2).step_by(APART as usize / 2) {
                let all = read(&mut lsm, &mut disk, at, false);
                let pruned = read(&mut lsm, &mut disk, at, true);
                assert_eq!(pruned.kept(), all.kept(), "seed {seed}, round {round}, read {at}");
            }
        }
    }
}
