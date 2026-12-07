//! 025 T155: the cold tier's steps applied by a range (FR-065, D-196, `spec/tla/ArchiveRelease.tla`).
//! `Freeze` refuses, from its entry, the writes and intents of documents whose rule field is a
//! date below the cut, and the cut only rises; `Release` notes a window as released only where
//! every key's released windows end, below the cut; reads from its mark hide the window's local
//! documents, block by block with the zone map, and reads before it still see them. Neither
//! command writes a key of the data, so neither gives a change event nor an oplog entry. The state
//! survives a restart, travels in the snapshots, is cut by a split and joined by a merge, and both
//! commands are of a format a leader writes only once every node reads it.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_hlc::Hlc;
use teseladb_lsm::{DOCUMENT_VALUE, Lookup, Lsm, LsmConfig};
use teseladb_multiraft::{ApplyCtx, StateMachine};
use teseladb_raftlog::MemDisk;
use teseladb_range::archive::{FIRST, Hide};
use teseladb_range::command::{
    Absorbed, Command, FORMAT, FORMAT_ARCHIVE, IntentPut, KIND_CLEARED_INDEXES, KIND_FREEZE,
    KIND_MERGE_ARCHIVE, KIND_RELEASE, Put,
};
use teseladb_range::intents::{IntentOp, TxnId, record_key};
use teseladb_range::sm::{RangeOutput, RangeSm};
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(3);
const R: GroupId = GroupId(4);
const START: &[u8] = b"\x01a";
const END: &[u8] = b"\x01z";
/// The collection's documents.
const FROM: &[u8] = b"\x01c";
const TO: &[u8] = b"\x01p";
const OUTSIDE: &[u8] = b"\x01b";
/// The cut: dates below 1,000 ms are frozen.
const CUT: i64 = 1_000;

fn ts(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

fn cfg() -> LsmConfig {
    LsmConfig { dir: "core-00/lsm".into(), memtable_bytes: 32 << 10, ..LsmConfig::default() }
}

struct Core {
    disk: MemDisk,
    lsm: Rc<RefCell<Lsm>>,
}

impl Core {
    fn new() -> Core {
        let mut disk = MemDisk::new();
        let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
        Core { disk, lsm }
    }

    fn open(&mut self, g: GroupId, start: &[u8], end: &[u8]) -> RangeSm {
        RangeSm::open(g, start.to_vec(), end.to_vec(), self.lsm.clone(), &mut self.disk).unwrap()
    }

    fn restart(self) -> Core {
        let Core { mut disk, lsm } = self;
        lsm.borrow_mut().flush();
        lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
        drop(lsm);
        let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
        Core { disk, lsm }
    }

    /// Whether a version of `key` is there.
    fn has(&mut self, key: &[u8]) -> bool {
        let view = self.lsm.borrow().view();
        for _ in 0..1000 {
            let found = view.get(&mut self.lsm.borrow_mut(), key, ts(u64::MAX >> 1));
            match found {
                Lookup::Hit(_) => return true,
                Lookup::NotFound => return false,
                Lookup::Failed(e) => panic!("{e}"),
                Lookup::Miss(_) => {
                    self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO);
                }
            }
        }
        panic!("the read never finished")
    }
}

fn apply(sm: &mut RangeSm, g: GroupId, index: u64, at: Hlc, c: &Command) -> RangeOutput {
    let ctx = ApplyCtx { group: g, index, term: 1, ts: at };
    sm.apply(&c.encode(), &ctx).unwrap()
}

fn applied(at: u64) -> RangeOutput {
    RangeOutput::Applied { ts: ts(at) }
}

/// A document whose rule field `t` is the date `ms`.
fn dated(ms: i64) -> Vec<u8> {
    Document::new().with("t", Value::DateTime(ms)).with("x", 1).to_bytes().unwrap()
}

fn write(key: &[u8], doc: Vec<u8>) -> Command {
    let puts = vec![Put { key: key.to_vec(), value_type: DOCUMENT_VALUE, value: doc }];
    Command::Write { puts, deletes: vec![], dedup: None, live_delta: 0, docs: None }
}

fn freeze(below: i64) -> Command {
    Command::Freeze { start: FROM.to_vec(), end: TO.to_vec(), field: "t".into(), below }
}

/// A `Release` of a collection without secondary or search indexes: its window needs no
/// cleaning of index entries.
fn release(from: &[u8], to: &[u8], low: i64, high: i64, entry: u64) -> Command {
    release_with(from, to, low, high, entry, true)
}

fn release_with(
    from: &[u8],
    to: &[u8],
    low: i64,
    high: i64,
    entry: u64,
    no_indexes: bool,
) -> Command {
    Command::Release {
        start: FROM.to_vec(),
        end: TO.to_vec(),
        from: from.to_vec(),
        to: to.to_vec(),
        low,
        high,
        entry,
        no_indexes,
    }
}

fn cleared(from: &[u8], to: &[u8], low: i64, high: i64) -> Command {
    Command::ClearedIndexes {
        start: FROM.to_vec(),
        end: TO.to_vec(),
        from: from.to_vec(),
        to: to.to_vec(),
        low,
        high,
    }
}

#[test]
fn a_window_reaches_the_compaction_only_once_its_index_entries_are_cleared() {
    use teseladb_range::sm::RangeState;
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    apply(&mut sm, G, 1, ts(10), &freeze(CUT));
    apply(&mut sm, G, 2, ts(20), &release_with(FROM, TO, FIRST, 500, 1, false));
    apply(&mut sm, G, 3, ts(21), &Command::SetGcThreshold { ts: ts(20) });
    assert!(sm.released_drops().is_empty(), "the index entries are not cleared yet");
    // Reads hide the window from the `Release` all the same.
    assert!(sm.archive().hides(b"\x01d", 100, ts(20)));
    // A window that was not released is refused and changes nothing.
    let other = cleared(FROM, TO, 500, 900);
    assert_eq!(apply(&mut sm, G, 4, ts(22), &other), RangeOutput::ArchiveRefused);
    assert_eq!(apply(&mut sm, G, 5, ts(23), &cleared(FROM, TO, FIRST, 500)), applied(23));
    let drops = sm.released_drops();
    assert_eq!(drops.len(), 1);
    assert_eq!((drops[0].low, drops[0].high), (FIRST, 500));
    // A new leader that clears again changes nothing.
    assert_eq!(apply(&mut sm, G, 6, ts(24), &cleared(FROM, TO, FIRST, 500)), applied(24));
    assert_eq!(sm.released_drops().len(), 1);
    // The mark travels with the state.
    let a = sm.archive();
    let again = teseladb_range::archive::Archive::decode(&a.encode()).unwrap();
    assert_eq!(&again, a);
    assert!(again.frozen()[0].released[0].indexes_cleared);
}

#[test]
fn cleared_indexes_and_a_release_without_indexes_are_of_the_archive_format() {
    for c in [cleared(FROM, TO, FIRST, 500), release_with(FROM, TO, FIRST, 500, 1, false)] {
        assert_eq!(c.format(), FORMAT_ARCHIVE);
        assert_eq!(Command::decode(&c.encode()).unwrap(), c);
    }
    assert_eq!(cleared(FROM, TO, FIRST, 500).kind(), KIND_CLEARED_INDEXES);
}

#[test]
fn a_freeze_refuses_writes_and_intents_of_documents_dated_below_the_cut() {
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    // Before the freeze an old date goes through.
    assert_eq!(apply(&mut sm, G, 1, ts(10), &write(b"\x01d", dated(10))), applied(10));
    assert_eq!(apply(&mut sm, G, 2, ts(11), &freeze(CUT)), applied(11));
    assert_eq!(apply(&mut sm, G, 3, ts(12), &write(b"\x01e", dated(10))), RangeOutput::Frozen);
    assert!(!core.has(b"\x01e"), "nothing of a refused write is written");
    let intent = Command::PutIntents {
        txn: TxnId(5),
        record_key: record_key(TxnId(5)),
        intents: vec![IntentPut {
            key: b"\x01f".to_vec(),
            op: IntentOp::Put { value_type: DOCUMENT_VALUE, value: dated(999) },
            replaces: None,
        }],
    };
    assert_eq!(apply(&mut sm, G, 4, ts(13), &intent), RangeOutput::Frozen);
    // A date at the cut or above, a document without the field or with another type, and a
    // document of another collection go through.
    assert_eq!(apply(&mut sm, G, 5, ts(14), &write(b"\x01e", dated(CUT))), applied(14));
    let undated = Document::new().with("t", 5).to_bytes().unwrap();
    assert_eq!(apply(&mut sm, G, 6, ts(15), &write(b"\x01g", undated)), applied(15));
    assert_eq!(apply(&mut sm, G, 7, ts(16), &write(OUTSIDE, dated(10))), applied(16));
    assert_eq!(sm.archive().cut_of(b"\x01d"), Some(("t", CUT)));
    // A value that is not a document, and an intent of a document dated at the cut, go through.
    let other = Put { key: b"\x01h".to_vec(), value_type: 3, value: dated(10) };
    let c = Command::Write {
        puts: vec![other],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: None,
    };
    assert_eq!(apply(&mut sm, G, 8, ts(17), &c), applied(17));
    let intent = Command::PutIntents {
        txn: TxnId(6),
        record_key: record_key(TxnId(6)),
        intents: vec![IntentPut {
            key: b"\x01i".to_vec(),
            op: IntentOp::Put { value_type: DOCUMENT_VALUE, value: dated(CUT) },
            replaces: None,
        }],
    };
    assert_eq!(apply(&mut sm, G, 9, ts(18), &intent), applied(18));
}

/// A merge joins the cuts of one collection whose spans overlap on its two sides, as it joins those that meet, with
/// the higher cut.
#[test]
fn a_merge_joins_the_overlapping_spans_of_a_collection_with_the_higher_cut() {
    use teseladb_range::archive::Archive;
    let left = Archive::default().freeze(&(FROM.to_vec(), TO.to_vec()), "t", CUT).unwrap();
    let wider = (b"\x01d".to_vec(), b"\x01q".to_vec());
    let right = Archive::default().freeze(&wider, "t", 2 * CUT).unwrap();
    let joined = left.merged(&right);
    assert_eq!(joined.frozen().len(), 1);
    assert_eq!(joined.frozen()[0].span, (FROM.to_vec(), b"\x01q".to_vec()));
    assert_eq!(joined.cut_of(FROM), Some(("t", 2 * CUT)));
}

/// A window released over the open end of its collection's span drops up to the range's end.
#[test]
fn a_window_released_to_an_open_end_drops_up_to_the_range_s_end() {
    use teseladb_range::sm::RangeState;
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    let open =
        Command::Freeze { start: FROM.to_vec(), end: Vec::new(), field: "t".into(), below: CUT };
    assert_eq!(apply(&mut sm, G, 1, ts(10), &open), applied(10));
    let release = Command::Release {
        start: FROM.to_vec(),
        end: Vec::new(),
        from: FROM.to_vec(),
        to: Vec::new(),
        low: FIRST,
        high: 500,
        entry: 1,
        no_indexes: true,
    };
    assert_eq!(apply(&mut sm, G, 2, ts(20), &release), applied(20));
    apply(&mut sm, G, 3, ts(21), &Command::SetGcThreshold { ts: ts(20) });
    let drops = sm.released_drops();
    assert_eq!(drops.len(), 1);
    assert_eq!((drops[0].start.as_slice(), drops[0].end.as_slice()), (FROM, END));
}

#[test]
fn the_cut_only_rises() {
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    assert_eq!(apply(&mut sm, G, 1, ts(10), &freeze(CUT)), applied(10));
    assert_eq!(apply(&mut sm, G, 2, ts(11), &freeze(CUT - 1)), RangeOutput::ArchiveRefused);
    assert_eq!(apply(&mut sm, G, 3, ts(12), &freeze(CUT)), RangeOutput::ArchiveRefused);
    assert_eq!(sm.archive().cut_of(b"\x01d"), Some(("t", CUT)));
    assert_eq!(apply(&mut sm, G, 4, ts(13), &freeze(2 * CUT)), applied(13));
    assert_eq!(sm.archive().cut_of(b"\x01d"), Some(("t", 2 * CUT)));
    assert_eq!(sm.applied_index(), 4);
}

#[test]
fn a_release_notes_the_next_window_below_the_cut_and_reads_hide_it_from_its_mark() {
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    // Nothing is released before the freeze, above the cut, or out of order.
    assert_eq!(
        apply(&mut sm, G, 1, ts(10), &release(FROM, TO, FIRST, 500, 1)),
        RangeOutput::ArchiveRefused
    );
    assert_eq!(apply(&mut sm, G, 2, ts(11), &freeze(CUT)), applied(11));
    assert_eq!(
        apply(&mut sm, G, 3, ts(12), &release(FROM, TO, FIRST, 2 * CUT, 1)),
        RangeOutput::ArchiveRefused
    );
    assert_eq!(
        apply(&mut sm, G, 4, ts(13), &release(FROM, TO, 100, 500, 1)),
        RangeOutput::ArchiveRefused
    );
    assert_eq!(apply(&mut sm, G, 5, ts(14), &release(FROM, TO, FIRST, 500, 1)), applied(14));
    assert_eq!(
        apply(&mut sm, G, 6, ts(15), &release(FROM, TO, FIRST, 500, 2)),
        RangeOutput::ArchiveRefused
    );
    let a = sm.archive();
    assert!(a.hides(b"\x01d", 100, ts(14)) && !a.hides(b"\x01d", 100, ts(13)));
    assert!(!a.hides(b"\x01d", 500, ts(14)) && !a.hides(OUTSIDE, 100, ts(14)));
    assert_eq!(a.block(b"\x01d", b"\x01e", Some((10, 400)), ts(14)), Hide::All);
    assert_eq!(a.block(b"\x01d", b"\x01e", Some((10, 400)), ts(13)), Hide::Nothing);
    assert_eq!(a.block(b"\x01d", b"\x01e", Some((400, 600)), ts(14)), Hide::Each);
    // A reader holding the stored value asks the same of it.
    let stored = |ms: i64| [&[DOCUMENT_VALUE][..], &dated(ms)].concat();
    assert!(a.hides_stored(b"\x01d", &stored(100), ts(14)));
    assert!(!a.hides_stored(b"\x01d", &stored(600), ts(14)));
    assert!(!a.hides_stored(b"\x01d", &stored(100), ts(13)));
    assert!(!a.hides_stored(b"\x01d", &[teseladb_lsm::HISTORY_VALUE, 1], ts(14)));
    // Dates past every window released at the mark hide nothing.
    assert_eq!(a.block(b"\x01d", b"\x01e", Some((600, 900)), ts(14)), Hide::Nothing);
    // The next window starts where this one ends.
    assert_eq!(apply(&mut sm, G, 7, ts(16), &release(FROM, TO, 500, CUT, 2)), applied(16));
    // Dates across both windows: no one window holds the whole block, each document is looked at.
    let a = sm.archive();
    assert_eq!(a.block(b"\x01d", b"\x01e", Some((400, 600)), ts(16)), Hide::Each);
    assert_eq!(a.block(b"\x01d", b"\x01e", Some((600, 900)), ts(16)), Hide::All);
}

#[test]
fn freeze_and_release_write_no_key_of_the_data() {
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    assert_eq!(apply(&mut sm, G, 1, ts(10), &freeze(CUT)), applied(10));
    assert_eq!(apply(&mut sm, G, 2, ts(11), &release(FROM, TO, FIRST, 500, 1)), applied(11));
    // The data space holds no version: no change event and no oplog entry come from them.
    let view = core.lsm.borrow().view();
    let mut scan = view.scan(START, END, ts(u64::MAX >> 1));
    loop {
        match scan.next(&mut core.lsm.borrow_mut()) {
            teseladb_lsm::Step::Item(i) => panic!("a version of the data: {:?}", i.key),
            teseladb_lsm::Step::Miss(_) => {
                core.lsm.borrow_mut().run_io(&mut core.disk, Nanos::ZERO);
            }
            teseladb_lsm::Step::Done => break,
            teseladb_lsm::Step::Failed(e) => panic!("{e}"),
        }
    }
}

#[test]
fn the_state_survives_a_restart_and_travels_in_snapshots() {
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    apply(&mut sm, G, 1, ts(10), &freeze(CUT));
    apply(&mut sm, G, 2, ts(11), &release(FROM, TO, FIRST, 500, 1));
    let state = sm.archive().clone();
    let snap = sm.snapshot();
    drop(sm);
    let mut core = core.restart();
    let sm = core.open(G, START, END);
    assert_eq!(sm.archive(), &state);
    // A replica restoring the snapshot over the data it ingested takes the state with it.
    let mut same =
        RangeSm::try_open(G, START.to_vec(), END.to_vec(), core.lsm.clone()).unwrap().unwrap();
    same.restore(&snap).unwrap();
    assert_eq!(same.archive(), &state);
    // A snapshot of a range without cuts is written as before them, and restores none.
    let mut plain = Core::new();
    let none = plain.open(GroupId(5), START, END);
    let mut snap_none = none.snapshot();
    let mut back = RangeSm::try_open(GroupId(5), START.to_vec(), END.to_vec(), plain.lsm.clone())
        .unwrap()
        .unwrap();
    back.restore(&snap_none).unwrap();
    assert!(back.archive().is_empty());
    // A state cut short (one collection announced, nothing of it) does not read.
    snap_none.push(1);
    assert!(back.restore(&snap_none).is_err(), "a state cut short does not read");
}

#[test]
fn a_split_cuts_the_released_spans_and_a_merge_joins_them() {
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    apply(&mut sm, G, 1, ts(10), &freeze(CUT));
    apply(&mut sm, G, 2, ts(11), &release(FROM, TO, FIRST, 500, 1));
    let split =
        Command::Split { at: b"\x01h".to_vec(), new_range: R, records: vec![], right_live: 0 };
    assert!(matches!(apply(&mut sm, G, 3, ts(12), &split), RangeOutput::Split { .. }));
    let right = core.open(R, b"\x01h", END);
    assert!(
        sm.archive().hides(b"\x01d", 100, ts(12)) && !sm.archive().hides(b"\x01k", 100, ts(12))
    );
    assert!(right.archive().hides(b"\x01k", 100, ts(12)));
    assert_eq!(right.archive().cut_of(b"\x01k"), Some(("t", CUT)));
    // The left half refuses a write under the cut; the right half too, with its own copy.
    assert_eq!(apply(&mut sm, G, 4, ts(13), &write(b"\x01d", dated(10))), RangeOutput::Frozen);
    // The right half goes on with a higher cut, then a merge brings it back.
    let mut right = right;
    let right_freeze = Command::Freeze {
        start: b"\x01h".to_vec(),
        end: TO.to_vec(),
        field: "t".into(),
        below: 2 * CUT,
    };
    assert_eq!(apply(&mut right, R, 1, ts(14), &right_freeze), applied(14));
    let absorb = Absorbed {
        end: END.to_vec(),
        gc: ts(0),
        mark: ts(14),
        live: 0,
        records: vec![],
        fences: vec![],
        archive: right.archive().clone(),
        embed: right.absorbed_embed(),
    };
    let merge = Command::Merge { right: R, merge: 9, absorb: Some(absorb) };
    assert_eq!(merge.kind(), KIND_MERGE_ARCHIVE);
    assert_eq!(Command::decode(&merge.encode()).unwrap(), merge);
    assert!(matches!(apply(&mut sm, G, 5, ts(15), &merge), RangeOutput::Merged { .. }));
    let a = sm.archive();
    assert!(a.hides(b"\x01d", 100, ts(15)) && a.hides(b"\x01k", 100, ts(15)));
    assert_eq!(a.cut_of(b"\x01d"), Some(("t", 2 * CUT)), "the higher cut");
}

#[test]
fn the_compaction_gets_a_window_once_the_gc_threshold_passes_its_release() {
    use teseladb_range::sm::RangeState;
    let mut core = Core::new();
    let mut sm = core.open(G, START, END);
    apply(&mut sm, G, 1, ts(10), &freeze(CUT));
    apply(&mut sm, G, 2, ts(20), &release(FROM, TO, FIRST, 500, 1));
    assert!(sm.released_drops().is_empty(), "no threshold yet");
    apply(&mut sm, G, 3, ts(21), &Command::SetGcThreshold { ts: ts(19) });
    assert!(sm.released_drops().is_empty(), "below the release's mark");
    apply(&mut sm, G, 4, ts(22), &Command::SetGcThreshold { ts: ts(20) });
    let drops = sm.released_drops();
    assert_eq!(drops.len(), 1);
    assert_eq!((drops[0].start.as_slice(), drops[0].end.as_slice()), (FROM, TO));
    assert_eq!((drops[0].field.as_str(), drops[0].low, drops[0].high), ("t", FIRST, 500));
}

#[test]
fn the_commands_are_of_a_format_a_leader_writes_once_every_node_reads_it() {
    const { assert!(FORMAT >= FORMAT_ARCHIVE) };
    for (c, kind) in [(freeze(CUT), KIND_FREEZE), (release(FROM, TO, FIRST, 500, 1), KIND_RELEASE)]
    {
        assert_eq!(c.kind(), kind);
        assert_eq!(c.format(), FORMAT_ARCHIVE);
        assert_eq!(Command::decode(&c.encode()).unwrap(), c);
    }
    assert_eq!(write(OUTSIDE, dated(1)).format(), 0);
    let mut cut = freeze(CUT).encode();
    cut.pop();
    assert!(Command::decode(&cut).is_err());
}
